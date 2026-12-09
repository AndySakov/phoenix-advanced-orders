//! `pao app`: the HTTP API and static UI of Ratchet (smart orders for Phoenix), the user
//! half of PAO, in shadow mode.
//!
//! JSON over HTTP (contract in `types.rs`), server-sent events on `/api/stream`, and the UI
//! from `crates/pao/web/` at `/`. Nothing here signs or sends: delegate and revoke return an
//! unsigned transaction for the user's own wallet, after checks and a simulation.

pub mod alerts;
pub mod auth;
pub mod events;
mod health;
mod limit;
pub mod types;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use futures::Stream;
use serde::Deserialize;
use serde_json::json;
use solana_pubkey::Pubkey;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::ServeDir;

use types::*;

pub const DEFAULT_PORT: u16 = 8400;
pub const LANDING_ORIGIN: &str = "https://ratchet.teminife.com";
/// The GitHub Pages build of the site. It is another site, so the session cookie never reaches
/// it: it may read, and signing in and every change happen on the app itself.
pub const GH_PAGES_ORIGIN: &str = "https://andysakov.github.io";
const MAX_BODY: usize = 16 * 1024;
const MAX_DEMOS: usize = 4;
const MAX_DEMOS_PER_CLIENT: usize = 1;
const MAX_STREAMS: usize = 200;
const MAX_STREAMS_PER_CLIENT: usize = 8;
const MAX_LIVE_ORDERS_PER_CLIENT: usize = 20;
/// Sample traders listed per market.
const SAMPLES_SHOWN: usize = 10;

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

/// A live trader's trading wallet (its position authority, which pays its sends) and that
/// wallet's balance in lamports.
pub type FeeWallet = Arc<
    dyn Fn(Pubkey) -> futures::future::BoxFuture<'static, anyhow::Result<(Pubkey, u64)>>
        + Send
        + Sync,
>;

/// Under this the owner is told to top the trading wallet up.
const LOW_SOL_LAMPORTS: u64 = 10_000_000;
/// The most one send costs: two signatures and the highest priority fee Ratchet pays.
const ONE_SEND_LAMPORTS: u64 = crate::landing::MAX_PRIORITY_FEE_LAMPORTS + 2 * 5_000;

fn fee_wallet_view(wallet: Pubkey, lamports: u64) -> crate::app::types::FeeWalletView {
    crate::app::types::FeeWalletView {
        address: wallet.to_string(),
        sol: lamports as f64 / 1e9,
        low: lamports < LOW_SOL_LAMPORTS,
        can_send: lamports >= ONE_SEND_LAMPORTS,
    }
}

fn chain_fee_wallet() -> FeeWallet {
    Arc::new(|trader| {
        Box::pin(async move {
            let rpc = crate::rpc::SolanaRpc::from_env();
            let wallet = crate::chain::trader(&rpc, trader).await?.position_authority;
            Ok((wallet, crate::chain::lamports(&rpc, wallet).await?))
        })
    })
}

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Mutex<Inner>>,
    runtime: crate::runtime::Runtime,
    app_key: String,
    access: Arc<Access>,
    limiter: Arc<limit::Limiter>,
    demos: Arc<limit::Slots>,
    streams: Arc<limit::Slots>,
    ledger: Arc<Mutex<crate::fees::Ledger>>,
    /// Where the live world's fills are kept, once [`AppState::with_store`] gives a store.
    fills_store: Arc<std::sync::OnceLock<Arc<crate::persist::Store>>>,
    /// Each trader's last events, for a page that loads after them.
    history: Arc<Mutex<events::History>>,
    /// Owner sign-in: what changes a trader's orders or alerts needs its owner's session.
    auth: Arc<auth::Auth>,
    builder: Arc<crate::fees::StatusCache>,
    taker_fees: Arc<BTreeMap<String, f64>>,
    /// Per-trader Privy wallets as delegate keys; `None`: the local key for every trader.
    privy: Option<Arc<crate::privy::Privy>>,
    /// Live mode: whose transactions are sent for real. `None`: shadow mode for everyone.
    live: Option<Arc<crate::live::LiveConfig>>,
    /// Where orders, events and alerts are kept across restarts. `None`: memory only.
    store: Option<Arc<crate::persist::Store>>,
    fee_wallet: FeeWallet,
    /// Each trader owner's page settings: dismissed orders, price alerts, notification flags.
    prefs: Arc<Prefs>,
}

