//! Live mode: the transactions shadow mode simulates, sent for real for the trader accounts
//! listed in `RATCHET_LIVE_TRADERS`, and only through [`Gate::send`].
//!
//! Every other trader stays in shadow mode. A live transaction's instructions are decoded and
//! checked, it is simulated as it will be signed, and handed to [`Gate::send`], which checks
//! the allowlist and every limit again right before `landing::land` has the trader's Privy
//! wallet (also the fee payer) sign it, sends it and confirms it. [`PrivySigner`] checks the
//! exact bytes once more before Privy signs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use phoenix_rise::ix::types::Side;
use solana_instruction::Instruction;
use solana_message::{Hash, Message};
use solana_pubkey::Pubkey;

use solana_transaction::Signature;
use solana_transaction::VersionedMessage;
use solana_transaction::versioned::VersionedTransaction;

use crate::landing::{LandError, Landed, LiveSigner};
use crate::privy::{Privy, Signed};
use crate::runtime::Tx;
use crate::trailing::PositionSide;

/// The markets live mode may trade.
pub const LIVE_SYMBOLS: [&str; 2] = ["SOL", "BTC"];
/// Default for `RATCHET_LIVE_MAX_USDC`: the most a live fill may be worth.
pub const DEFAULT_MAX_USDC: f64 = 15.0;
/// Sends per trader in any rolling hour.
pub const MAX_SENDS_PER_HOUR: usize = 30;
const HOUR_MS: u64 = 3_600_000;

/// Who is live, and the notional cap.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveConfig {
    pub traders: BTreeSet<Pubkey>,
    pub max_usdc: f64,
    /// `RATCHET_LIVE_ALL=1`: every trader is live (its owner can still simulate an order),
    /// not only `traders`.
    pub all: bool,
}

impl LiveConfig {
    /// `None` (shadow everywhere) when `RATCHET_LIVE` is `0`, `false` or `off`, or
    /// `RATCHET_LIVE_TRADERS` is unset or empty. A trader that isn't an address, or a cap that
    /// isn't a positive number, is an error: the server refuses to start rather than guess.
    pub fn from_vars(
        kill: Option<&str>,
        traders: Option<&str>,
        max_usdc: Option<&str>,
    ) -> anyhow::Result<Option<Self>> {
        Self::from_vars_all(kill, traders, max_usdc, None)
    }

    /// [`Self::from_vars`] with `RATCHET_LIVE_ALL`: `1`, `true` or `on` makes every trader
    /// live. The kill switch still wins.
    pub fn from_vars_all(
        kill: Option<&str>,
        traders: Option<&str>,
        max_usdc: Option<&str>,
        all: Option<&str>,
    ) -> anyhow::Result<Option<Self>> {
        let all = match all.map(str::trim).unwrap_or_default() {
            "" | "0" | "false" | "off" => false,
            "1" | "true" | "on" => true,
            a => anyhow::bail!("RATCHET_LIVE_ALL: {a} is not 1 or 0"),
        };
        if kill.is_some_and(|k| matches!(k.trim(), "0" | "false" | "off")) {
            return Ok(None);
        }
        let traders = traders
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| {
                t.parse::<Pubkey>()
                    .map_err(|_| anyhow::anyhow!("RATCHET_LIVE_TRADERS: {t} is not an address"))
            })
            .collect::<anyhow::Result<BTreeSet<_>>>()?;
        if traders.is_empty() && !all {
            return Ok(None);
        }
        let max_usdc = match max_usdc.map(str::trim).filter(|m| !m.is_empty()) {
            None => DEFAULT_MAX_USDC,
            Some(m) => m
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or_else(|| {
                    anyhow::anyhow!("RATCHET_LIVE_MAX_USDC: {m} is not a positive number")
                })?,
        };
        Ok(Some(Self {
            traders,
            max_usdc,
            all,
        }))
    }

    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let get = |k| std::env::var(k).ok();
        Self::from_vars_all(
            get("RATCHET_LIVE").as_deref(),
            get("RATCHET_LIVE_TRADERS").as_deref(),
            get("RATCHET_LIVE_MAX_USDC").as_deref(),
            get("RATCHET_LIVE_ALL").as_deref(),
        )
    }

    pub fn is_live(&self, trader: &Pubkey) -> bool {
        self.all || self.traders.contains(trader)
    }

    /// The live traders, shortened (`27M9…BpUh`).
    pub fn short_traders(&self) -> Vec<String> {
        self.traders.iter().map(|t| short(&t.to_string())).collect()
    }
}

