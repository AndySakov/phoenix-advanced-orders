//! `pao app`: the HTTP API and static UI of Ratchet (advanced orders for Phoenix), the user
//! half of PAO, in shadow mode.
//!
//! JSON over HTTP (contract in `types.rs`), server-sent events on `/api/stream`, and the UI
//! from `crates/pao/web/` at `/`. Nothing here signs or sends: delegate and revoke return an
//! unsigned transaction for the user's own wallet, after checks and a simulation.

pub mod alerts;
mod limit;
mod stub;
pub mod types;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use futures::Stream;
use serde::Deserialize;
use serde_json::json;
use solana_pubkey::Pubkey;
use tokio::sync::broadcast;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::ServeDir;

use crate::mark::MarkTick;
use types::*;

pub const DEFAULT_PORT: u16 = 8400;
pub const GH_PAGES_ORIGIN: &str = "https://andysakov.github.io";
pub const LANDING_ORIGIN: &str = "https://ratchet.teminife.com";
const MAX_BODY: usize = 16 * 1024;
const MAX_DEMOS: usize = 4;
const MAX_DEMOS_PER_CLIENT: usize = 1;
const MAX_STREAMS: usize = 200;
const MAX_STREAMS_PER_CLIENT: usize = 8;
const MAX_ORDERS: usize = 2_000;
const MAX_LIVE_ORDERS_PER_CLIENT: usize = 20;
const TAPE: &str = "data/marks/sol-btc-fresh-600s.det";

pub struct Config {
    pub bind: std::net::IpAddr,
    pub port: u16,
    pub web_dir: PathBuf,
    /// Public names this server answers to, e.g. through a Cloudflare Tunnel.
    pub public_hosts: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: [127, 0, 0, 1].into(),
            port: DEFAULT_PORT,
            web_dir: PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/web")),
            public_hosts: Vec::new(),
        }
    }
}

/// Which events a stream subscriber sees.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Topic {
    Trader(String),
    Session(String),
}

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Mutex<Inner>>,
    events: broadcast::Sender<(Topic, Event)>,
    /// The recorded tape's new marks (repeats dropped), with arrival ms, for the replay demo.
    tape: Arc<Vec<(u64, MarkTick)>>,
    app_key: String,
    access: Arc<Access>,
    limiter: Arc<limit::Limiter>,
    demos: Arc<limit::Slots>,
    streams: Arc<limit::Slots>,
    builder: Arc<crate::fees::StatusCache>,
    taker_fees: Arc<BTreeMap<String, f64>>,
}

/// Who may call: the `Host` values this server answers to (anything else is DNS
/// rebinding), and the browser origins that may call it cross-site.
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    hosts: Vec<String>,
    origins: Vec<String>,
}

impl Access {
    /// A server on `bind:port`, also reachable as each of `public_hosts` over https.
    pub fn new(bind: std::net::IpAddr, port: u16, public_hosts: &[String]) -> Self {
        let mut hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
        if !bind.is_loopback() && !bind.is_unspecified() {
            hosts.push(SocketAddr::new(bind, port).to_string());
        }
        let mut origins = vec![GH_PAGES_ORIGIN.to_string(), LANDING_ORIGIN.to_string()];
        for h in public_hosts {
            hosts.push(h.clone());
            origins.push(format!("https://{h}"));
        }
        Self { hosts, origins }
    }

    pub fn host_ok(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h == host)
    }

    /// The listed sites, and pages served from this machine.
    pub fn origin_ok(&self, origin: &str) -> bool {
        self.origins.iter().any(|o| o == origin)
            || ["http://127.0.0.1:", "http://localhost:"].iter().any(|p| {
                origin
                    .strip_prefix(p)
                    .is_some_and(|port| port.parse::<u16>().is_ok())
            })
    }
}

/// A public host name as given to `--public-host`: a bare DNS name, lowercased.
pub fn public_host(s: &str) -> anyhow::Result<String> {
    let h = s.trim().to_ascii_lowercase();
    anyhow::ensure!(
        !h.is_empty()
            && h.len() <= 253
            && h.split('.').count() >= 2
            && h.split('.')
                .all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')),
        "--public-host takes a bare name like ratchet-app.teminife.com, got {s:?}"
    );
    Ok(h)
}