/// Owners' page settings per trader, kept as one JSON document each: in `dir` (0600) when
/// there is one, else in memory.
#[derive(Default)]
pub struct Prefs {
    dir: Option<PathBuf>,
    mem: Mutex<BTreeMap<String, serde_json::Value>>,
}

/// The most a trader's settings may take.
const MAX_PREFS_BYTES: usize = 12 * 1024;

impl Prefs {
    fn path(&self, trader: &Pubkey) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|d| d.join(format!("prefs-{trader}.json")))
    }
    fn get(&self, trader: &Pubkey) -> serde_json::Value {
        if let Some(v) = self
            .mem
            .lock()
            .expect("unpoisoned")
            .get(&trader.to_string())
        {
            return v.clone();
        }
        self.path(trader)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| json!({}))
    }
    fn put(&self, trader: &Pubkey, v: serde_json::Value) -> std::io::Result<()> {
        if let Some(p) = self.path(trader) {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            auth::write_private(&p, &v.to_string())?;
        }
        self.mem
            .lock()
            .expect("unpoisoned")
            .insert(trader.to_string(), v);
        Ok(())
    }
}

/// Who may call: the `Host` values this server answers to (anything else is DNS
/// rebinding), and the browser origins that may call it cross-site.
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    hosts: Vec<String>,
    origins: Vec<String>,
    public: Vec<String>,
}

impl Access {
    /// A server on `bind:port`, also reachable as each of `public_hosts` over https.
    pub fn new(bind: std::net::IpAddr, port: u16, public_hosts: &[String]) -> Self {
        let mut hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
        if !bind.is_loopback() && !bind.is_unspecified() {
            hosts.push(SocketAddr::new(bind, port).to_string());
        }
        let mut origins = vec![LANDING_ORIGIN.to_string()];
        for h in public_hosts {
            hosts.push(h.clone());
            origins.push(format!("https://{h}"));
        }
        Self {
            hosts,
            origins,
            public: public_hosts.to_vec(),
        }
    }

    pub fn host_ok(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h == host)
    }

    /// Where a page load on `host` belongs instead: the first public host, when `host` is
    /// another public name of this server. Sessions are per host, so one name means one sign-in.
    fn canonical(&self, host: &str) -> Option<&str> {
        let (first, others) = self.public.split_first()?;
        others.iter().any(|h| h == host).then_some(first.as_str())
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
    /// Who placed each order, for the per-client cap.
    placed_by: BTreeMap<String, String>,
    /// Arms in flight per client, counted against the cap until `placed_by` has them.
    arming: BTreeMap<String, usize>,
}

/// A client's slot under the cap while its arm is in flight; dropping it frees the slot.
struct Arming {
    inner: Arc<Mutex<Inner>>,
    client: String,
}

impl Drop for Arming {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().expect("unpoisoned");
        if let Some(n) = inner.arming.get_mut(&self.client) {
            *n -= 1;
            if *n == 0 {
                inner.arming.remove(&self.client);
            }
        }
    }
}

impl AppState {
    /// `runtime` holds and runs the orders and demos.
    pub fn new(app_key: Pubkey, access: Access, runtime: crate::runtime::Runtime) -> Self {
        let ledger = Arc::new(Mutex::new(crate::fees::Ledger::default()));
        let fills_store = Arc::new(std::sync::OnceLock::new());
        tokio::spawn(record_fills(
            runtime.published(),
            ledger.clone(),
            fills_store.clone(),
        ));
        let history = Arc::new(Mutex::new(events::History::default()));
        tokio::spawn(events::record(runtime.published(), history.clone()));
        Self {
            inner: Arc::default(),
            ledger,
            fills_store,
            history,
            auth: Arc::new(auth::Auth::mainnet()),
            builder: Arc::new(crate::fees::StatusCache::new(
                None,
                crate::executor::our_builder(),
            )),
            taker_fees: Arc::default(),
            runtime,
            app_key: app_key.to_string(),
            access: Arc::new(access),
            limiter: Arc::default(),
            demos: limit::Slots::new(MAX_DEMOS_PER_CLIENT, MAX_DEMOS),
            streams: limit::Slots::new(MAX_STREAMS_PER_CLIENT, MAX_STREAMS),
            privy: None,
            live: None,
            store: None,
            fee_wallet: chain_fee_wallet(),
            prefs: Arc::default(),
        }
    }

