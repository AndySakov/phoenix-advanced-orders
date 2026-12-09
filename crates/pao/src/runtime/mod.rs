//! The runtime: a long-running manager that holds orders across traders, drives each order's
//! state machine from Phoenix's live mark feed (or a recording, for the demo), runs every
//! transaction an order needs through the shadow executor, and publishes what happened on a
//! broadcast channel in the app's event shapes.
//!
//! Shadow mode: every transaction is simulated against mainnet; nothing is signed or sent.
//! A simulated close moves the position the runtime tracks, so later steps see it; the chain
//! itself never changes.
//!
//! Everything that touches the executor runs on one thread of its own (a current-thread
//! tokio runtime), so the executor and RPC client needn't be `Send`. [`Runtime`] is the
//! handle: cheap to clone, `Send + Sync`, usable from any async context.

mod chain;
mod guard;
mod health;
mod machine;
mod orders;
mod protect;
mod scale_out;
mod world;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use phoenix_rise::api::PhoenixMetadata;
use serde::{Deserialize, Serialize};
use solana_pubkey::Pubkey;
use tokio::sync::{broadcast, mpsc, oneshot};

pub use chain::{ChainShadow, LiveMarks, simulate_live};
pub use health::{HEALTH_EVERY_MS, HealthRead};

use crate::mark::MarkTick;
use crate::trailing::PositionSide;

/// The recording the demo replays.
pub const DEMO_TAPE: &str = "data/marks/sol-btc-fresh-600s.det";

/// When [`DEMO_TAPE`] was recorded.
pub const DEMO_TAPE_RECORDED: &str = "2026-12-06";

/// The demo's default trader: a public SOL long with a delegated position authority and a
/// live native stop, used by the saved `pao demo` runs over the same recording.
pub const DEMO_TRADER: &str = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF";

/// Milliseconds a demo waits before its first mark, so a client that starts the demo and then
/// subscribes to its stream sees it from the start.
pub const DEMO_LEAD_MS: u64 = 1_500;

/// An order kind and its parameters, as the app posts them: `{ "kind": ..., "params": ... }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "params", rename_all = "snake_case")]
pub enum OrderSpec {
    Trailing {
        trail_bps: u32,
        #[serde(default = "default_min_step")]
        min_step_ticks: u64,
        #[serde(default = "default_min_interval")]
        min_interval_slots: u64,
        #[serde(default = "default_backstop")]
        backstop_slots: u64,
    },
    Cross {
        ref_symbol: String,
        direction: Direction,
        level: f64,
        action: CrossAction,
    },
    Bracket {
        trail_bps: u32,
        take_profit_price: f64,
    },
    TimeExit {
        at_unix_ms: i64,
        #[serde(default = "default_close_pct")]
        close_pct: f64,
    },
    DrawdownGuard {
        max_loss_usdc: f64,
    },
    ScaleOut {
        levels: Vec<ScaleLevel>,
    },
    LiquidationBuffer {
        min_margin_ratio: f64,
        trim_pct: f64,
    },
    FundingGuard {
        max_funding_bps_per_hour: f64,
        sustain_minutes: f64,
        close_pct: f64,
    },
    AutoProtect {
        trail_bps: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        symbols: Option<Vec<String>>,
    },
    Breakeven {
        trigger_profit_pct: f64,
    },
}

/// One `scale_out` level: close `pct` percent of the position (as armed) at `price`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScaleLevel {
    pub price: f64,
    pub pct: u8,
}

fn default_min_step() -> u64 {
    5
}
fn default_min_interval() -> u64 {
    25
}
fn default_backstop() -> u64 {
    crate::trailing::DEFAULT_BACKSTOP_SLOTS
}
fn default_close_pct() -> f64 {
    100.0
}