#[derive(Default)]
struct Inner {
    orders: BTreeMap<String, OrderView>,
    /// Who placed each order, for the per-client cap.
    placed_by: BTreeMap<String, String>,
    next_id: u64,
    next_session: u64,
    ledger: crate::fees::Ledger,
}

impl AppState {
    pub fn new(tape: Vec<(u64, MarkTick)>, app_key: Pubkey, access: Access) -> Self {
        // The feed repeats each market's last mark about every 50 ms: keep only new ones.
        let mut seen: BTreeMap<String, (u64, u32)> = BTreeMap::new();
        let tape = tape
            .into_iter()
            .filter(|(_, t)| {
                seen.insert(t.symbol.clone(), (t.slot, t.slot_index))
                    != Some((t.slot, t.slot_index))
            })
            .collect();
        Self {
            inner: Arc::default(),
            events: broadcast::channel(1024).0,
            tape: Arc::new(tape),
            app_key: app_key.to_string(),
            access: Arc::new(access),
            limiter: Arc::default(),
            demos: limit::Slots::new(MAX_DEMOS_PER_CLIENT, MAX_DEMOS),
            streams: limit::Slots::new(MAX_STREAMS_PER_CLIENT, MAX_STREAMS),
            builder: Arc::new(crate::fees::StatusCache::new(
                None,
                crate::executor::our_builder(),
            )),
            taker_fees: Arc::default(),
        }
    }

    /// Reads our builder's state from chain through `rpc`, and estimates fees at the listed
    /// taker fees in `snapshot` (`data/exchange/snapshot.json`).
    pub fn with_fees(
        mut self,
        rpc: crate::rpc::SolanaRpc,
        snapshot: &[u8],
    ) -> anyhow::Result<Self> {
        self.builder = Arc::new(crate::fees::StatusCache::new(
            Some(rpc),
            crate::executor::our_builder(),
        ));
        self.taker_fees = Arc::new(crate::fees::taker_fee_rates(snapshot)?);
        Ok(self)
    }

    fn publish(&self, topic: Topic, event: Event) {
        if let Event::Sim {
            order_id,
            fill: Some(fill),
            ..
        } = &event
        {
            let mut inner = self.inner.lock().expect("lock");
            let symbol = inner
                .orders
                .get(order_id)
                .map(|o| o.symbol.clone())
                .unwrap_or_default();
            let (trader, session) = match (inner.orders.get(order_id), &topic) {
                (Some(o), _) => (o.trader.clone(), None),
                (None, Topic::Trader(t)) => (t.clone(), None),
                (None, Topic::Session(s)) => (String::new(), Some(s.clone())),
            };
            inner.ledger.record(crate::fees::LedgerEntry {
                order_id: order_id.clone(),
                trader,
                session,
                symbol,
                ts_ms: now_ms(),
                fill: crate::fees::Fill {
                    lots: fill.lots,
                    avg_price: fill.avg_price,
                    quote_usdc: fill.quote_usdc,
                    phoenix_fee_usdc: fill.phoenix_fee_usdc,
                    builder_fee_usdc: fill.builder_fee_usdc,
                },
            });
        }
        let _ = self.events.send((topic, event));
    }
}

/// The marks in a det recording, with the ms each arrived.
pub fn tape_marks(file: &[u8]) -> anyhow::Result<Vec<(u64, MarkTick)>> {
    use det::Recordable as _;
    Ok(det::file::decode_log_file(file)?
        .into_iter()
        .filter(|r| r.source == det::Source::Event)
        .filter_map(|r| {
            let (&live, bytes) = r.payload.split_first()?;
            let tick = (live == 1).then(|| MarkTick::decode(bytes)).flatten()?;
            Some((r.arrived.unix_nanos / 1_000_000, tick))
        })
        .collect())
}

