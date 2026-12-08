//! `pao app`: the HTTP API and static UI for the user half of PAO, in shadow mode.
//!
//! JSON over HTTP (contract in `types.rs`), server-sent events on `/api/stream`, and the UI
//! from `crates/pao/web/` at `/`. Nothing here signs or sends: delegate and revoke return an
//! unsigned transaction for the user's own wallet, after checks and a simulation.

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
use axum::{Json, Router};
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
const MAX_BODY: usize = 16 * 1024;
const TAPE: &str = "data/marks/sol-btc-fresh-600s.det";

pub struct Config {
    pub bind: std::net::IpAddr,
    pub port: u16,
    pub web_dir: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: [127, 0, 0, 1].into(),
            port: DEFAULT_PORT,
            web_dir: PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/web")),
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
    builder: Arc<crate::fees::StatusCache>,
    taker_fees: Arc<BTreeMap<String, f64>>,
}

#[derive(Default)]
struct Inner {
    orders: BTreeMap<String, OrderView>,
    next_id: u64,
    ledger: crate::fees::Ledger,
}

impl AppState {
    pub fn new(tape: Vec<(u64, MarkTick)>, app_key: Pubkey) -> Self {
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
            builder: Arc::new(crate::fees::StatusCache::new(
                None,
                crate::executor::our_builder(),
            )),
            taker_fees: Arc::default(),
        }
    }

    /// Reads our builder's state from chain through `rpc`, and estimates fees at the listed
    /// taker fees in `snapshot`.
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
            let (trader, symbol) = match (inner.orders.get(order_id), &topic) {
                (Some(o), _) => (o.trader.clone(), o.symbol.clone()),
                (None, Topic::Trader(t) | Topic::Session(t)) => (t.clone(), String::new()),
            };
            inner.ledger.record(crate::fees::LedgerEntry {
                order_id: order_id.clone(),
                trader,
                symbol,
                ts_ms: now_ms(),
                fill: fill.clone(),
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
        .layer(RequestBodyLimitLayer::new(MAX_BODY))
        .layer(cors());
    let app = if web_dir.join("index.html").is_file() {
        api.fallback_service(ServeDir::new(web_dir))
    } else {
        api.route("/", get(no_ui))
    };
    app.with_state(state)
}

fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin: &HeaderValue, _| {
            origin.to_str().is_ok_and(allowed_origin)
        }))
        .allow_methods([Method::GET, Method::POST, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE])
}

/// The gh-pages site and pages served from this machine may call the API from a browser.
pub fn allowed_origin(origin: &str) -> bool {
    origin == GH_PAGES_ORIGIN
        || ["http://127.0.0.1:", "http://localhost:"].iter().any(|p| {
            origin
                .strip_prefix(p)
                .is_some_and(|port| port.parse::<u16>().is_ok())
        })
}

const USAGE: &str = "usage: pao app [--port 8400] [--bind 127.0.0.1] [--web DIR]";

/// `pao app [--port N] [--bind ADDR] [--web DIR]`.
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
    anyhow::ensure!(args.is_empty(), "{USAGE}");
    serve(config).await
}

pub async fn serve(config: Config) -> anyhow::Result<()> {
    let tape = tape_marks(&std::fs::read(TAPE)?)?;
    let app_key = crate::delegate::delegate_pubkey(std::path::Path::new("keys"))?;
    let state = AppState::new(tape, app_key).with_fees(
        crate::rpc::SolanaRpc::from_env(),
        &std::fs::read("data/exchange/snapshot.json")?,
    )?;
    let app = router(state, &config.web_dir);
    let addr = SocketAddr::new(config.bind, config.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("PAO app (shadow mode): http://{addr}");
    println!("Every transaction is simulated against mainnet; nothing is sent from here.");
    axum::serve(listener, app).await?;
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
        "<!doctype html><title>PAO</title><p>PAO app server, shadow mode. The UI isn't built \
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

async fn wallet_traders(Path(owner): Path<String>) -> Result<Json<Vec<TraderView>>, ApiError> {
    let owner = pubkey(&owner, "owner")?;
    Ok(Json(vec![stub::trader(owner)]))
}

async fn trader(Path(trader): Path<String>) -> Result<Json<TraderView>, ApiError> {
    let trader = pubkey(&trader, "trader")?;
    let mut t = stub::trader(stub::OWNER.parse().expect("valid"));
    t.trader = trader.to_string();
    Ok(Json(t))
}

#[derive(Deserialize)]
struct SymbolQuery {
    symbol: Option<String>,
}

async fn sample_traders(Query(q): Query<SymbolQuery>) -> Json<Vec<SampleTrader>> {
    Json(stub::samples(q.symbol.as_deref().unwrap_or("SOL")))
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
    Path(id): Path<String>,
) -> Result<Json<OrderView>, ApiError> {
    let order = {
        let mut inner = state.inner.lock().expect("unpoisoned");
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
    body: Option<Json<DemoRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    if let Some(t) = &req.trader {
        pubkey(t, "trader")?;
    }
    let speed = req.speed.unwrap_or(8.0);
    if !(speed.is_finite() && (0.5..=64.0).contains(&speed)) {
        return Err(bad("speed must be 0.5..=64"));
    }
    let session_id = format!("s{}", now_ms());
    tokio::spawn(stub::replay_marks(state.clone(), session_id.clone(), speed));
    Ok(Json(json!({ "session_id": session_id })))
}

#[derive(Deserialize)]
struct StreamQuery {
    trader: Option<String>,
    session: Option<String>,
}

async fn stream(
    State(state): State<AppState>,
    Query(q): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let topic = match (q.trader, q.session) {
        (Some(t), None) => Topic::Trader(pubkey(&t, "trader")?.to_string()),
        (None, Some(s)) => Topic::Session(s),
        _ => return Err(bad("give one of trader= or session=")),
    };
    let rx = state.events.subscribe();
    let ticker = matches!(topic, Topic::Trader(_)).then(|| {
        let mut i = tokio::time::interval(Duration::from_secs(1));
        i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        i
    });
    let s = futures::stream::unfold(
        (rx, ticker, 0usize, state, topic),
        |(mut rx, mut ticker, mut n, state, topic)| async move {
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
                    return Some((Ok(sse), (rx, ticker, n, state, topic)));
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

/// The fees ledger and our builder's state, with an estimate when `volume` is given.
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