/// `abcd…wxyz`: the first and last four characters.
pub fn short(s: &str) -> String {
    if s.len() <= 8 {
        return s.to_string();
    }
    format!("{}…{}", &s[..4], &s[s.len() - 4..])
}

/// A Phoenix market order as decoded from a transaction's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketOrder {
    pub side: Side,
    pub base_lots: u64,
    pub immediate_or_cancel: bool,
    pub reduce_only: bool,
}

/// Everything the limits look at for one transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub trader: Pubkey,
    pub symbol: String,
    /// The side of the position the transaction acts on, as the runtime sees it.
    pub side: PositionSide,
    /// Base lots on chain before (signed), read right before building.
    pub before: i64,
    /// Base lots after, from simulating the exact transaction; `None`: not read.
    pub after: Option<i64>,
    /// For a close: the lots it may fill.
    pub close_lots: Option<u64>,
    /// Every market order in the transaction, decoded from its bytes.
    pub market_orders: Vec<MarketOrder>,
    /// The most the transaction's fills could be worth, in USDC.
    pub notional_bound_usdc: f64,
    /// What the simulation filled, in USDC.
    pub simulated_fill_usdc: f64,
}

/// The limits that don't depend on history: allowlist, market, reduce-only, notional.
pub fn check_limits(config: &LiveConfig, c: &Check) -> Result<(), String> {
    if !config.is_live(&c.trader) {
        return Err(format!("{} is not a live trader", c.trader));
    }
    if !LIVE_SYMBOLS.contains(&c.symbol.as_str()) {
        return Err(format!(
            "{} is not a live market (only {})",
            c.symbol,
            LIVE_SYMBOLS.join(" and ")
        ));
    }
    if c.before == 0 {
        return Err(format!("no {} position to reduce", c.symbol));
    }
    let held = c.before.unsigned_abs();
    let long = c.before > 0;
    if long != (c.side == PositionSide::Long) {
        return Err(format!(
            "the order is for a {:?} position but the account holds {} lots",
            c.side, c.before
        ));
    }
    if let Some(lots) = c.close_lots
        && lots > held
    {
        return Err(format!(
            "reduce-only: the close is {lots} lots, the position {held}"
        ));
    }
    let closing = if long { Side::Ask } else { Side::Bid };
    for o in &c.market_orders {
        if !o.reduce_only {
            return Err("reduce-only: a market order without the ReduceOnly flag".into());
        }
        if !o.immediate_or_cancel {
            return Err("reduce-only: a market order that isn't immediate-or-cancel".into());
        }
        if o.side != closing {
            return Err(format!(
                "reduce-only: a {:?} order would grow a {} position",
                o.side,
                if long { "long" } else { "short" }
            ));
        }
        if o.base_lots > held {
            return Err(format!(
                "reduce-only: a market order for {} lots, the position {held}",
                o.base_lots
            ));
        }
    }
    let Some(after) = c.after else {
        return Err("the simulation didn't return the position after".into());
    };
    if after != 0 && (after > 0) != long {
        return Err(format!(
            "reduce-only: the position would flip from {} to {after} lots",
            c.before
        ));
    }
    if after.unsigned_abs() > held {
        return Err(format!(
            "reduce-only: the position would grow from {} to {after} lots",
            c.before
        ));
    }
    for (what, usdc) in [
        ("could fill", c.notional_bound_usdc),
        ("filled in simulation", c.simulated_fill_usdc),
    ] {
        if !usdc.is_finite() || usdc > config.max_usdc {
            return Err(format!(
                "notional cap: {what} {usdc:.2} USDC, the cap is {:.2}",
                config.max_usdc
            ));
        }
    }
    Ok(())
}

/// What [`Wire::simulate`] reports for a live transaction.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LiveSim {
    pub error: Option<String>,
    pub units: Option<u64>,
    /// The trader's base lots in the market after.
    pub position_after: Option<i64>,
    pub fill_usdc: f64,
    /// The simulation's program logs.
    pub logs: Vec<String>,
}