pub fn router(state: AppState, web_dir: &std::path::Path) -> Router {
    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api/wallet/{owner}/traders", get(wallet_traders))
        .route("/api/trader/{trader}", get(trader))
        .route("/api/sample-traders", get(sample_traders))
        .route("/api/delegate", post(delegate))
        .route("/api/revoke", post(revoke))
        .route("/api/delegate/verify", post(verify_delegation))
        .route("/api/orders", post(create_order).get(list_orders))
        .route("/api/orders/{id}", delete(cancel_order))
        .route("/api/demo", post(demo))
        .route("/api/stream", get(stream))
        .route("/api/fees", get(fees))
        .merge(alerts::router(&state.events, alerts::Policy::from_env()))
        .layer(RequestBodyLimitLayer::new(MAX_BODY))
        .layer(cors(state.access.clone()));
    let app = if web_dir.join("index.html").is_file() {
        api.fallback_service(ServeDir::new(web_dir))
    } else {
        api.route("/", get(no_ui))
    };
    app.layer(axum::middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Refuses a request whose `Host` isn't this server (DNS rebinding), a state-changing
/// request from a browser page on another site (CSRF; a request without `Origin` isn't from
/// a page, so it passes), and a client over its rate.
async fn guard(
    State(state): State<AppState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    match check(&state, req.method(), req.uri().path(), req.headers(), peer) {
        Ok(client) => {
            req.extensions_mut().insert(client);
            next.run(req).await
        }
        Err(refused) => refused,
    }
}

fn check(
    state: &AppState,
    method: &Method,
    path: &str,
    headers: &axum::http::HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<limit::Client, Response> {
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let mut host = headers.get_all(header::HOST).iter();
    let one_host = match (host.next(), host.next()) {
        (Some(h), None) => h.to_str().ok(),
        _ => None,
    };
    if !one_host.is_some_and(|h| state.access.host_ok(h)) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("forbidden host: open http://{}", state.access.hosts[0]),
        )
        .into_response());
    }
    let changes = ![Method::GET, Method::HEAD, Method::OPTIONS].contains(method);
    if changes && header(header::ORIGIN).is_some_and(|o| !state.access.origin_ok(o)) {
        return Err(ApiError(StatusCode::FORBIDDEN, "forbidden origin".into()).into_response());
    }
    let client = limit::Client::of(
        peer,
        header(axum::http::HeaderName::from_static("cf-connecting-ip")),
    );
    if let Err(secs) = state.limiter.take(
        &client.0,
        limit::Class::of(method, path),
        std::time::Instant::now(),
    ) {
        let mut r = ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            format!("too many requests: try again in {secs} s"),
        )
        .into_response();
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        return Err(r);
    }
    Ok(client)
}

fn cors(access: Arc<Access>) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin.to_str().is_ok_and(|o| access.origin_ok(o))
        }))
        .allow_methods([Method::GET, Method::POST, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE])
}

const USAGE: &str =
    "usage: pao app [--port 8400] [--bind 127.0.0.1] [--web DIR] [--public-host NAME]...";

/// `pao app [--port N] [--bind ADDR] [--web DIR] [--public-host NAME]...`.
pub async fn run_cli(mut args: Vec<String>) -> anyhow::Result<()> {
    let mut take = |flag: &str| -> anyhow::Result<Option<String>> {
        let Some(i) = args.iter().position(|a| a == flag) else {
            return Ok(None);
        };
        anyhow::ensure!(i + 1 < args.len(), "{flag} needs a value");
        let v = args.remove(i + 1);
        args.remove(i);
        Ok(Some(v))
    };
    let mut config = Config::default();
    if let Some(p) = take("--port")? {
        config.port = p.parse()?;
    }
    if let Some(b) = take("--bind")? {
        config.bind = b.parse()?;
    }
    if let Some(w) = take("--web")? {
        config.web_dir = w.into();
    }
    while let Some(h) = take("--public-host")? {
        config.public_hosts.push(public_host(&h)?);
    }
    anyhow::ensure!(args.is_empty(), "{USAGE}");
    serve(config).await
}