impl OrderSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            OrderSpec::Trailing { .. } => "trailing",
            OrderSpec::Cross { .. } => "cross",
            OrderSpec::Bracket { .. } => "bracket",
            OrderSpec::TimeExit { .. } => "time_exit",
            OrderSpec::DrawdownGuard { .. } => "drawdown_guard",
            OrderSpec::ScaleOut { .. } => "scale_out",
            OrderSpec::LiquidationBuffer { .. } => "liquidation_buffer",
            OrderSpec::FundingGuard { .. } => "funding_guard",
            OrderSpec::AutoProtect { .. } => "auto_protect",
            OrderSpec::Breakeven { .. } => "breakeven",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Below,
    Above,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CrossAction {
    Close { close_pct: f64 },
    Stop { stop_price: f64 },
}

/// `POST /api/orders`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewOrder {
    pub trader: String,
    pub symbol: String,
    #[serde(flatten)]
    pub spec: OrderSpec,
    /// Built and simulated exactly like a live order, and never sent, whoever the trader.
    #[serde(default)]
    pub simulate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderState {
    /// A live order whose first send hasn't come back yet: not open until it lands.
    Placing,
    Armed,
    Fired,
    Done,
    Cancelled,
    Error,
    /// Its first send was refused or failed: nothing was placed, and it never opened.
    NotPlaced,
}

impl OrderState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderState::Done | OrderState::Cancelled | OrderState::Error | OrderState::NotPlaced
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OrderView {
    pub order_id: String,
    pub trader: String,
    pub symbol: String,
    #[serde(flatten)]
    pub spec: OrderSpec,
    pub state: OrderState,
    pub detail: String,
    pub created_ms: u64,
    /// Never sent: every transaction is only simulated.
    #[serde(default)]
    pub simulate: bool,
}

/// A simulated fill, in USDC.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub lots: u64,
    pub avg_price: f64,
    pub quote_usdc: f64,
    pub phoenix_fee_usdc: f64,
    pub builder_fee_usdc: f64,
}

/// One server-sent event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Mark {
        symbol: String,
        price: f64,
        slot: u64,
        /// Unix milliseconds: when the mark arrived (live), or was recorded (replay).
        ts: u64,
    },
    Step {
        order_id: String,
        kind: String,
        step: String,
        slot: u64,
        detail: String,
    },
    Sim {
        order_id: String,
        ok: bool,
        units: Option<u64>,
        error: Option<String>,
        fill: Option<Fill>,
        /// The order's native stop as the simulation left it on chain, as a price.
        stop_after: Option<f64>,
        /// Live traders only: what was sent for real, or why nothing was.
        #[serde(flatten)]
        live: LiveView,
    },
    Order {
        order: OrderView,
    },
}

/// A transaction's live fields: all absent for a shadow trader. `live` is set for a live
/// trader's; `signature` and `status` (`sent`, `confirmed`, `finalized`, `failed`) once
/// something was sent; `refused` when a guard refused to send.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// Simulated only, not sent: a simulated order's, a trader's outside live mode, a demo's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub simulated: bool,
}

impl From<&crate::live::Outcome> for LiveView {
    fn from(o: &crate::live::Outcome) -> Self {
        Self {
            live: Some(true),
            signature: o.signature.clone(),
            status: o.status.clone(),
            refused: o.refused.clone(),
            simulated: false,
        }
    }
}

/// An event with who it is about: a live trader's, or a demo session's.
#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    pub trader: Option<String>,
    pub session: Option<String>,
    pub event: Event,
}

/// What a subscriber wants: one live trader's events (and every live mark), or one demo
/// session's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    Trader(String),
    Session(String),
}

impl Filter {
    pub fn matches(&self, p: &Published) -> bool {
        match self {
            Filter::Trader(t) => p.session.is_none() && p.trader.as_ref().is_none_or(|pt| pt == t),
            Filter::Session(s) => p.session.as_ref() == Some(s),
        }
    }
}

pub struct Subscription {
    rx: broadcast::Receiver<Published>,
    filter: Filter,
    ended: bool,
    views: Views,
    resync: std::collections::VecDeque<Event>,
}