/// Proof that [`Gate::reserve`] cleared a transaction for one trader. Only this module can
/// make one; landing takes it by value. It carries the check and the limits it passed, which
/// [`SimulateFirst`] applies again to the final transaction.
pub struct Ticket {
    check: Check,
    config: LiveConfig,
    store: Option<Arc<crate::persist::Store>>,
}

impl Ticket {
    pub fn trader(&self) -> Pubkey {
        self.check.trader
    }

    /// Records the signed transaction's signature before it is sent, so a restart knows it
    /// may still land. `Err`: it isn't on disk, so it must not be sent.
    pub fn record(&self, signature: &str, last_valid_block_height: u64) -> anyhow::Result<()> {
        match &self.store {
            Some(store) => store
                .put_pending(
                    &self.trader().to_string(),
                    crate::persist::PendingSend {
                        signature: signature.to_string(),
                        last_valid_block_height,
                    },
                )
                .map_err(|e| anyhow::anyhow!("couldn't record the send before sending: {e:#}")),
            None => Ok(()),
        }
    }
}

/// Simulates the exact bytes a signer is about to sign.
pub trait SimulateExact: Send + Sync {
    fn simulate_exact<'a>(
        &'a self,
        tx: &'a [u8],
        trader: Pubkey,
        symbol: &'a str,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<LiveSim>>;
}

/// The signer [`Wire::land`] gives landing. Landing adds the priority fee and then asks it to
/// sign; it simulates that exact transaction, runs every limit on the result again, and only
/// then has `signer` sign it. What is simulated is what is signed and sent.
pub struct SimulateFirst<'a, S> {
    pub ticket: &'a Ticket,
    pub sim: &'a dyn SimulateExact,
    pub signer: &'a S,
}

impl<S: LiveSigner> LiveSigner for SimulateFirst<'_, S> {
    fn sign(
        &self,
        tx: VersionedTransaction,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<VersionedTransaction>> {
        Box::pin(async move {
            let bytes = crate::landing::wire(&tx);
            let check = &self.ticket.check;
            let market_orders =
                market_orders(&bytes).map_err(|e| anyhow::anyhow!("refused to sign: {e}"))?;
            let sim = self
                .sim
                .simulate_exact(&bytes, check.trader, &check.symbol)
                .await?;
            if let Some(e) = sim.error {
                anyhow::bail!("refused to sign: the final transaction's simulation failed: {e}");
            }
            let check = Check {
                after: sim.position_after,
                market_orders,
                simulated_fill_usdc: sim.fill_usdc,
                ..check.clone()
            };
            check_limits(&self.ticket.config, &check)
                .map_err(|e| anyhow::anyhow!("refused to sign the final transaction: {e}"))?;
            self.signer.sign(tx).await
        })
    }
}

/// Builds the unsigned transaction for a blockhash.
pub type Build<'a> = &'a dyn Fn(Hash) -> VersionedTransaction;

/// The chain and the signer, as live mode uses them. `ChainWire` in the runtime is the real
/// one; tests use a fake.
#[allow(async_fn_in_trait)]
pub trait Wire {
    async fn latest_blockhash(&self) -> anyhow::Result<Hash>;
    /// Simulates `tx` as built, before landing adds the priority fee.
    async fn simulate(&self, tx: &[u8], trader: Pubkey, symbol: &str) -> anyhow::Result<LiveSim>;
    /// [`crate::landing::land`] with the trader's [`PrivySigner`] behind [`SimulateFirst`]:
    /// priority fee, simulate, sign, send, confirm. Takes a [`Ticket`], so only a send
    /// [`Gate::reserve`] cleared can land.
    async fn land(
        &self,
        ticket: Ticket,
        trader: Pubkey,
        build: Build<'_>,
    ) -> anyhow::Result<Landed>;
    /// Whether a send that may still land is settled: on chain with a final status, or never
    /// able to land (finalized height past `last_valid` and still no status). Errors are
    /// "not settled".
    async fn settled(&self, signature: &str, last_valid: u64) -> anyhow::Result<bool>;
}