pub async fn serve(config: Config) -> anyhow::Result<()> {
    let tape = tape_marks(&std::fs::read(TAPE)?)?;
    let app_key = crate::delegate::delegate_pubkey(std::path::Path::new("keys"))?;
    let access = Access::new(config.bind, config.port, &config.public_hosts);
    let state = AppState::new(tape, app_key, access).with_fees(
        crate::rpc::SolanaRpc::from_env(),
        &std::fs::read("data/exchange/snapshot.json")?,
    )?;
    // The first sample scan takes about 30 s on public RPC: start it now so it's cached by the
    // time someone opens the read-only demo.
    tokio::spawn(async {
        if let Ok(metadata) = crate::account::exchange_metadata() {
            let rpc = crate::rpc::SolanaRpc::from_env();
            let _ = crate::account::sample_traders(&rpc, metadata, "SOL", 10).await;
        }
    });
    let app = router(state, &config.web_dir);
    let addr = SocketAddr::new(config.bind, config.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("Ratchet, advanced orders for Phoenix (shadow mode): http://{addr}");
    for h in &config.public_hosts {
        println!("  also answering as https://{h}");
    }
    println!("Every transaction is simulated against mainnet; nothing is sent from here.");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn pubkey(s: &str, what: &str) -> Result<Pubkey, ApiError> {
    s.parse()
        .map_err(|_| bad(format!("{what} is not a Solana address: {s}")))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

async fn no_ui() -> Html<&'static str> {
    Html(
        "<!doctype html><title>Ratchet</title><p>Ratchet, advanced orders for Phoenix. Shadow \
         mode: every transaction is simulated against mainnet; nothing is sent. The UI isn't built \
         yet (crates/pao/web/index.html). The API is at <a href=/api/health>/api/health</a>.",
    )
}

async fn health(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        ok: true,
        mode: "shadow",
        app_key: state.app_key.clone(),
        builder: crate::executor::our_builder().to_string(),
        builder_onboarded: state.builder.get().await.is_some_and(|s| s.onboarded),
        stubs: stub::ROUTES.to_vec(),
    })
}

/// A chain or Phoenix API read that failed upstream: 502 with the reason.
fn upstream(e: anyhow::Error) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}"))
}

async fn wallet_traders(
    State(state): State<AppState>,
    Path(owner): Path<String>,
) -> Result<Json<Vec<TraderView>>, ApiError> {
    let owner = pubkey(&owner, "owner")?;
    let metadata = crate::account::exchange_metadata().map_err(upstream)?;
    let rpc = crate::rpc::SolanaRpc::from_env();
    let views = crate::account::read_wallet(&rpc, metadata, owner, state.app_key.parse().ok())
        .await
        .map_err(upstream)?;
    Ok(Json(views.into_iter().map(Into::into).collect()))
}

async fn trader(
    State(state): State<AppState>,
    Path(trader): Path<String>,
) -> Result<Json<TraderView>, ApiError> {
    let trader = pubkey(&trader, "trader")?;
    let metadata = crate::account::exchange_metadata().map_err(upstream)?;
    let rpc = crate::rpc::SolanaRpc::from_env();
    crate::account::read_trader(&rpc, metadata, trader, state.app_key.parse().ok())
        .await
        .map_err(upstream)?
        .map(|v| Json(v.into()))
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                format!("no Phoenix trader account at {trader}"),
            )
        })
}

#[derive(Deserialize)]
struct SymbolQuery {
    symbol: Option<String>,
}

async fn sample_traders(Query(q): Query<SymbolQuery>) -> Result<Json<Vec<SampleTrader>>, ApiError> {
    let symbol = q.symbol.as_deref().unwrap_or("SOL");
    let metadata = crate::account::exchange_metadata().map_err(upstream)?;
    if metadata.get_market(symbol).is_none() {
        return Err(bad(format!("unknown market {symbol}")));
    }
    let rpc = crate::rpc::SolanaRpc::from_env();
    let samples = crate::account::sample_traders(&rpc, metadata, symbol, 10)
        .await
        .map_err(upstream)?;
    Ok(Json(samples.into_iter().map(Into::into).collect()))
}

async fn delegate(
    State(state): State<AppState>,
    Json(req): Json<OwnerTrader>,
) -> Result<Json<crate::delegation::Review>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    let trader = pubkey(&req.trader, "trader")?;
    let app_key = pubkey(&state.app_key, "app key")?;
    let rpc = crate::rpc::SolanaRpc::from_env();
    crate::delegation::prepare_delegate(&rpc, owner, trader, app_key)
        .await
        .map(Json)
        .map_err(rpc_failed)
}

async fn revoke(Json(req): Json<OwnerTrader>) -> Result<Json<crate::delegation::Review>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    let trader = pubkey(&req.trader, "trader")?;
    let rpc = crate::rpc::SolanaRpc::from_env();
    crate::delegation::prepare_revoke(&rpc, owner, trader)
        .await
        .map(Json)
        .map_err(rpc_failed)
}

#[derive(Deserialize)]
struct VerifyRequest {
    owner: String,
    trader: String,
    action: String,
    signature: String,
    reviewed_lamports_out: Option<u64>,
}