impl Subscription {
    /// The next matching event; `None` once the runtime is gone. A trader subscriber that
    /// falls behind gets an `order` event with the current state of each of the trader's
    /// orders, then carries on; a demo session's skips what it missed.
    /// A demo session's subscription ends after its `end` step.
    pub async fn recv(&mut self) -> Option<Event> {
        if self.ended {
            return None;
        }
        loop {
            if let Some(e) = self.resync.pop_front() {
                return Some(e);
            }
            match self.rx.recv().await {
                Ok(p) if self.filter.matches(&p) => {
                    self.ended = p.session.is_some() && is_demo_end(&p.event);
                    return Some(p.event);
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Filter::Trader(t) = &self.filter {
                        let views = self.views.lock().expect("views lock");
                        let mut orders: Vec<&OrderView> =
                            views.values().filter(|o| &o.trader == t).collect();
                        orders.sort_by_key(|o| o.created_ms);
                        self.resync = orders
                            .into_iter()
                            .map(|o| Event::Order { order: o.clone() })
                            .collect();
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

fn is_demo_end(e: &Event) -> bool {
    matches!(e, Event::Step { kind, step, .. } if kind == "demo" && step == "end")
}

/// A demo that has started: subscribe to `session_id`; `ended` resolves when the replay is
/// over (its last event is a `step` of kind `demo`, step `end`).
#[derive(Debug)]
pub struct DemoStarted {
    pub session_id: String,
    pub ended: oneshot::Receiver<()>,
}

/// What the runtime needs from a trader account: who signs, who pays, positions by symbol
/// (signed base lots) and live native stops by symbol (index, trigger ticks) on the side of
/// the position.
#[derive(Clone, Debug, PartialEq)]
pub struct TraderInfo {
    pub trader: Pubkey,
    pub signer: Pubkey,
    pub fee_payer: Pubkey,
    pub subaccount_index: u8,
    pub positions: BTreeMap<String, i64>,
    pub stops: BTreeMap<String, Vec<(u8, u64)>>,
    pub take_profits: TakeProfits,
    /// Every active conditional order by symbol, read whether or not there is a position:
    /// what a [`Tx::Cancel`] checks its orders against.
    pub resting: RestingOrders,
    /// Base lots and Phoenix's `virtual_quote_lot_position` by symbol, both from the same
    /// account read: the entry cost the drawdown guard measures PnL from. `positions` moves
    /// with simulated fills; this doesn't. Empty if the source doesn't carry it.
    pub entries: BTreeMap<String, (i64, i64)>,
    /// Phoenix's position sequence number by symbol. Phoenix moves it on when a position goes
    /// through zero, so a position closed and opened again reads as another position. Empty
    /// if the source doesn't carry it.
    pub sequences: BTreeMap<String, u8>,
    /// Whether the trader's conditional-orders account exists. Without it, a stop or
    /// take-profit creates it first.
    pub conditional_orders: bool,
}

/// Live take-profit-only orders by symbol (index, trigger ticks, base lots; `None`: sized as a
/// percent) on the side of the position.
pub type TakeProfits = BTreeMap<String, Vec<(u8, u64, Option<u64>)>>;

/// An active conditional order as read from the trader's conditional-orders account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resting {
    pub index: u8,
    /// The trigger of the leg that fires on a fall, if active.
    pub less: Option<u64>,
    /// The trigger of the leg that fires on a rise, if active.
    pub greater: Option<u64>,
    /// `None`: sized as a percent of the position.
    pub lots: Option<u64>,
}

pub type RestingOrders = BTreeMap<String, Vec<Resting>>;

/// A transaction an order needs.
#[derive(Clone, Debug, PartialEq)]
pub enum Tx {
    /// Place a native stop at `trigger` ticks; with `replace`, cancel the live stop at that
    /// index in the same transaction.
    PlaceStop {
        symbol: String,
        side: PositionSide,
        trigger: u64,
        replace: Option<u8>,
    },
    /// A bracket: one native conditional order with the stop leg at `stop` and the
    /// take-profit leg at `take_profit` ticks; with `replace`, cancel the order at that index
    /// in the same transaction.
    PlaceBracket {
        symbol: String,
        side: PositionSide,
        stop: u64,
        take_profit: u64,
        replace: Option<u8>,
    },
    /// A reduce-only IOC for `base_lots`, limited 1% past `mark` ticks.
    Close {
        symbol: String,
        side: PositionSide,
        base_lots: u64,
        mark: u64,
        client_order_id: u128,
    },
    /// Native take-profit legs, one per (trigger ticks, base lots), in one transaction,
    /// after cancelling the orders at the indexes in `cancel`.
    PlaceTakeProfits {
        symbol: String,
        side: PositionSide,
        legs: Vec<(u64, u64)>,
        cancel: Vec<u8>,
    },
    /// Cancels conditional orders the order placed, each as it was read. Sent only for those
    /// still active at their index with the same legs and size, so it never takes down an
    /// order that took the index since. It can't fill, so the live gate lets it through on a
    /// flat, flipped or over-the-cap position. `side`: the position the orders were for.
    Cancel {
        symbol: String,
        side: PositionSide,
        orders: Vec<Resting>,
    },
}

impl Tx {
    pub fn symbol(&self) -> &str {
        match self {
            Tx::PlaceStop { symbol, .. }
            | Tx::PlaceBracket { symbol, .. }
            | Tx::Close { symbol, .. }
            | Tx::PlaceTakeProfits { symbol, .. }
            | Tx::Cancel { symbol, .. } => symbol,
        }
    }
}

/// A live send that finished landing, for the live world.
#[derive(Clone, Debug, PartialEq)]
pub struct Landing {
    pub trader: Pubkey,
    /// What the order sees: the shadow result with the send's outcome, failed if it didn't
    /// land.
    pub sim: SimResult,
}

/// A simulation's outcome, in lots and ticks.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SimResult {
    pub ok: bool,
    pub units: Option<u64>,
    pub error: Option<String>,
    /// Base lots, quote lots, Phoenix fee and builder fee (quote lots) filled for the trader.
    pub fill: Option<FillLots>,
    /// The stop's trigger (ticks) if the simulation left it on chain.
    pub stop_after: Option<u64>,
    /// Live traders only: the send.
    pub live: Option<crate::live::Outcome>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FillLots {
    pub base_lots: u64,
    pub quote_lots: u64,
    pub phoenix_fee: u64,
    pub builder_fee: u64,
}

/// Reads trader accounts and simulates transactions. [`ChainShadow`] does it against
/// mainnet; tests use a fake.
#[allow(async_fn_in_trait)]
pub trait Shadow {
    async fn trader(&self, trader: Pubkey) -> anyhow::Result<TraderInfo>;
    /// Simulates `tx`. Never sends.
    async fn simulate(&self, who: &TraderInfo, tx: &Tx) -> SimResult;
    /// What the live world runs: [`Shadow::simulate`], and for a live trader, the send. A send
    /// that is still landing comes back with live status `sending`; its result arrives later
    /// on [`Shadow::landings`]. Demo sessions only ever call [`Shadow::simulate`].
    async fn execute(&self, who: &TraderInfo, tx: &Tx) -> SimResult {
        self.simulate(who, tx).await
    }
    /// [`Shadow::execute`] for `order`, whose state a live send records with its signature,
    /// in one transaction, before it is sent.
    async fn execute_for(
        &self,
        who: &TraderInfo,
        tx: &Tx,
        _order: Option<crate::persist::SavedOrder>,
    ) -> SimResult {
        self.execute(who, tx).await
    }
    /// How `trader`'s send `signature`, which might still land, settled once it has:
    /// `Some(true)` landed (and didn't fail), `Some(false)` never will or failed; `None` not
    /// yet.
    async fn resolved(&self, _trader: Pubkey, _signature: &str) -> Option<bool> {
        None
    }
    /// Whether [`Shadow::execute`] sends for `trader` for real.
    fn is_live(&self, _trader: &Pubkey) -> bool {
        false
    }
    /// The finished landings of sends [`Shadow::execute`] started; `Some` once at most.
    fn landings(&self) -> Option<mpsc::UnboundedReceiver<Landing>> {
        None
    }
    /// Whether `trader` has no send that may still land, settling a held one (an earlier
    /// run's too: the live gate reads them from the store) if the chain says it has settled.
    async fn release(&self, _trader: Pubkey) -> bool {
        true
    }
    /// Phoenix's margin for `trader` and its funding rate on `symbols` (Hawkeye). The world's
    /// `seq` and `after_shadow_fill` are left for it to set.
    async fn health(&self, _trader: Pubkey, _symbols: &[String]) -> anyhow::Result<HealthRead> {
        anyhow::bail!("this shadow can't read margin or funding")
    }
    /// Phoenix's (effective collateral, maintenance margin) for `who` after `tx`, from one
    /// simulation of `tx` with a margin view after it.
    async fn margin_after(&self, _who: &TraderInfo, _tx: &Tx) -> Option<(i64, u64)> {
        None
    }
}

/// Mark subscriptions.
#[allow(async_fn_in_trait)]
pub trait MarkSource {
    /// Starts sending each mark of `symbols` to `out`.
    fn subscribe(&mut self, symbols: &[String], out: mpsc::Sender<MarkTick>) -> anyhow::Result<()>;
    /// Each of `symbols`' mark now, as far as it can tell within a few seconds (missing ones
    /// are left out).
    async fn latest(&mut self, symbols: &[String]) -> BTreeMap<String, f64>;
}

/// The demo's recording and default trader.
#[derive(Clone, Debug)]
pub struct DemoConfig {
    /// Recorded marks, each with when it arrived (Unix milliseconds).
    pub tape: Arc<Vec<(u64, MarkTick)>>,
    pub trader: Pubkey,
}

enum Cmd {
    Add(NewOrder, oneshot::Sender<Result<String, String>>),
    Cancel(String, oneshot::Sender<Result<(), String>>),
    Demo(
        Option<String>,
        f64,
        oneshot::Sender<Result<DemoStarted, String>>,
    ),
    Watch(Pubkey),
    DemoAdd(String, NewOrder, oneshot::Sender<Result<String, String>>),
}

type Views = Arc<Mutex<BTreeMap<String, OrderView>>>;

/// The runtime handle.
#[derive(Clone)]
pub struct Runtime {
    cmd: mpsc::UnboundedSender<Cmd>,
    events: broadcast::Sender<Published>,
    views: Views,
}

impl Runtime {
    /// The runtime against mainnet: exchange fixtures from `data/exchange`, the demo tape
    /// from [`DEMO_TAPE`], Phoenix's live mark feed, and `builder` as the Flight builder.
    /// Run from the repository root.
    pub fn mainnet(builder: Pubkey) -> anyhow::Result<Self> {
        Self::mainnet_live(builder, None, None)
    }

    /// [`Runtime::mainnet`], sending for real for `live`'s traders through their Privy
    /// wallets, and keeping orders and pending sends in `store` across restarts.
    pub fn mainnet_live(
        builder: Pubkey,
        live: Option<(crate::live::LiveConfig, Arc<crate::privy::Privy>)>,
        store: Option<Arc<crate::persist::Store>>,
    ) -> anyhow::Result<Self> {
        let metadata: &'static PhoenixMetadata = Box::leak(Box::new(
            crate::executor::metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?,
        ));
        let snapshot = std::fs::read("data/exchange/snapshot.json")?;
        let demo = DemoConfig {
            tape: Arc::new(recorded_marks(&std::fs::read(DEMO_TAPE)?)?),
            trader: DEMO_TRADER.parse()?,
        };
        let saved = store.clone();
        Self::spawn_stored(
            move || {
                let exchange = crate::executor::store_from_json(&snapshot)?;
                Ok((
                    ChainShadow::new(metadata, exchange, builder).with_live(live, saved),
                    LiveMarks::default(),
                ))
            },
            metadata,
            demo,
            store,
        )
    }

    /// Starts the runtime thread. `make` runs on it and builds the shadow and the mark
    /// source, which never leave it.
    pub fn spawn<S, M>(
        make: impl FnOnce() -> anyhow::Result<(S, M)> + Send + 'static,
        metadata: &'static PhoenixMetadata,
        demo: DemoConfig,
    ) -> anyhow::Result<Self>
    where
        S: Shadow + 'static,
        M: MarkSource + 'static,
    {
        Self::spawn_stored(make, metadata, demo, None)
    }

    /// [`Runtime::spawn`], resuming the orders `store` kept and keeping every change there.
    /// Before anything is sent for a trader, a send an earlier run left pending must settle.
    pub fn spawn_stored<S, M>(
        make: impl FnOnce() -> anyhow::Result<(S, M)> + Send + 'static,
        metadata: &'static PhoenixMetadata,
        demo: DemoConfig,
        store: Option<Arc<crate::persist::Store>>,
    ) -> anyhow::Result<Self>
    where
        S: Shadow + 'static,
        M: MarkSource + 'static,
    {
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(8192);
        let views: Views = Arc::default();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (tx, v) = (events.clone(), views.clone());
        std::thread::Builder::new()
            .name("pao-runtime".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(anyhow::Error::from(e)));
                        return;
                    }
                };
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    let (shadow, marks) = match make() {
                        Ok(x) => x,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    world::drive(shadow, marks, metadata, demo, cmd_rx, tx, v, store).await;
                });
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("the runtime thread stopped while starting"))??;
        Ok(Self { cmd, events, views })
    }

    /// Arms an order on a live trader. Reads the trader account first: the position decides
    /// the side, and a trailing stop replaces the live native stop if there is one.
    pub async fn add_order(&self, order: NewOrder) -> Result<String, String> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Add(order, reply))?;
        rx.await.map_err(|_| stopped())?
    }

    /// Cancels a live order. Cancelling one that is already finished changes nothing.
    pub async fn cancel_order(&self, order_id: &str) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Cancel(order_id.to_string(), reply))?;
        rx.await.map_err(|_| stopped())?
    }

    /// Live orders, oldest first; only `trader`'s if given.
    pub fn list_orders(&self, trader: Option<&str>) -> Vec<OrderView> {
        let views = self.views.lock().expect("views lock");
        let mut out: Vec<OrderView> = views
            .values()
            .filter(|v| trader.is_none_or(|t| v.trader == t))
            .cloned()
            .collect();
        out.sort_by_key(|v| (v.created_ms, v.order_id.clone()));
        out
    }

    pub fn subscribe(&self, filter: Filter) -> Subscription {
        Subscription {
            rx: self.events.subscribe(),
            filter,
            ended: false,
            views: self.views.clone(),
            resync: Default::default(),
        }
    }

    /// Every event the runtime publishes, live and demo, with who it is about. For consumers
    /// that need the trader or session, such as the fees ledger.
    pub fn published(&self) -> broadcast::Receiver<Published> {
        self.events.subscribe()
    }

    /// Streams live marks of every market `trader` has a position in, read from chain in the
    /// background (a trader stream calls this so positions show live marks before any order
    /// is armed). Errors are logged, not returned.
    pub fn watch_trader(&self, trader: Pubkey) {
        let _ = self.send(Cmd::Watch(trader));
    }

    /// Replays the demo recording against `trader` (the default demo trader if `None`) with
    /// a trailing stop and a cross-market order, `speed` times faster than recorded. Returns
    /// the session id to subscribe to; the first mark comes [`DEMO_LEAD_MS`] later.
    pub async fn start_demo(
        &self,
        trader: Option<String>,
        speed: f64,
    ) -> Result<DemoStarted, String> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Demo(trader, speed, reply))?;
        rx.await.map_err(|_| stopped())?
    }

    /// Arms `order` in the running demo `session`, on its trader and simulated: only that
    /// session's subscribers see it.
    pub async fn add_demo_order(&self, session: &str, order: NewOrder) -> Result<String, String> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::DemoAdd(session.to_string(), order, reply))?;
        rx.await.map_err(|_| stopped())?
    }

    fn send(&self, cmd: Cmd) -> Result<(), String> {
        self.cmd.send(cmd).map_err(|_| stopped())
    }
}

fn stopped() -> String {
    "the runtime has stopped".into()
}

/// Recorded marks in order, each with when it arrived (Unix milliseconds).
pub fn recorded_marks(file: &[u8]) -> anyhow::Result<Vec<(u64, MarkTick)>> {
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

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
