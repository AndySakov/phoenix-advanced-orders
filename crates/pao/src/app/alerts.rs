//! Alerts: order events (armed, ratcheted, fired, filled, closed, cancelled, errors) as JSON to a
//! webhook per trader or demo session, to Telegram when the server has a bot token, and to the
//! browser on `/api/alerts/stream`.
//!
//! The server is reachable from the internet through the tunnel, so a webhook URL is untrusted:
//! https only, and it must resolve to public addresses, pinned for the request so a second DNS
//! answer can't point it inward. Redirects are not followed.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

use super::types::{Event, OrderState, OrderView};
use super::{ApiError, bad, pubkey};
use crate::runtime::Published;

/// Whom an alert is about: a live trader, or a demo session.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Topic {
    Trader(String),
    Session(String),
}

impl Topic {
    fn of(p: &Published) -> Option<Self> {
        match (&p.session, &p.trader) {
            (Some(s), _) => Some(Self::Session(s.clone())),
            (None, Some(t)) => Some(Self::Trader(t.clone())),
            (None, None) => None,
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Traders' registrations; demo sessions' have their own cap, so they can't fill this one.
const MAX_REGISTRATIONS: usize = 200;
const MAX_SESSION_REGISTRATIONS: usize = 50;
const MAX_URL: usize = 512;
const QUEUE: usize = 64;
const ATTEMPTS: u32 = 3;
const BACKOFF: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(2)];
const TIMEOUT: Duration = Duration::from_secs(5);
const TEST_GAP_MS: u64 = 3_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertEvent {
    Armed,
    Ratcheted,
    Fired,
    Filled,
    Closed,
    Cancelled,
    Error,
    Test,
}

/// What a webhook receives, and what the browser stream carries.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Alert {
    pub source: &'static str,
    pub mode: &'static str,
    pub event: AlertEvent,
    pub trader: Option<String>,
    pub session: Option<String>,
    pub order_id: Option<String>,
    pub symbol: Option<String>,
    pub kind: Option<String>,
    pub title: String,
    pub detail: String,
    pub ts_ms: u64,
}

impl Alert {
    fn new(topic: &Topic, event: AlertEvent, title: String, detail: String) -> Self {
        let (trader, session) = match topic {
            Topic::Trader(t) => (Some(t.clone()), None),
            Topic::Session(s) => (None, Some(s.clone())),
        };
        Self {
            source: "ratchet",
            mode: "shadow",
            event,
            trader,
            session,
            order_id: None,
            symbol: None,
            kind: None,
            title,
            detail,
            ts_ms: now_ms(),
        }
    }
}

/// Turns the app's event stream into alerts. Order events alert on a state change only.
#[derive(Default)]
pub struct Deriver {
    orders: HashMap<String, (String, String, OrderState)>,
}

impl Deriver {
    /// Knows `order` as it is, so only a later change alerts.
    pub fn seed(&mut self, order: &OrderView) {
        self.orders.insert(
            order.order_id.clone(),
            (order.symbol.clone(), order_kind(order), order.state),
        );
    }