/// Reads a delegation or revoke the user's wallet sent back from chain.
async fn verify_delegation(
    State(state): State<AppState>,
    Json(req): Json<VerifyRequest>,
) -> Result<Json<crate::delegation::Landed>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    let trader = pubkey(&req.trader, "trader")?;
    let action = match req.action.as_str() {
        "delegate" => crate::delegation::Action::Delegate {
            app_key: pubkey(&state.app_key, "app key")?,
        },
        "revoke" => crate::delegation::Action::Revoke,
        other => return Err(bad(format!("action is delegate or revoke, not {other}"))),
    };
    if !bs58::decode(&req.signature)
        .into_vec()
        .is_ok_and(|s| s.len() == 64)
    {
        return Err(bad(format!("not a signature: {}", req.signature)));
    }
    let rpc = crate::rpc::SolanaRpc::from_env();
    crate::delegation::verify(
        &rpc,
        owner,
        trader,
        action,
        &req.signature,
        req.reviewed_lamports_out,
    )
    .await
    .map(Json)
    .map_err(rpc_failed)
}

fn rpc_failed(e: anyhow::Error) -> ApiError {
    ApiError(
        StatusCode::BAD_GATEWAY,
        format!("reading the chain failed: {e}"),
    )
}

async fn create_order(
    State(state): State<AppState>,
    Extension(client): Extension<limit::Client>,
    Json(req): Json<NewOrder>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let trader = pubkey(&req.trader, "trader")?.to_string();
    req.spec.validate().map_err(bad)?;
    let symbol = req.symbol.trim().to_ascii_uppercase();
    if symbol.is_empty() {
        return Err(bad("symbol is empty"));
    }
    let order = {
        let mut inner = state.inner.lock().expect("unpoisoned");
        let live = |o: &OrderView| matches!(o.state, OrderState::Armed | OrderState::Fired);
        let mine = inner
            .placed_by
            .iter()
            .filter(|(id, c)| **c == client.0 && inner.orders.get(*id).is_some_and(live))
            .count();
        if mine >= MAX_LIVE_ORDERS_PER_CLIENT {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "you have {MAX_LIVE_ORDERS_PER_CLIENT} live orders: cancel one to arm another"
                ),
            ));
        }
        if inner.orders.len() >= MAX_ORDERS {
            // Forget the oldest finished order to make room; refuse if every one is live.
            let oldest = inner
                .orders
                .values()
                .filter(|o| !live(o))
                .min_by_key(|o| o.created_ms)
                .map(|o| o.order_id.clone())
                .ok_or_else(|| {
                    ApiError(StatusCode::SERVICE_UNAVAILABLE, "order book is full".into())
                })?;
            inner.orders.remove(&oldest);
            inner.placed_by.remove(&oldest);
        }
        inner.next_id += 1;
        let order = OrderView {
            order_id: format!("o{}", inner.next_id),
            trader: trader.clone(),
            symbol,
            spec: req.spec,
            state: OrderState::Armed,
            detail: "stub: recorded, not running yet (the runtime isn't wired in)".into(),
            created_ms: now_ms(),
        };
        inner.orders.insert(order.order_id.clone(), order.clone());
        inner
            .placed_by
            .insert(order.order_id.clone(), client.0.clone());
        order
    };
    let id = order.order_id.clone();
    state.publish(Topic::Trader(trader), Event::Order { order });
    Ok(Json(json!({ "order_id": id })))
}

#[derive(Deserialize)]
struct TraderQuery {
    trader: Option<String>,
}

async fn list_orders(
    State(state): State<AppState>,
    Query(q): Query<TraderQuery>,
) -> Json<Vec<OrderView>> {
    let inner = state.inner.lock().expect("unpoisoned");
    Json(
        inner
            .orders
            .values()
            .filter(|o| q.trader.as_ref().is_none_or(|t| &o.trader == t))
            .cloned()
            .collect(),
    )
}

async fn cancel_order(
    State(state): State<AppState>,
    Extension(client): Extension<limit::Client>,
    Path(id): Path<String>,
) -> Result<Json<OrderView>, ApiError> {
    let order = {
        let mut inner = state.inner.lock().expect("unpoisoned");
        // Only whoever placed an order may cancel it (until wallet sign-in exists, "whoever"
        // is the client: the visitor's IP behind the tunnel).
        if inner.placed_by.get(&id).is_some_and(|c| *c != client.0) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!("order {id} was placed by someone else"),
            ));
        }
        let o = inner
            .orders
            .get_mut(&id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no order {id}")))?;
        if o.state == OrderState::Armed || o.state == OrderState::Fired {
            o.state = OrderState::Cancelled;
            o.detail = "cancelled".into();
        }
        o.clone()
    };
    state.publish(
        Topic::Trader(order.trader.clone()),
        Event::Order {
            order: order.clone(),
        },
    );
    Ok(Json(order))
}