    /// Keeps owners' page settings in `dir`.
    pub fn with_prefs_dir(mut self, dir: PathBuf) -> Self {
        self.prefs = Arc::new(Prefs {
            dir: Some(dir),
            mem: Mutex::default(),
        });
        self
    }

    /// Reads live traders' trading wallets with `f` instead of from mainnet.
    pub fn with_fee_wallet(mut self, f: FeeWallet) -> Self {
        self.fee_wallet = f;
        self
    }

    /// Checks owners with `auth` instead of reading them from mainnet.
    pub fn with_auth(mut self, auth: Arc<auth::Auth>) -> Self {
        self.auth = auth;
        self
    }

    /// Takes back the events `store` kept and keeps events and alert registrations there.
    /// The runtime keeps its orders in the same store.
    pub fn with_store(mut self, store: Arc<crate::persist::Store>) -> Self {
        *self.history.lock().expect("lock") = events::History::restored(store.clone());
        {
            let mut ledger = self.ledger.lock().expect("lock");
            let since_start = std::mem::take(&mut *ledger);
            for e in store
                .fills()
                .into_iter()
                .chain(since_start.entries().cloned())
            {
                ledger.record(e);
            }
        }
        let _ = self.fills_store.set(store.clone());
        self.inner.lock().expect("unpoisoned").placed_by = store.order_clients();
        self.store = Some(store);
        self
    }

    /// Delegate to each trader's own Privy wallet instead of the local key.
    pub fn with_privy(self, privy: Option<crate::privy::Privy>) -> Self {
        self.with_shared_privy(privy.map(Arc::new))
    }

    pub fn with_shared_privy(mut self, privy: Option<Arc<crate::privy::Privy>>) -> Self {
        self.privy = privy;
        self
    }

    /// Reports `live`'s traders as live. The runtime must have been built with the same.
    pub fn with_live(mut self, live: Option<crate::live::LiveConfig>) -> Self {
        self.live = live.map(Arc::new);
        self
    }