    pub fn derive(&mut self, topic: &Topic, event: &Event) -> Option<Alert> {
        if self.orders.len() > 10_000 {
            self.orders.clear();
        }
        let (order_id, ev, title, detail) = match event {
            Event::Order { order } => {
                let kind = order_kind(order);
                let prev = self.orders.insert(
                    order.order_id.clone(),
                    (order.symbol.clone(), kind.clone(), order.state),
                );
                if prev.is_some_and(|p| p.2 == order.state) {
                    return None;
                }
                let ev = match order.state {
                    // Not open yet: it alerts once it lands (armed) or is refused (failed).
                    OrderState::Placing => return None,
                    OrderState::Armed => AlertEvent::Armed,
                    OrderState::Fired => AlertEvent::Fired,
                    OrderState::Done => AlertEvent::Closed,
                    OrderState::Cancelled => AlertEvent::Cancelled,
                    OrderState::Error | OrderState::NotPlaced => AlertEvent::Error,
                };
                let verb = match ev {
                    AlertEvent::Armed => "armed",
                    AlertEvent::Fired => "fired",
                    AlertEvent::Closed => "done",
                    AlertEvent::Cancelled => "cancelled",
                    _ => "failed",
                };
                let title = format!("{} {} {verb}", order.symbol, label(&kind));
                (order.order_id.clone(), ev, title, order.detail.clone())
            }
            Event::Step {
                order_id,
                step,
                detail,
                ..
            } if step == "ratcheted" => {
                let symbol = self.symbol(order_id);
                let title = format!("{symbol} stop ratcheted").trim().to_string();
                (
                    order_id.clone(),
                    AlertEvent::Ratcheted,
                    title,
                    detail.clone(),
                )
            }
            Event::Sim {
                order_id,
                ok: false,
                error,
                ..
            } => {
                let symbol = self.symbol(order_id);
                let title = format!("{symbol} simulation failed").trim().to_string();
                let detail = error.clone().unwrap_or_else(|| "no error given".into());
                (order_id.clone(), AlertEvent::Error, title, detail)
            }
            Event::Sim {
                order_id,
                ok: true,
                fill: Some(f),
                ..
            } => {
                let symbol = self.symbol(order_id);
                let title = format!("{symbol} close simulated").trim().to_string();
                let detail = format!(
                    "{} lots at {}, {:.2} USDC, Phoenix fee {:.6}, builder fee {:.6} (simulated, not sent)",
                    f.lots, f.avg_price, f.quote_usdc, f.phoenix_fee_usdc, f.builder_fee_usdc
                );
                (order_id.clone(), AlertEvent::Filled, title, detail)
            }
            _ => return None,
        };
        let mut alert = Alert::new(topic, ev, title, detail);
        if let Some((symbol, kind, _)) = self.orders.get(&order_id) {
            alert.symbol = Some(symbol.clone());
            alert.kind = Some(kind.clone());
        }
        alert.order_id = Some(order_id);
        Some(alert)
    }