/// A send landing couldn't settle.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Unresolved {
    signature: String,
    last_valid_block_height: u64,
}

/// The allowlist, the limits, the rate window and the sends in flight.
pub struct Gate {
    config: LiveConfig,
    sent: BTreeMap<Pubkey, VecDeque<u64>>,
    in_flight: BTreeSet<Pubkey>,
    /// Sends landing couldn't settle, this run's and earlier runs': they may still land, so
    /// the trader gets nothing else until the chain shows a final status.
    unresolved: BTreeMap<Pubkey, Unresolved>,
    /// Where sends that may still land are recorded across restarts.
    store: Option<Arc<crate::persist::Store>>,
    /// Nothing is sent before this time (Unix ms): the record of sends that may still land
    /// couldn't be read at startup.
    blind_until_ms: u64,
}

/// How long live mode sends nothing after starting with an unreadable record of sends that
/// may still land: longer than a blockhash stays valid (150 blocks, about a minute), so any
/// send it held has landed or expired by then.
pub const BLIND_MS: u64 = 180_000;

impl Gate {
    pub fn new(config: LiveConfig) -> Self {
        Self {
            config,
            sent: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            unresolved: BTreeMap::new(),
            store: None,
            blind_until_ms: 0,
        }
    }

    /// Records every send in `store` before it goes out, and holds each trader with a send
    /// an earlier run recorded until the chain settles it. If the record couldn't be read,
    /// sends nothing for [`BLIND_MS`] from `now_ms`.
    pub fn with_store(mut self, store: Arc<crate::persist::Store>, now_ms: u64) -> Self {
        for (trader, p) in store.pending() {
            if let Ok(trader) = trader.parse() {
                self.hold(trader, p.signature, p.last_valid_block_height);
            }
        }
        if store.pending_unreadable() {
            self.blind_until_ms = now_ms + BLIND_MS;
        }
        self.store = Some(store);
        self
    }

    pub fn config(&self) -> &LiveConfig {
        &self.config
    }

    /// The only way to get a [`Ticket`]. Checks the allowlist and every limit on `check`, the
    /// rate limit, that nothing else is in flight for the trader and that no earlier send may
    /// still land; then counts the send and holds the trader in flight until
    /// [`Gate::settle`].
    pub async fn reserve<W: Wire>(
        &mut self,
        wire: &W,
        check: &Check,
        now_ms: u64,
    ) -> Result<Ticket, String> {
        check_limits(&self.config, check)?;
        if now_ms < self.blind_until_ms {
            return Err(format!(
                "the record of live sends that may still land couldn't be read at startup; \
                 nothing is sent for {} more seconds, until any such send has expired",
                (self.blind_until_ms - now_ms).div_ceil(1_000)
            ));
        }
        let trader = check.trader;
        if self.in_flight.contains(&trader) {
            return Err("a send is already in flight for this trader".into());
        }
        if let Some(u) = self.unresolved.get(&trader).cloned()
            && !self.release(wire, trader).await
        {
            return Err(format!(
                "an earlier send {} may still land; nothing else is sent for this trader \
                 until it shows on chain or its blockhash expires",
                u.signature
            ));
        }
        let window = self.sent.entry(trader).or_default();
        while window
            .front()
            .is_some_and(|&t| now_ms.saturating_sub(t) >= HOUR_MS)
        {
            window.pop_front();
        }
        if window.len() >= MAX_SENDS_PER_HOUR {
            return Err(format!(
                "rate limit: {MAX_SENDS_PER_HOUR} sends in the last hour"
            ));
        }
        window.push_back(now_ms);
        self.in_flight.insert(trader);
        Ok(Ticket {
            check: check.clone(),
            config: self.config.clone(),
            store: self.store.clone(),
        })
    }

    /// Blocks `trader` until `signature`, a send an earlier run left without a final status,
    /// shows on chain or can no longer land.
    pub fn hold(&mut self, trader: Pubkey, signature: String, last_valid_block_height: u64) {
        self.unresolved.insert(
            trader,
            Unresolved {
                signature,
                last_valid_block_height,
            },
        );
    }