    fn is_live(&self, trader: &str) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| trader.parse::<Pubkey>().is_ok_and(|t| l.is_live(&t)))
    }

    /// The key `trader` delegates to: its Privy wallet if it has one (Privy on), else the
    /// local key.
    async fn app_key_for(&self, trader: Pubkey) -> Option<Pubkey> {
        match &self.privy {
            Some(p) => p.known(trader).await.and_then(|w| w.pubkey().ok()),
            None => self.app_key.parse().ok(),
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
}

pub fn router(state: AppState, web_dir: &std::path::Path) -> Router {
    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api/wallet/{owner}/traders", get(wallet_traders))
        .route("/api/trader/{trader}", get(trader))
        .route("/api/trader/{trader}/health", get(health::trader_health))
        .route("/api/trader/{trader}/prefs", get(get_prefs).put(put_prefs))
        .route("/api/sample-traders", get(sample_traders))
        .route("/api/delegate", post(delegate))
        .route("/api/revoke", post(revoke))
        .route("/api/delegate/verify", post(verify_delegation))
        .route("/api/orders", post(create_order).get(list_orders))
        .route("/api/orders/{id}", delete(cancel_order))
        .route("/api/demo", post(demo))
        .route("/api/demo/{session}/orders", post(demo_order))
        .route("/api/stream", get(stream))
        .route("/api/events", get(trader_events))
        .route("/api/fees", get(fees))
        .route("/api/templates", get(templates))
        .merge(alerts::router_stored(
            state.runtime.published(),
            alerts::Policy::from_env(),
            state.auth.clone(),
            state.store.clone(),
        ))
        .merge(auth::router(state.auth.clone()))
        .layer(axum::middleware::from_fn_with_state(
            state.auth.clone(),
            auth::refresh,
        ))
        .layer(RequestBodyLimitLayer::new(MAX_BODY))
        .layer(cors(state.access.clone()));
    let app = if web_dir.join("index.html").is_file() {
        api.fallback_service(
            axum::routing::get_service(ServeDir::new(web_dir))
                .layer(axum::middleware::map_response(revalidate)),
        )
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
    let uri = req
        .uri()
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_string();
    match check(&state, req.method(), &uri, req.headers(), peer) {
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
    uri: &str,
    headers: &axum::http::HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<limit::Client, Response> {
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let mut host = headers.get_all(header::HOST).iter();
    let one_host = match (host.next(), host.next()) {
        (Some(h), None) => h.to_str().ok(),
        _ => None,
    };
    let Some(host) = one_host.filter(|h| state.access.host_ok(h)) else {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("forbidden host: open http://{}", state.access.hosts[0]),
        )
        .into_response());
    };
    if [Method::GET, Method::HEAD].contains(method)
        && !uri.starts_with("/api/")
        && let Some(to) = state.access.canonical(host)
    {
        return Err(
            axum::response::Redirect::permanent(&format!("https://{to}{uri}")).into_response(),
        );
    }
    let path = uri.split('?').next().unwrap_or(uri);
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
        .allow_origin(AllowOrigin::predicate(
            move |origin: &HeaderValue, parts| {
                let reads = || {
                    let m = if parts.method == Method::OPTIONS {
                        parts
                            .headers
                            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
                            .and_then(|m| Method::from_bytes(m.as_bytes()).ok())
                    } else {
                        Some(parts.method.clone())
                    };
                    m.is_some_and(|m| m == Method::GET || m == Method::HEAD)
                };
                origin
                    .to_str()
                    .is_ok_and(|o| access.origin_ok(o) || (o == GH_PAGES_ORIGIN && reads()))
            },
        ))
        .allow_methods([Method::GET, Method::POST, Method::DELETE])
        .allow_headers([
            header::CONTENT_TYPE,
            header::HeaderName::from_static(alerts::TOKEN_HEADER),
        ])
        // The owner's session cookie goes with requests from these origins only.
        .allow_credentials(true)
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
    let app_key = crate::delegate::delegate_pubkey(std::path::Path::new("keys"))?;
    let access = Access::new(config.bind, config.port, &config.public_hosts);
    let privy = crate::privy::Privy::from_env(std::path::Path::new("keys"))?.map(Arc::new);
    let live = match (crate::live::LiveConfig::from_env()?, &privy) {
        (Some(_), None) => {
            println!(
                "RATCHET_LIVE_TRADERS is set but Privy isn't (PRIVY_APP_ID, PRIVY_APP_SECRET): \
                 nothing can sign, so every trader stays in shadow mode"
            );
            None
        }
        (live, _) => live,
    };
    let store = Arc::new(crate::persist::Store::open(
        std::path::Path::new("keys").join("state"),
    )?);
    println!(
        "Orders, pending live sends, events and alerts are kept in {}",
        store.dir().display()
    );
    let runtime = crate::runtime::Runtime::mainnet_live(
        crate::executor::our_builder(),
        live.clone().zip(privy.clone()),
        Some(store.clone()),
    )?;
    match &privy {
        Some(p) => println!(
            "Delegate keys: one Privy wallet per trader (app {})",
            p.client().app_id()
        ),
        None => println!(
            "Delegate key: local {app_key} (set PRIVY_APP_ID and PRIVY_APP_SECRET for Privy)"
        ),
    }
    let state = AppState::new(app_key, access, runtime)
        .with_fees(
            crate::rpc::SolanaRpc::from_env(),
            &std::fs::read("data/exchange/snapshot.json")?,
        )?
        .with_shared_privy(privy)
        .with_live(live.clone())
        // Sessions are signed with a key kept in the database: a restart signs nobody out.
        .with_auth(Arc::new(
            auth::Auth::mainnet().keep_in(store.dir(), store.session_key(auth::random_bytes)?)?,
        ))
        .with_prefs_dir(store.dir().to_path_buf())
        .with_store(store);
    // A sample scan takes 10-45 s on public RPC: keep the common markets scanned so their lists
    // never wait on one.
    if let Ok(metadata) = crate::account::exchange_metadata() {
        tokio::spawn(crate::account::warm_samples(
            crate::rpc::SolanaRpc::from_env(),
            metadata,
            SAMPLES_SHOWN,
        ));
    }
    let app = router(state, &config.web_dir);
    let addr = SocketAddr::new(config.bind, config.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("Ratchet, smart orders for Phoenix: http://{addr}");
    for h in &config.public_hosts {
        println!("  also answering as https://{h}");
    }
    match &live {
        Some(l) => println!(
            "LIVE MODE for {} (cap {:.2} USDC a fill, {} only, reduce-only); every other \
             trader is simulated only.",
            l.traders
                .iter()
                .map(Pubkey::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            l.max_usdc,
            crate::live::LIVE_SYMBOLS.join(", ")
        ),
        None => {
            println!("Every transaction is simulated against mainnet; nothing is sent from here.")
        }
    }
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

// No build step means no hashed file names, so a CDN must revalidate each file or it serves a mix of versions.
/// Scripts, styles, fonts and requests from this origin only; images also from `data:` (wallet
/// icons); never framed.
pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
     img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; \
     base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

async fn revalidate(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

async fn no_ui() -> Html<&'static str> {
    Html(
        "<!doctype html><title>Ratchet</title><p>Ratchet, smart orders for Phoenix. Shadow \
         mode: every transaction is simulated against mainnet; nothing is sent. The UI isn't built \
         yet (crates/pao/web/index.html). The API is at <a href=/api/health>/api/health</a>.",
    )
}

async fn health(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        ok: true,
        mode: if state.live.is_some() {
            "live"
        } else {
            "shadow"
        },
        app_key: state.app_key.clone(),
        builder: crate::executor::our_builder().to_string(),
        builder_onboarded: state.builder.get().await.is_some_and(|s| s.onboarded),
        stubs: Vec::new(),
        delegate_signer: if state.privy.is_some() {
            "privy"
        } else {
            "local"
        },
        live_traders: state
            .live
            .iter()
            .flat_map(|l| l.traders.iter().map(Pubkey::to_string))
            .collect(),
        live_all: state.live.as_ref().is_some_and(|l| l.all),
        persist_problems: state
            .store
            .as_ref()
            .map(|s| s.problems())
            .unwrap_or_default(),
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
    let local = state
        .privy
        .is_none()
        .then(|| state.app_key.parse().ok())
        .flatten();
    let mut views = crate::account::read_wallet(&rpc, metadata, owner, local)
        .await
        .map_err(upstream)?;
    if state.privy.is_some() {
        for v in &mut views {
            v.delegated_to_app = state.app_key_for(v.trader).await == Some(v.position_authority);
        }
    }
    Ok(Json(
        views
            .into_iter()
            .map(|v| {
                let mut v: TraderView = v.into();
                v.live = state.is_live(&v.trader);
                v
            })
            .collect(),
    ))
}

async fn trader(
    State(state): State<AppState>,
    Path(trader): Path<String>,
) -> Result<Json<TraderView>, ApiError> {
    let trader = pubkey(&trader, "trader")?;
    let metadata = crate::account::exchange_metadata().map_err(upstream)?;
    let rpc = crate::rpc::SolanaRpc::from_env();
    let mut v: TraderView =
        crate::account::read_trader(&rpc, metadata, trader, state.app_key_for(trader).await)
            .await
            .map_err(upstream)?
            .ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    format!("no Phoenix trader account at {trader}"),
                )
            })?
            .into();
    v.live = state.is_live(&v.trader);
    // A live trader's sends are paid from its trading wallet: say how much it holds.
    if v.live {
        match (state.fee_wallet)(trader).await {
            Ok((wallet, lamports)) => v.fee_wallet = Some(fee_wallet_view(wallet, lamports)),
            Err(e) => eprintln!("reading {trader}'s trading wallet: {e:#}"),
        }
    }
    Ok(Json(v))
}

/// The trader owner's page settings; only the owner reads them.
async fn get_prefs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(trader): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.auth.require_cached(&headers, &trader).await?;
    Ok(Json(state.prefs.get(&pubkey(&trader, "trader")?)))
}

/// Replaces the trader owner's page settings; only the owner writes them.
async fn put_prefs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(trader): Path<String>,
    Json(v): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.auth.require(&headers, &trader).await?;
    if !v.is_object() {
        return Err(bad("settings must be a JSON object"));
    }
    if v.to_string().len() > MAX_PREFS_BYTES {
        return Err(bad(format!(
            "settings take at most {MAX_PREFS_BYTES} bytes"
        )));
    }
    let trader = pubkey(&trader, "trader")?;
    state.prefs.put(&trader, v.clone()).map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("couldn't keep the settings: {e}"),
        )
    })?;
    Ok(Json(v))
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
    let samples = crate::account::sample_traders(&rpc, metadata, symbol, SAMPLES_SHOWN)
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
    let local = pubkey(&state.app_key, "app key")?;
    let rpc = crate::rpc::SolanaRpc::from_env();
    let wallet =
        match &state.privy {
            // A Privy wallet only for a Phoenix trader `owner` owns; otherwise the review's own
            // checks refuse it.
            Some(p)
                if crate::delegation::owner_of(&rpc, trader)
                    .await
                    .map_err(rpc_failed)?
                    == Some(owner) =>
            {
                Some(p.wallet_for(trader).await.map_err(|e| {
                    ApiError(StatusCode::BAD_GATEWAY, format!("Privy failed: {e:#}"))
                })?)
            }
            _ => None,
        };
    let app_key = match &wallet {
        Some(w) => pubkey(&w.address, "Privy wallet")?,
        None => local,
    };
    let mut review = crate::delegation::prepare_delegate(&rpc, owner, trader, app_key)
        .await
        .map_err(rpc_failed)?;
    review.privy = wallet;
    Ok(Json(review))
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
            app_key: state
                .app_key_for(trader)
                .await
                .ok_or_else(|| bad(format!("no delegate key for {trader}")))?,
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
    headers: HeaderMap,
    Json(mut req): Json<NewOrder>,
) -> Result<Json<serde_json::Value>, ApiError> {
    req.trader = pubkey(&req.trader, "trader")?.to_string();
    // Every trader, live or simulated: nobody arms on an account they can't sign for.
    state.auth.require(&headers, &req.trader).await?;
    // Until a trader is live (RATCHET_LIVE_TRADERS, or RATCHET_LIVE_ALL), its orders are
    // simulated whatever the request says.
    if !state.is_live(&req.trader) {
        req.simulate = true;
    }
    let sends = !req.simulate;
    validate(&req.spec).map_err(bad)?;
    if sends {
        let trader = pubkey(&req.trader, "trader")?;
        let (wallet, lamports) = (state.fee_wallet)(trader).await.map_err(|e| {
            ApiError(
                StatusCode::BAD_GATEWAY,
                format!("couldn't read the trading wallet's SOL balance: {e:#}"),
            )
        })?;
        if lamports < ONE_SEND_LAMPORTS {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "the trading wallet {wallet} holds {:.6} SOL, too little to pay for one more send: send SOL to {wallet}, then arm again",
                    lamports as f64 / 1e9
                ),
            ));
        }
    }
    req.symbol = req.symbol.trim().to_ascii_uppercase();
    if req.symbol.is_empty() {
        return Err(bad("symbol is empty"));
    }
    let live = |o: &OrderView| {
        matches!(
            o.state,
            OrderState::Placing | OrderState::Armed | OrderState::Fired
        )
    };
    // Checked and reserved under one lock, so arms in flight can't all pass the cap.
    let arming = {
        let mut inner = state.inner.lock().expect("unpoisoned");
        let mine = state
            .runtime
            .list_orders(None)
            .iter()
            .filter(|o| live(o) && inner.placed_by.get(&o.order_id) == Some(&client.0))
            .count()
            + inner.arming.get(&client.0).copied().unwrap_or(0);
        if mine >= MAX_LIVE_ORDERS_PER_CLIENT {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "you have {MAX_LIVE_ORDERS_PER_CLIENT} live orders: cancel one to arm another"
                ),
            ));
        }
        *inner.arming.entry(client.0.clone()).or_default() += 1;
        Arming {
            inner: state.inner.clone(),
            client: client.0.clone(),
        }
    };
    // Subscribed before arming, so the first placement's result can't slip past.
    let mut events = state
        .runtime
        .subscribe(crate::runtime::Filter::Trader(req.trader.clone()));
    // The runtime reads the trader account: a refusal (no such account, no position on the
    // symbol, a kind it doesn't run yet) is about this order, not the request's shape.
    let id = state
        .runtime
        .add_order(req)
        .await
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    {
        // Read under the lock, so a stale list can't prune another arm's order.
        let mut inner = state.inner.lock().expect("unpoisoned");
        let known: std::collections::BTreeSet<String> = state
            .runtime
            .list_orders(None)
            .into_iter()
            .map(|o| o.order_id)
            .collect();
        inner.placed_by.retain(|id, _| known.contains(id));
        inner.placed_by.insert(id.clone(), client.0.clone());
        if let Some(store) = &state.store {
            store.save_order_clients(&inner.placed_by);
        }
    }
    drop(arming);
    // A live order opens only once its first send lands: wait for that, up to PLACE_WAIT.
    let first = tokio::time::timeout(PLACE_WAIT, async {
        while let Some(e) = events.recv().await {
            if let Event::Order { order } = e
                && order.order_id == id
                && order.state != OrderState::Placing
            {
                return Some(order);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    if let Some(o) = &first
        && o.state == OrderState::NotPlaced
    {
        let why = o.detail.strip_prefix("not placed: ").unwrap_or(&o.detail);
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("couldn't place it: {why}"),
        ));
    }
    Ok(Json(json!({
        "order_id": id,
        "live": sends,
        "simulate": !sends,
        // Still placing after PLACE_WAIT: it opens when the send lands, or never.
        "placing": first.is_none(),
    })))
}

/// How long arming waits for a live order's first send to land or be refused.
const PLACE_WAIT: std::time::Duration = std::time::Duration::from_secs(45);

#[derive(Deserialize)]
struct TraderQuery {
    trader: Option<String>,
}

/// A trader's orders, for its owner; nobody else sees them.
async fn list_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TraderQuery>,
) -> Result<Json<Vec<OrderView>>, ApiError> {
    let t = pubkey(
        q.trader.as_deref().ok_or_else(|| bad("give trader="))?,
        "trader",
    )?
    .to_string();
    // Anyone else sees no orders. The owner's own sign-in that fails the check (owner changed,
    // chain unreadable) gets the reason, not an empty list that looks like no orders.
    match state.auth.require_cached(&headers, &t).await {
        Ok(_) => Ok(Json(state.runtime.list_orders(Some(&t)))),
        Err(e) if state.auth.claims(&headers, &t) => Err(e),
        Err(_) => Ok(Json(vec![])),
    }
}