async fn demo(
    State(state): State<AppState>,
    Extension(client): Extension<limit::Client>,
    Json(req): Json<DemoRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(t) = &req.trader {
        pubkey(t, "trader")?;
    }
    let speed = req.speed.unwrap_or(8.0);
    if !(speed.is_finite() && (0.5..=64.0).contains(&speed)) {
        return Err(bad("speed must be 0.5..=64"));
    }
    let slot = state.demos.take(&client).map_err(|r| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            match r {
                limit::Refused::Client => {
                    "your demo is still running: watch it or wait for it to end".into()
                }
                limit::Refused::Everyone => {
                    format!("{MAX_DEMOS} demos are already running: wait for one to finish")
                }
            },
        )
    })?;
    let session_id = {
        let mut inner = state.inner.lock().expect("unpoisoned");
        inner.next_session += 1;
        format!("s{}", inner.next_session)
    };
    let (s, id) = (state.clone(), session_id.clone());
    tokio::spawn(async move {
        stub::replay_marks(s, id, speed).await;
        drop(slot);
    });
    Ok(Json(json!({ "session_id": session_id })))
}

#[derive(Deserialize)]
struct StreamQuery {
    trader: Option<String>,
    session: Option<String>,
}

async fn stream(
    State(state): State<AppState>,
    Extension(client): Extension<limit::Client>,
    Query(q): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let topic = match (q.trader, q.session) {
        (Some(t), None) => Topic::Trader(pubkey(&t, "trader")?.to_string()),
        (None, Some(s)) => Topic::Session(s),
        _ => return Err(bad("give one of trader= or session=")),
    };
    let slot = state.streams.take(&client).map_err(|r| match r {
        limit::Refused::Client => ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            format!("you have {MAX_STREAMS_PER_CLIENT} streams open: close one"),
        ),
        limit::Refused::Everyone => ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{MAX_STREAMS} streams are open: try again shortly"),
        ),
    })?;
    let rx = state.events.subscribe();
    let ticker = matches!(topic, Topic::Trader(_)).then(|| {
        let mut i = tokio::time::interval(Duration::from_secs(1));
        i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        i
    });
    let s = futures::stream::unfold(
        (rx, ticker, 0usize, state, topic, slot),
        |(mut rx, mut ticker, mut n, state, topic, slot)| async move {
            loop {
                let next = tokio::select! {
                    r = rx.recv() => match r {
                        Ok((t, e)) if t == topic => Some(e),
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => None,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    },
                    _ = async { ticker.as_mut().expect("some").tick().await }, if ticker.is_some() => {
                        n += 1;
                        stub::tape_mark(&state.tape, n)
                    }
                };
                if let Some(e) = next {
                    let sse = SseEvent::default().data(serde_json::to_string(&e).expect("json"));
                    return Some((Ok(sse), (rx, ticker, n, state, topic, slot)));
                }
            }
        },
    );
    Ok(Sse::new(s).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct FeesQuery {
    volume: Option<f64>,
    symbol: Option<String>,
}

/// The simulated fees ledger and our builder's state, with an estimate when `volume` is given.
async fn fees(
    State(state): State<AppState>,
    Query(q): Query<FeesQuery>,
) -> Result<Json<crate::fees::FeesView>, ApiError> {
    let estimate = match q.volume {
        None => None,
        Some(v) if !(v.is_finite() && v >= 0.0) => return Err(bad("volume must be 0 or more")),
        Some(v) => {
            let symbol = q.symbol.as_deref().unwrap_or("SOL").to_uppercase();
            let rate = state
                .taker_fees
                .get(&symbol)
                .ok_or_else(|| bad(format!("no listed taker fee for {symbol}")))?;
            Some(crate::fees::estimate(v, *rate))
        }
    };
    let status = state.builder.get().await;
    let inner = state.inner.lock().expect("lock");
    let mut view =
        crate::fees::FeesView::new(crate::executor::our_builder(), status, &inner.ledger);
    view.estimate = estimate;
    Ok(Json(view))
}

#[cfg(test)]
mod tests;