    /// Whether `trader` has no send that may still land, settling the one it has if the chain
    /// says it is settled. A send in flight counts as not settled; so do errors.
    pub async fn release<W: Wire>(&mut self, wire: &W, trader: Pubkey) -> bool {
        if self.in_flight.contains(&trader) {
            return false;
        }
        let Some(u) = self.unresolved.get(&trader) else {
            return true;
        };
        if !matches!(
            wire.settled(&u.signature, u.last_valid_block_height).await,
            Ok(true)
        ) {
            return false;
        }
        if let Some(u) = self.unresolved.remove(&trader)
            && let Some(store) = &self.store
        {
            store.remove_pending_if(&trader.to_string(), &u.signature);
        }
        true
    }

    /// Releases `trader` after landing; a send that may still land keeps it blocked, and its
    /// record. Any other result clears the record.
    pub fn settle(&mut self, trader: Pubkey, landed: &anyhow::Result<Landed>) {
        if !may_still_land(landed)
            && let Some(store) = &self.store
        {
            store.remove_pending(&trader.to_string());
        }
        if let Err(e) = landed
            && let Some(LandError::Unknown {
                signature,
                last_valid_block_height,
            }) = e.downcast_ref::<LandError>()
        {
            self.unresolved.insert(
                trader,
                Unresolved {
                    signature: signature.clone(),
                    last_valid_block_height: *last_valid_block_height,
                },
            );
        }
        self.in_flight.remove(&trader);
    }

    /// [`Gate::reserve`], landing and [`Gate::settle`] in one call, holding the gate.
    pub async fn send<W: Wire>(
        &mut self,
        wire: &W,
        check: &Check,
        build: Build<'_>,
        now_ms: u64,
    ) -> Result<anyhow::Result<Landed>, String> {
        let ticket = self.reserve(wire, check, now_ms).await?;
        let trader = ticket.trader();
        let landed = wire.land(ticket, trader, build).await;
        self.settle(trader, &landed);
        Ok(landed)
    }
}

fn warn(msg: &str) {
    eprintln!("live: {msg}");
}

/// A legacy transaction with `fee_payer` (the only signer) paying, a compute limit first, and
/// an empty signature slot. `landing::land` adds the priority fee.
pub fn live_transaction(
    ixs: &[Instruction],
    fee_payer: Pubkey,
    blockhash: Hash,
) -> VersionedTransaction {
    use solana_compute_budget_interface::ComputeBudgetInstruction;
    let mut all = vec![ComputeBudgetInstruction::set_compute_unit_limit(
        crate::executor::COMPUTE_UNIT_LIMIT,
    )];
    all.extend_from_slice(ixs);
    let message = Message::new_with_blockhash(&all, Some(&fee_payer), &blockhash);
    VersionedTransaction {
        signatures: vec![Signature::default(); usize::from(message.header.num_required_signatures)],
        message: VersionedMessage::Legacy(message),
    }
}

/// Every Phoenix market order in `tx`, wrapped in Flight's `proxy_instruction`, decoded.
/// Refuses anything [`crate::privy::check`] refuses, and a transaction with more than one
/// signer.
pub fn market_orders(tx: &[u8]) -> Result<Vec<MarketOrder>, String> {
    crate::privy::check(tx)?;
    let d = crate::register::decode(tx).map_err(|e| e.to_string())?;
    if tx.first() != Some(&1) {
        return Err("a live transaction has exactly one signer".into());
    }
    let mut out = Vec::new();
    for (program, data) in &d.instructions {
        if *program != crate::register::FLIGHT {
            continue;
        }
        let inner = crate::privy::proxied(data).ok_or("not a Flight proxy Ratchet sends")?;
        if inner.get(..8) == Some(&crate::privy::PLACE_MARKET_ORDER[..]) {
            out.push(decode_market_order(&inner[8..])?);
        }
    }
    Ok(out)
}