/// What someone who isn't the trader's owner sees of one of its events: marks only. Orders,
/// their steps and transaction outcomes are the owner's.
fn public_view(e: serde_json::Value) -> Option<serde_json::Value> {
    (e.get("type").and_then(|t| t.as_str()) == Some("mark")).then_some(e)
}

async fn cancel_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<OrderView>, ApiError> {
    // The trader's owner may cancel, from any device; nobody else.
    let order = state
        .runtime
        .list_orders(None)
        .into_iter()
        .find(|o| o.order_id == id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no order {id}")))?;
    state.auth.require(&headers, &order.trader).await?;
    state
        .runtime
        .cancel_order(&id)
        .await
        .map_err(|e| ApiError(StatusCode::NOT_FOUND, e))?;
    state
        .runtime
        .list_orders(None)
        .into_iter()
        .find(|o| o.order_id == id)
        .map(Json)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no order {id}")))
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
    let started = state
        .runtime
        .start_demo(req.trader, speed)
        .await
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    let ended = started.ended;
    tokio::spawn(async move {
        let _ = ended.await;
        drop(slot);
    });
    Ok(Json(json!({ "session_id": started.session_id })))
}

#[derive(Deserialize)]
struct DemoOrder {
    symbol: String,
    #[serde(flatten)]
    spec: OrderSpec,
}

/// Arms a visitor's own order in their running demo: simulated against the replay, on the
/// demo's trader, seen only on that session's stream.
async fn demo_order(
    State(state): State<AppState>,
    Path(session): Path<String>,
    Json(req): Json<DemoOrder>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate(&req.spec).map_err(bad)?;
    let symbol = req.symbol.trim().to_ascii_uppercase();
    if symbol.is_empty() {
        return Err(bad("symbol is empty"));
    }
    let id = state
        .runtime
        .add_demo_order(
            &session,
            NewOrder {
                trader: String::new(),
                symbol,
                spec: req.spec,
                simulate: true,
            },
        )
        .await
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    Ok(Json(
        json!({ "order_id": id, "live": false, "simulate": true }),
    ))
}

/// A trader's last [`events::KEPT`] events, oldest first, as the stream sent them, each with
/// `at_ms`.
async fn trader_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TraderQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let t = pubkey(
        q.trader.as_deref().ok_or_else(|| bad("give trader="))?,
        "trader",
    )?
    .to_string();
    let owner = state.auth.is_owner(&headers, &t).await;
    let all = state.history.lock().expect("lock").of(&t);
    Ok(Json(if owner {
        all
    } else {
        all.into_iter().filter_map(public_view).collect()
    }))
}