    fn symbol(&self, order_id: &str) -> String {
        self.orders
            .get(order_id)
            .map(|o| o.0.clone())
            .unwrap_or_default()
    }
}

fn order_kind(order: &OrderView) -> String {
    serde_json::to_value(order)
        .ok()
        .and_then(|v| v.get("kind")?.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn label(kind: &str) -> String {
    match kind {
        "trailing" => "trailing stop".into(),
        "cross" => "cross-market order".into(),
        "time_exit" => "time exit".into(),
        "drawdown_guard" => "drawdown guard".into(),
        other => other.replace('_', " "),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Outcome {
    pub ok: bool,
    pub attempts: u32,
    pub status: Option<u16>,
    pub error: Option<String>,
    pub ts_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Delivery {
    pub delivered: u64,
    pub failed: u64,
    /// Alerts dropped because the queue was full (a slow or dead webhook).
    pub dropped: u64,
    pub last: Option<Outcome>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RegistrationView {
    pub trader: Option<String>,
    pub session: Option<String>,
    pub webhook_url: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub webhook: Delivery,
    pub telegram: Delivery,
    /// The registration's secret, returned only by `POST /api/alerts`. Reading, changing,
    /// removing or test-firing the registration needs it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

struct Registration {
    token: String,
    /// The wallet that owned the trader when it registered; `None` for a demo session.
    owner: Option<String>,
    webhook_url: Option<reqwest::Url>,
    telegram_chat_id: Option<String>,
    queue: mpsc::Sender<Alert>,
    status: Arc<Mutex<(Delivery, Delivery)>>,
    last_test_ms: u64,
}

#[derive(Clone)]
pub struct Alerts {
    regs: Arc<Mutex<BTreeMap<Topic, Registration>>>,
    out: broadcast::Sender<Alert>,
    policy: Policy,
    auth: Arc<super::auth::Auth>,
    /// Traders' registrations are kept here for the next run (demo sessions' aren't).
    store: Option<Arc<crate::persist::Store>>,
}

#[derive(Clone)]
pub struct Policy {
    /// Allow http and loopback/private targets (local testing only: `RATCHET_ALLOW_LOCAL_WEBHOOKS=1`).
    pub allow_local: bool,
    pub telegram_token: Option<String>,
    pub telegram_api: String,
}

impl Policy {
    pub fn from_env() -> Self {
        Self {
            allow_local: std::env::var("RATCHET_ALLOW_LOCAL_WEBHOOKS").as_deref() == Ok("1"),
            telegram_token: std::env::var("TELEGRAM_BOT_TOKEN")
                .ok()
                .filter(|t| !t.is_empty()),
            telegram_api: "https://api.telegram.org".into(),
        }
    }
}

/// The alert routes, and a task deriving alerts from `events`. Call inside a tokio runtime.
pub fn router<S: Clone + Send + Sync + 'static>(
    events: broadcast::Receiver<Published>,
    policy: Policy,
    auth: Arc<super::auth::Auth>,
) -> Router<S> {
    router_stored(events, policy, auth, None)
}

/// [`router`], with the traders' registrations `store` kept, and keeping every change there.
pub fn router_stored<S: Clone + Send + Sync + 'static>(
    events: broadcast::Receiver<Published>,
    policy: Policy,
    auth: Arc<super::auth::Auth>,
    store: Option<Arc<crate::persist::Store>>,
) -> Router<S> {
    let alerts = Alerts {
        regs: Arc::default(),
        out: broadcast::channel(256).0,
        policy,
        auth,
        store,
    };
    alerts.restore();
    tokio::spawn(alerts.clone().verify_owners());
    tokio::spawn(dispatch(alerts.clone(), events));
    Router::new()
        .route("/api/alerts", post(register).get(list).delete(unregister))
        .route("/api/alerts/test", post(test_alert))
        .route("/api/alerts/stream", get(stream))
        .with_state(alerts)
}

async fn dispatch(alerts: Alerts, mut rx: broadcast::Receiver<Published>) {
    let mut deriver = Deriver::default();
    // Orders a restart resumes come back in the state they were saved in: no new alert.
    if let Some(store) = &alerts.store {
        for order in store.runtime().orders.values() {
            if !order.state.is_terminal() {
                deriver.seed(order);
            }
        }
    }
    loop {
        let (topic, event) = match rx.recv().await {
            Ok(p) => match Topic::of(&p) {
                Some(t) => (t, p.event),
                None => continue,
            },
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if let Some(alert) = deriver.derive(&topic, &event) {
            alerts.emit(&topic, alert);
        }
    }
}

impl Alerts {
    /// A trader's alerts are its owner's alone; a demo session's are its visitor's (the id is
    /// theirs alone). Returns the trader's owner wallet.
    async fn owner_only(
        &self,
        headers: &HeaderMap,
        topic: &Topic,
    ) -> Result<Option<String>, ApiError> {
        match topic {
            Topic::Trader(t) => self
                .auth
                .require(headers, t)
                .await
                .map(|s| Some(s.owner.to_string())),
            Topic::Session(_) => Ok(None),
        }
    }

    /// Registers again every trader registration the store kept. One saved before owner auth
    /// (no owner recorded: anyone could have made it) is dropped, and the file rewritten
    /// without it, so this happens once. One whose webhook no longer passes the checks is
    /// dropped and reported.
    fn restore(&self) {
        let Some(store) = &self.store else { return };
        let mut regs = self.regs.lock().expect("unpoisoned");
        let saved = store.alerts();
        let before = saved.len();
        let owned: Vec<_> = saved.into_iter().filter(|s| s.owner.is_some()).collect();
        let unowned = before - owned.len();
        let mut rewrite = unowned > 0;
        for saved in owned.into_iter().take(MAX_REGISTRATIONS) {
            let Ok(topic) = topic(Some(&saved.trader), None) else {
                continue;
            };
            let token = match (saved.token_sha256.is_empty(), &saved.token) {
                (false, _) => saved.token_sha256.clone(),
                (true, Some(t)) => {
                    rewrite = true;
                    hash_token(t)
                }
                (true, None) => continue,
            };
            let webhook_url = match saved
                .webhook_url
                .as_deref()
                .map(|u| parse_webhook(u, self.policy.allow_local))
                .transpose()
            {
                Ok(u) => u,
                Err(e) => {
                    eprintln!("pao persist: dropped the alerts of {}: {e}", saved.trader);
                    continue;
                }
            };
            let telegram = saved
                .telegram_chat_id
                .clone()
                .zip(self.policy.telegram_token.clone())
                .map(|(chat, token)| (self.policy.telegram_api.clone(), token, chat));
            let (tx, rx) = mpsc::channel(QUEUE);
            let status: Arc<Mutex<(Delivery, Delivery)>> = Arc::default();
            tokio::spawn(worker(
                rx,
                Target {
                    webhook: webhook_url.clone(),
                    telegram,
                    allow_local: self.policy.allow_local,
                },
                status.clone(),
            ));
            regs.insert(
                topic,
                Registration {
                    token,
                    owner: saved.owner,
                    webhook_url,
                    telegram_chat_id: saved.telegram_chat_id,
                    queue: tx,
                    status,
                    last_test_ms: 0,
                },
            );
        }
        if unowned > 0 {
            store.note(format!(
                "dropped {unowned} alert registration(s) saved before owner auth (no owner recorded)"
            ));
        }
        if rewrite {
            self.save(&regs);
        }
    }

    /// Drops each registration whose trader's owner on chain is no longer the wallet that
    /// registered it. A read that fails keeps it: every later change needs the owner anyway.
    async fn verify_owners(self) {
        let owners: Vec<(String, Option<String>)> = {
            let regs = self.regs.lock().expect("unpoisoned");
            regs.iter()
                .filter_map(|(topic, r)| match topic {
                    Topic::Trader(t) => Some((t.clone(), r.owner.clone())),
                    Topic::Session(_) => None,
                })
                .collect()
        };
        let mut dropped = Vec::new();
        for (trader, owner) in owners {
            let Ok(t) = trader.parse() else { continue };
            if let Ok(Some(now)) = self.auth.owner_now(t).await
                && owner.as_deref() != Some(now.to_string().as_str())
            {
                dropped.push(trader);
            }
        }
        if dropped.is_empty() {
            return;
        }
        let mut regs = self.regs.lock().expect("unpoisoned");
        for t in &dropped {
            regs.remove(&Topic::Trader(t.clone()));
        }
        self.save(&regs);
        if let Some(store) = &self.store {
            store.note(format!(
                "dropped the alerts of {} trader(s) whose owner changed since they registered: {}",
                dropped.len(),
                dropped.join(", ")
            ));
        }
    }

    fn save(&self, regs: &BTreeMap<Topic, Registration>) {
        let Some(store) = &self.store else { return };
        let saved: Vec<crate::persist::SavedAlert> = regs
            .iter()
            .filter_map(|(topic, r)| match topic {
                Topic::Trader(t) => Some(crate::persist::SavedAlert {
                    trader: t.clone(),
                    token_sha256: r.token.clone(),
                    token: None,
                    webhook_url: r.webhook_url.as_ref().map(|u| u.to_string()),
                    telegram_chat_id: r.telegram_chat_id.clone(),
                    owner: r.owner.clone(),
                }),
                Topic::Session(_) => None,
            })
            .collect();
        store.save_alerts(&saved);
    }

    fn emit(&self, topic: &Topic, alert: Alert) {
        let _ = self.out.send(alert.clone());
        let regs = self.regs.lock().expect("unpoisoned");
        if let Some(r) = regs.get(topic)
            && r.queue.try_send(alert).is_err()
        {
            let mut s = r.status.lock().expect("unpoisoned");
            if r.webhook_url.is_some() {
                s.0.dropped += 1;
            }
            if r.telegram_chat_id.is_some() {
                s.1.dropped += 1;
            }
        }
    }
}

/// Delivers one registration's alerts in order.
async fn worker(
    mut rx: mpsc::Receiver<Alert>,
    target: Target,
    status: Arc<Mutex<(Delivery, Delivery)>>,
) {
    while let Some(alert) = rx.recv().await {
        let (w, t) = target.deliver(&alert).await;
        let mut s = status.lock().expect("unpoisoned");
        record(&mut s.0, w);
        record(&mut s.1, t);
    }
}

fn record(d: &mut Delivery, o: Option<Outcome>) {
    let Some(o) = o else { return };
    if o.ok {
        d.delivered += 1;
    } else {
        d.failed += 1;
    }
    d.last = Some(o);
}

#[derive(Clone)]
struct Target {
    webhook: Option<reqwest::Url>,
    telegram: Option<(String, String, String)>,
    allow_local: bool,
}

impl Target {
    async fn deliver(&self, alert: &Alert) -> (Option<Outcome>, Option<Outcome>) {
        let webhook = match &self.webhook {
            Some(url) => Some(post_webhook(url, alert, self.allow_local).await),
            None => None,
        };
        let telegram = match &self.telegram {
            Some((api, token, chat)) => Some(post_telegram(api, token, chat, alert).await),
            None => None,
        };
        (webhook, telegram)
    }
}

async fn post_webhook(url: &reqwest::Url, alert: &Alert, allow_local: bool) -> Outcome {
    let client = match pinned_client(url, allow_local).await {
        Ok(c) => c,
        Err(e) => return failed(1, None, e),
    };
    with_retries(|| client.post(url.clone()).json(alert).send(), false).await
}

async fn post_telegram(api: &str, token: &str, chat: &str, alert: &Alert) -> Outcome {
    let client = match plain_client() {
        Ok(c) => c,
        Err(e) => return failed(1, None, e),
    };
    let url = format!("{api}/bot{token}/sendMessage");
    let text = format!("Ratchet (shadow mode): {}\n{}", alert.title, alert.detail);
    let body =
        serde_json::json!({ "chat_id": chat, "text": text, "disable_web_page_preview": true });
    with_retries(|| client.post(&url).json(&body).send(), true).await
}

/// Sends with up to `ATTEMPTS` tries, retrying transport errors, 429 and 5xx.
/// `hide_url` strips the URL from errors (the Telegram URL carries the bot token).
async fn with_retries<F, Fut>(send: F, hide_url: bool) -> Outcome
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = reqwest::Result<reqwest::Response>>,
{
    let mut last = Outcome::default();
    for attempt in 1..=ATTEMPTS {
        if attempt > 1 {
            tokio::time::sleep(BACKOFF[(attempt - 2) as usize]).await;
        }
        match send().await {
            Ok(r) if r.status().is_success() => {
                return Outcome {
                    ok: true,
                    attempts: attempt,
                    status: Some(r.status().as_u16()),
                    error: None,
                    ts_ms: now_ms(),
                };
            }
            Ok(r) => {
                let code = r.status();
                last = failed(attempt, Some(code.as_u16()), format!("answered {code}"));
                if !(code.is_server_error() || code == StatusCode::TOO_MANY_REQUESTS) {
                    return last;
                }
            }
            Err(e) => {
                let e = if hide_url { e.without_url() } else { e };
                last = failed(attempt, None, e.to_string());
            }
        }
    }
    last
}

fn failed(attempts: u32, status: Option<u16>, error: impl Into<String>) -> Outcome {
    Outcome {
        ok: false,
        attempts,
        status,
        error: Some(error.into()),
        ts_ms: now_ms(),
    }
}

fn plain_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())
}

/// A client that can only reach the addresses the host resolved to now, all checked public.
async fn pinned_client(url: &reqwest::Url, allow_local: bool) -> Result<reqwest::Client, String> {
    let host = url.host_str().ok_or("the webhook URL has no host")?;
    let port = url
        .port_or_known_default()
        .ok_or("the webhook URL has no port")?;
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await
        .map_err(|e| format!("can't resolve {host}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("{host} resolves to no address"));
    }
    if !allow_local && let Some(a) = addrs.iter().find(|a| !is_public(a.ip())) {
        return Err(format!(
            "{host} resolves to {}, which is not a public address",
            a.ip()
        ));
    }
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addrs)
        .build()
        .map_err(|e| e.to_string())
}

pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || first == 0x2001 && v6.segments()[1] == 0x0db8)
        }
    }
}

/// Parses a webhook URL: https (http only when local targets are allowed), no credentials.
pub fn parse_webhook(raw: &str, allow_local: bool) -> Result<reqwest::Url, String> {
    let raw = raw.trim();
    if raw.len() > MAX_URL {
        return Err(format!("webhook_url is longer than {MAX_URL} characters"));
    }
    let url = reqwest::Url::parse(raw).map_err(|e| format!("webhook_url isn't a URL: {e}"))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_local => {}
        s => return Err(format!("webhook_url must be https, not {s}")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("webhook_url must not carry a username or password".into());
    }
    let host = url.host_str().ok_or("webhook_url has no host")?;
    if !allow_local
        && let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
        && !is_public(ip)
    {
        return Err(format!(
            "webhook_url points at {ip}, which is not a public address"
        ));
    }
    if !allow_local && (host == "localhost" || host.ends_with(".localhost")) {
        return Err("webhook_url points at this machine".into());
    }
    Ok(url)
}

#[derive(Deserialize)]
struct TopicQuery {
    trader: Option<String>,
    session: Option<String>,
}

fn new_token() -> Result<String, ApiError> {
    use std::io::Read as _;
    let mut b = [0u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("no randomness: {e}"),
            )
        })?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// A token's SHA-256, hex: what a registration keeps instead of the token.