/// A borsh `OrderPacket`. Only immediate-or-cancel (variant 2) is decoded.
fn decode_market_order(packet: &[u8]) -> Result<MarketOrder, String> {
    struct R<'a>(&'a [u8]);
    impl R<'_> {
        fn take(&mut self, n: usize) -> Result<&[u8], String> {
            if self.0.len() < n {
                return Err("short order packet".into());
            }
            let (a, b) = self.0.split_at(n);
            self.0 = b;
            Ok(a)
        }
        fn u8(&mut self) -> Result<u8, String> {
            Ok(self.take(1)?[0])
        }
        fn u64(&mut self) -> Result<u64, String> {
            Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8")))
        }
        fn opt_u64(&mut self) -> Result<Option<u64>, String> {
            match self.u8()? {
                0 => Ok(None),
                1 => self.u64().map(Some),
                t => Err(format!("bad option tag {t}")),
            }
        }
    }
    let mut r = R(packet);
    if r.u8()? != 2 {
        return Ok(MarketOrder {
            side: Side::Bid,
            base_lots: u64::MAX,
            immediate_or_cancel: false,
            reduce_only: false,
        });
    }
    let side = match r.u8()? {
        0 => Side::Bid,
        1 => Side::Ask,
        s => return Err(format!("bad side {s}")),
    };
    r.opt_u64()?; // price_in_ticks
    let base_lots = r.u64()?;
    r.opt_u64()?; // num_quote_lots
    r.u64()?; // min_base_lots_to_fill
    r.u64()?; // min_quote_lots_to_fill
    r.u8()?; // self_trade_behavior
    r.opt_u64()?; // match_limit
    r.take(16)?; // client_order_id
    r.opt_u64()?; // last_valid_slot
    let flags = r.u8()?;
    r.u8()?; // cancel_existing
    if !r.0.is_empty() {
        return Err("trailing bytes in the order packet".into());
    }
    Ok(MarketOrder {
        side,
        base_lots,
        immediate_or_cancel: true,
        reduce_only: flags == 128,
    })
}

/// The trader's Privy wallet as `landing::land`'s signer. Signs only a transaction whose
/// bytes pass [`market_orders`] (Privy's policy, one signer, market orders reduce-only and
/// immediate-or-cancel), whatever was added to it after the guards ran.
pub struct PrivySigner<'a> {
    pub privy: &'a Privy,
    pub trader: Pubkey,
}

impl LiveSigner for PrivySigner<'_> {
    fn sign(
        &self,
        mut tx: VersionedTransaction,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<VersionedTransaction>> {
        Box::pin(async move {
            let unsigned = crate::landing::wire(&tx);
            let signed = self.sign_bytes(&unsigned).await?;
            // One signer: the signature, then the message, which must be unchanged.
            anyhow::ensure!(
                signed.len() == unsigned.len() && signed[65..] == unsigned[65..],
                "Privy changed the transaction"
            );
            let sig: [u8; 64] = signed[1..65].try_into().expect("64 bytes");
            tx.signatures = vec![Signature::from(sig)];
            Ok(tx)
        })
    }
}

impl PrivySigner<'_> {
    /// `tx` signed, legacy wire format in and out.
    pub async fn sign_bytes(&self, tx: &[u8]) -> anyhow::Result<Vec<u8>> {
        market_orders(tx).map_err(|e| anyhow::anyhow!("refused to sign: {e}"))?;
        match self.privy.sign(self.trader, tx).await? {
            Signed::Signed(b) => Ok(b),
            Signed::Refused { status, message } => {
                anyhow::bail!("Privy refused to sign ({status}): {message}")
            }
        }
    }
}

/// What a live attempt is about: everything but the bytes, which are built here.
pub struct Attempt<'a> {
    pub trader: Pubkey,
    /// The Privy wallet: position authority, signer and fee payer.
    pub signer: Pubkey,
    pub tx: &'a Tx,
    pub ixs: Vec<Instruction>,
    /// Base lots on chain, read right before.
    pub before: i64,
    pub notional_bound_usdc: f64,
}

/// What happened to a live attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// `None`: nothing was sent, or what was sent isn't known.
    pub signature: Option<String>,
    /// `sent` (may still land), `confirmed`, `finalized` or `failed`; `None` if nothing was
    /// sent.
    pub status: Option<String>,
    /// Why a guard refused to send.
    pub refused: Option<String>,
    /// Why landing failed after the guards passed.
    pub error: Option<String>,
}

impl Outcome {
    pub fn refused(why: String) -> Self {
        warn(&format!("not sent: {why}"));
        Self {
            signature: None,
            status: None,
            refused: Some(why),
            error: None,
        }
    }