#[derive(Deserialize)]
struct StreamQuery {
    trader: Option<String>,
    session: Option<String>,
}

async fn stream(
    State(state): State<AppState>,
    Extension(client): Extension<limit::Client>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let filter = match (q.trader, q.session) {
        (Some(t), None) => crate::runtime::Filter::Trader(pubkey(&t, "trader")?.to_string()),
        (None, Some(s)) => crate::runtime::Filter::Session(s),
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
    // A demo session's events are its visitor's (its id is theirs alone); a trader's orders are
    // its owner's, checked again at each event that isn't a mark (the owner read is cached), so
    // signing out or an owner change takes effect on an open stream too. Everyone else sees
    // marks and bare transactions.
    let trader = match &filter {
        crate::runtime::Filter::Trader(t) => {
            state
                .runtime
                .watch_trader(t.parse().expect("checked above"));
            Some(t.clone())
        }
        crate::runtime::Filter::Session(_) => None,
    };
    let sub = state.runtime.subscribe(filter);
    let watcher = (state.auth.clone(), headers, trader);
    let s = futures::stream::unfold(
        (sub, slot, watcher),
        |(mut sub, slot, watcher)| async move {
            loop {
                let e = serde_json::to_value(sub.recv().await?).expect("json");
                let (auth, headers, trader) = &watcher;
                let e = match trader {
                    Some(t)
                        if e.get("type").and_then(|t| t.as_str()) != Some("mark")
                            && !auth.is_owner(headers, t).await =>
                    {
                        public_view(e)
                    }
                    _ => Some(e),
                };
                let Some(e) = e else { continue };
                let sse = SseEvent::default().data(e.to_string());
                return Some((Ok(sse), (sub, slot, watcher)));
            }
        },
    );
    Ok(Sse::new(s).keep_alive(KeepAlive::default()))
}

/// Records every simulated fill the runtime publishes, live and demo, into `ledger`.
async fn record_fills(
    mut published: tokio::sync::broadcast::Receiver<crate::runtime::Published>,
    ledger: Arc<Mutex<crate::fees::Ledger>>,
    store: Arc<std::sync::OnceLock<Arc<crate::persist::Store>>>,
) {
    use tokio::sync::broadcast::error::RecvError;
    let mut symbols = BTreeMap::new();
    loop {
        match published.recv().await {
            Ok(p) => {
                let entry = record_fill(&mut ledger.lock().expect("lock"), &mut symbols, p);
                if let (Some(e), Some(store)) = (entry, store.get()) {
                    store.add_fill(&e);
                }
            }
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

/// One published event: an order's symbol is remembered from its `order` events, and a
/// `sim` with a fill becomes a ledger entry, marked with its demo session if it has one.
fn record_fill(
    ledger: &mut crate::fees::Ledger,
    symbols: &mut BTreeMap<String, String>,
    p: crate::runtime::Published,
) -> Option<crate::fees::LedgerEntry> {
    match p.event {
        Event::Order { order } => {
            symbols.insert(order.order_id, order.symbol);
            None
        }
        Event::Sim {
            order_id,
            fill: Some(f),
            ..
        } => {
            let entry = crate::fees::LedgerEntry {
                symbol: symbols.get(&order_id).cloned().unwrap_or_default(),
                trader: p.trader.unwrap_or_default(),
                session: p.session,
                order_id,
                ts_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                fill: crate::fees::Fill {
                    lots: f.lots,
                    avg_price: f.avg_price,
                    quote_usdc: f.quote_usdc,
                    phoenix_fee_usdc: f.phoenix_fee_usdc,
                    builder_fee_usdc: f.builder_fee_usdc,
                },
            };
            ledger.record(entry.clone());
            Some(entry)
        }
        _ => None,
    }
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
    let mut view = crate::fees::FeesView::new(
        crate::executor::our_builder(),
        status,
        &state.ledger.lock().expect("lock"),
    );
    view.estimate = estimate;
    Ok(Json(view))
}

async fn templates() -> Json<Vec<crate::templates::Template>> {
    Json(crate::templates::templates())
}

#[cfg(test)]
mod tests;