fn hash_token(token: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(token.as_bytes())
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn token_matches(r: &Registration, given: Option<&str>) -> bool {
    let given = hash_token(given.unwrap_or(""));
    let (a, b) = (r.token.as_bytes(), given.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The header carrying a registration's token on GET and DELETE, so it never sits in a URL
/// (browser history, proxy and tunnel logs). POSTs carry it in the body.
pub const TOKEN_HEADER: &str = "x-alert-token";

fn header_token(headers: &HeaderMap) -> Option<&str> {
    headers.get(TOKEN_HEADER).and_then(|v| v.to_str().ok())
}

fn not_yours() -> ApiError {
    ApiError(
        StatusCode::FORBIDDEN,
        "alerts here were set up from another browser: give its token".into(),
    )
}

fn topic(trader: Option<&str>, session: Option<&str>) -> Result<Topic, ApiError> {
    match (trader, session) {
        (Some(t), None) => Ok(Topic::Trader(pubkey(t, "trader")?.to_string())),
        (None, Some(s))
            if !s.is_empty()
                && s.len() <= 64
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') =>
        {
            Ok(Topic::Session(s.to_string()))
        }
        (None, Some(s)) => Err(bad(format!("not a session id: {s}"))),
        _ => Err(bad("give one of trader or session")),
    }
}

#[derive(Deserialize)]
struct RegisterRequest {
    trader: Option<String>,
    session: Option<String>,
    webhook_url: Option<String>,
    telegram_chat_id: Option<String>,
    token: Option<String>,
}

async fn register(
    State(alerts): State<Alerts>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<RegistrationView>, ApiError> {
    let topic = topic(req.trader.as_deref(), req.session.as_deref())?;
    let owner = alerts.owner_only(&headers, &topic).await?;
    let webhook_url = req
        .webhook_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .map(|u| parse_webhook(u, alerts.policy.allow_local))
        .transpose()
        .map_err(bad)?;
    let telegram_chat_id = req
        .telegram_chat_id
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let telegram = match (&telegram_chat_id, &alerts.policy.telegram_token) {
        (None, _) => None,
        (Some(c), _) if c.len() > 32 || !c.chars().all(|ch| ch.is_ascii_digit() || ch == '-') => {
            return Err(bad(format!("not a Telegram chat id: {c}")));
        }
        (Some(_), None) => {
            return Err(bad(
                "Telegram isn't set up on this server (no TELEGRAM_BOT_TOKEN); use a webhook",
            ));
        }
        (Some(c), Some(token)) => {
            Some((alerts.policy.telegram_api.clone(), token.clone(), c.clone()))
        }
    };
    let token = new_token()?;
    let (tx, rx) = mpsc::channel(QUEUE);
    let status: Arc<Mutex<(Delivery, Delivery)>> = Arc::default();
    let target = Target {
        webhook: webhook_url.clone(),
        telegram,
        allow_local: alerts.policy.allow_local,
    };
    {
        let mut regs = alerts.regs.lock().expect("unpoisoned");
        // A trader's owner (proven above) may replace its registration without the token.
        if let (Topic::Session(_), Some(r)) = (&topic, regs.get(&topic))
            && !token_matches(r, req.token.as_deref())
        {
            return Err(not_yours());
        }
        let is_session = |t: &Topic| matches!(t, Topic::Session(_));
        let (cap, held) = (
            if is_session(&topic) {
                MAX_SESSION_REGISTRATIONS
            } else {
                MAX_REGISTRATIONS
            },
            regs.keys()
                .filter(|t| is_session(t) == is_session(&topic))
                .count(),
        );
        if !regs.contains_key(&topic) && held >= cap {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many alert registrations on this server".into(),
            ));
        }
        regs.insert(
            topic.clone(),
            Registration {
                token: hash_token(&token),
                owner,
                webhook_url,
                telegram_chat_id,
                queue: tx,
                status: status.clone(),
                last_test_ms: 0,
            },
        );
        alerts.save(&regs);
    }
    tokio::spawn(worker(rx, target, status));
    let regs = alerts.regs.lock().expect("unpoisoned");
    let mut v = view(&topic, &regs[&topic]);
    v.token = Some(token);
    Ok(Json(v))
}

fn view(topic: &Topic, r: &Registration) -> RegistrationView {
    let (trader, session) = match topic {
        Topic::Trader(t) => (Some(t.clone()), None),
        Topic::Session(s) => (None, Some(s.clone())),
    };
    let s = r.status.lock().expect("unpoisoned");
    RegistrationView {
        trader,
        session,
        webhook_url: r.webhook_url.as_ref().map(|u| u.to_string()),
        telegram_chat_id: r.telegram_chat_id.clone(),
        webhook: s.0.clone(),
        telegram: s.1.clone(),
        token: None,
    }
}

async fn list(
    State(alerts): State<Alerts>,
    headers: HeaderMap,
    Query(q): Query<TopicQuery>,
) -> Result<Json<Option<RegistrationView>>, ApiError> {
    let topic = topic(q.trader.as_deref(), q.session.as_deref())?;
    let regs = alerts.regs.lock().expect("unpoisoned");
    match regs.get(&topic) {
        Some(r) if !token_matches(r, header_token(&headers)) => Err(not_yours()),
        r => Ok(Json(r.map(|r| view(&topic, r)))),
    }
}

async fn unregister(
    State(alerts): State<Alerts>,
    headers: HeaderMap,
    Query(q): Query<TopicQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let topic = topic(q.trader.as_deref(), q.session.as_deref())?;
    alerts.owner_only(&headers, &topic).await?;
    let mut regs = alerts.regs.lock().expect("unpoisoned");
    // A trader's owner (proven above) may remove its registration without the token.
    if let (Topic::Session(_), Some(r)) = (&topic, regs.get(&topic))
        && !token_matches(r, header_token(&headers))
    {
        return Err(not_yours());
    }
    let removed = regs.remove(&topic).is_some();
    if removed {
        alerts.save(&regs);
    }
    Ok(Json(serde_json::json!({ "removed": removed })))
}

#[derive(Serialize)]
struct TestResult {
    alert: Alert,
    webhook: Option<Outcome>,
    telegram: Option<Outcome>,
}

#[derive(Deserialize)]
struct TestRequest {
    trader: Option<String>,
    session: Option<String>,
    token: Option<String>,
}

/// Sends a test alert to the browser stream and, to the registration's holder, the webhook and
/// Telegram now.
async fn test_alert(
    State(alerts): State<Alerts>,
    headers: HeaderMap,
    Json(req): Json<TestRequest>,
) -> Result<Json<TestResult>, ApiError> {
    let topic = topic(req.trader.as_deref(), req.session.as_deref())?;
    alerts.owner_only(&headers, &topic).await?;
    let alert = Alert::new(
        &topic,
        AlertEvent::Test,
        "Test alert".into(),
        "Alerts reach you. Order alerts will look like this one.".into(),
    );
    let target = {
        let mut regs = alerts.regs.lock().expect("unpoisoned");
        match regs.get_mut(&topic) {
            Some(r) if token_matches(r, req.token.as_deref()) => {
                let now = now_ms();
                if now.saturating_sub(r.last_test_ms) < TEST_GAP_MS {
                    return Err(ApiError(
                        StatusCode::TOO_MANY_REQUESTS,
                        "one test alert every 3 seconds".into(),
                    ));
                }
                r.last_test_ms = now;
                Some((
                    Target {
                        webhook: r.webhook_url.clone(),
                        telegram: r.telegram_chat_id.clone().and_then(|c| {
                            Some((
                                alerts.policy.telegram_api.clone(),
                                alerts.policy.telegram_token.clone()?,
                                c,
                            ))
                        }),
                        allow_local: alerts.policy.allow_local,
                    },
                    r.status.clone(),
                ))
            }
            _ => None,
        }
    };
    let _ = alerts.out.send(alert.clone());
    let (webhook, telegram) = match target {
        Some((t, status)) => {
            let (w, tg) = t.deliver(&alert).await;
            let mut s = status.lock().expect("unpoisoned");
            record(&mut s.0, w.clone());
            record(&mut s.1, tg.clone());
            (w, tg)
        }
        None => (None, None),
    };
    Ok(Json(TestResult {
        alert,
        webhook,
        telegram,
    }))
}

async fn stream(
    State(alerts): State<Alerts>,
    headers: HeaderMap,
    Query(q): Query<TopicQuery>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let topic = topic(q.trader.as_deref(), q.session.as_deref())?;
    if let Topic::Trader(t) = &topic {
        alerts.auth.require_cached(&headers, t).await?;
    }
    let rx = alerts.out.subscribe();
    let s = futures::stream::unfold((rx, topic), |(mut rx, topic)| async move {
        loop {
            match rx.recv().await {
                Ok(a) if matches_topic(&a, &topic) => {
                    let sse = SseEvent::default().data(serde_json::to_string(&a).expect("json"));
                    return Some((Ok(sse), (rx, topic)));
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Ok(Sse::new(s).keep_alive(KeepAlive::default()))
}

fn matches_topic(a: &Alert, topic: &Topic) -> bool {
    match topic {
        Topic::Trader(t) => a.trader.as_ref() == Some(t),
        Topic::Session(s) => a.session.as_ref() == Some(s),
    }
}

#[cfg(test)]
#[path = "alerts_tests.rs"]
mod tests;