    pub fn landed(&self) -> bool {
        matches!(self.status.as_deref(), Some("confirmed" | "finalized"))
    }
}

/// Now, in Unix milliseconds.
pub fn unix_ms() -> u64 {
    now_ms()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Builds and decodes `a`'s transaction, simulates it, checks every limit and reserves the
/// send. `Err` is the refusal: nothing was sent.
pub async fn prepare<W: Wire>(
    gate: &mut Gate,
    wire: &W,
    a: &Attempt<'_>,
) -> Result<Ticket, Outcome> {
    let (side, close_lots) = match a.tx {
        Tx::Close {
            side, base_lots, ..
        } => (*side, Some(*base_lots)),
        Tx::PlaceStop { side, .. }
        | Tx::PlaceBracket { side, .. }
        | Tx::PlaceTakeProfits { side, .. } => (*side, None),
    };
    let symbol = a.tx.symbol().to_string();
    let blockhash = wire
        .latest_blockhash()
        .await
        .map_err(|e| Outcome::refused(format!("couldn't read a blockhash: {e:#}")))?;
    let unsigned = crate::landing::wire(&live_transaction(&a.ixs, a.signer, blockhash));
    let market_orders = market_orders(&unsigned).map_err(Outcome::refused)?;
    let sim = wire
        .simulate(&unsigned, a.trader, &symbol)
        .await
        .map_err(|e| Outcome::refused(format!("couldn't simulate: {e:#}")))?;
    if let Some(e) = sim.error {
        return Err(Outcome::refused(format!("the simulation failed: {e}")));
    }
    let check = Check {
        trader: a.trader,
        symbol,
        side,
        before: a.before,
        after: sim.position_after,
        close_lots,
        market_orders,
        notional_bound_usdc: a.notional_bound_usdc,
        simulated_fill_usdc: sim.fill_usdc,
    };
    gate.reserve(wire, &check, now_ms())
        .await
        .map_err(Outcome::refused)
}

/// Lands `ixs` for a reserved send; the caller settles the gate with the result.
pub async fn land<W: Wire>(
    wire: &W,
    ticket: Ticket,
    ixs: &[Instruction],
    signer: Pubkey,
) -> anyhow::Result<Landed> {
    let trader = ticket.trader();
    let build = |hash: Hash| live_transaction(ixs, signer, hash);
    wire.land(ticket, trader, &build).await
}

/// [`prepare`], [`land`] and [`Gate::settle`] in one go.
pub async fn execute<W: Wire>(gate: &mut Gate, wire: &W, a: Attempt<'_>) -> Outcome {
    let ticket = match prepare(gate, wire, &a).await {
        Ok(t) => t,
        Err(o) => return o,
    };
    let landed = land(wire, ticket, &a.ixs, a.signer).await;
    gate.settle(a.trader, &landed);
    outcome(landed)
}

/// Whether `landed` is a send that may still land.
pub fn may_still_land(landed: &anyhow::Result<Landed>) -> bool {
    matches!(
        landed
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<LandError>()),
        Some(LandError::Unknown { .. })
    )
}

/// What a landing result means for the order.
pub fn outcome(landed: anyhow::Result<Landed>) -> Outcome {
    match landed {
        Ok(l) => {
            let status = match l.status {
                crate::landing::Status::Confirmed => "confirmed",
                crate::landing::Status::Finalized => "finalized",
                crate::landing::Status::Failed => "failed",
            };
            Outcome {
                error: (status == "failed").then(|| format!("{} landed and failed", l.signature)),
                signature: Some(l.signature),
                status: Some(status.into()),
                refused: None,
            }
        }
        Err(e) => {
            warn(&format!("landing failed: {e:#}"));
            // `Unknown`: sent, and it may still land. Anything else landed nothing.
            let (signature, status) = match e.downcast_ref::<LandError>() {
                Some(LandError::Unknown { signature, .. }) => (Some(signature.clone()), "sent"),
                _ => (None, "failed"),
            };
            Outcome {
                signature,
                status: Some(status.into()),
                refused: None,
                error: Some(format!("{e:#}")),
            }
        }
    }
}

#[cfg(test)]
mod tests;
