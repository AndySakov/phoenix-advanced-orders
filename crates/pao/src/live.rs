//! Live mode: the transactions shadow mode simulates, sent for real for the trader accounts
//! listed in `RATCHET_LIVE_TRADERS`, and only through [`Gate::send`].
//!
//! Every other trader stays in shadow mode. A live transaction's instructions are decoded and
//! checked, it is simulated as it will be signed, and handed to [`Gate::send`], which checks
//! the allowlist and every limit again right before `landing::land` has the trader's Privy
//! wallet (also the fee payer) sign it, sends it and confirms it. [`PrivySigner`] checks the
//! exact bytes once more before Privy signs.

use std::collections::{BTreeMap, BTreeSet};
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

/// The markets live mode may trade: each was simulated end to end on a real position with
/// `pao live check --sim-only --symbol`. Every check below reads the market's asset id, ticks
/// and lots from Phoenix's metadata, so adding one is this list.
pub const LIVE_SYMBOLS: [&str; 4] = ["SOL", "BTC", "ETH", "SUI"];
/// Default for `RATCHET_LIVE_MAX_USDC`: the most a live fill may be worth.
pub const DEFAULT_MAX_USDC: f64 = 15.0;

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

/// A Phoenix `PlacePositionConditionalOrder` as decoded from a transaction's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConditionalOrder {
    pub asset_id: u32,
    /// The leg that fires when the price rises to its trigger.
    pub greater: Option<TriggerLeg>,
    /// The leg that fires when the price falls to its trigger.
    pub less: Option<TriggerLeg>,
    pub base_lots: Option<u64>,
    pub percent: Option<u8>,
}

/// One trigger of a [`ConditionalOrder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerLeg {
    pub greater_than: bool,
    pub side: Side,
    pub trigger: u64,
    pub execution: u64,
}

/// A leg resting in the trader's conditional-orders account on the transaction's market,
/// as the simulation leaves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestingLeg {
    pub greater_than: bool,
    pub bid: bool,
    /// `None`: sized as a percent of the position when it fires.
    pub base_lots: Option<u64>,
}

/// A market's mark as Phoenix's perp asset map holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainMark {
    pub ticks: u64,
    /// The slot Phoenix set it at.
    pub set_at: u64,
    /// The slot it was read at.
    pub read_at: u64,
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
    /// The Phoenix asset id of `symbol`.
    pub asset_id: u32,
    /// `symbol`'s mark on chain, read alongside the simulation of `after`; `None`: not read
    /// (the transaction places no trigger).
    pub mark: Option<ChainMark>,
    /// Every conditional order the transaction places, decoded from its bytes.
    pub conditional_orders: Vec<ConditionalOrder>,
    /// The index of every conditional order the transaction cancels, decoded from its bytes.
    pub cancels: Vec<u8>,
    /// The legs on `symbol` resting after the simulation; `None`: not read.
    pub resting_after: Option<Vec<RestingLeg>>,
    /// The most the transaction's fills could be worth, in USDC.
    pub notional_bound_usdc: f64,
    /// What the simulation filled, in USDC.
    pub simulated_fill_usdc: f64,
}

/// Why the checks refused a send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It breaks a limit: the same send would break it again.
    Final(String),
    /// A trigger too close to the mark on chain, or no fresh mark to hold it against. The mark
    /// moves, so the same send may pass later.
    Mark(String),
}

/// What a send the mark on chain held back says, ahead of why.
pub const MARK_HELD: &str = "held back by the mark on chain: ";

/// Whether `why`, the reason a send wasn't sent, is the mark on chain's (see
/// [`Refusal::Mark`]) rather than the network's.
pub fn held_by_mark(why: &str) -> bool {
    why.contains(MARK_HELD)
}

/// A send the mark on chain held back: a trigger too close to it, no fresh mark, or a mark
/// that couldn't be read. Kept in an error's chain, it makes the send one to try again.
#[derive(Debug)]
pub struct MarkWait(pub String);

impl std::fmt::Display for MarkWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{MARK_HELD}{}", self.0)
    }
}

impl std::error::Error for MarkWait {}

/// Whether `e` is, or was caused by, a [`MarkWait`].
pub fn waits_on_mark(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<MarkWait>())
}

/// [`check`], with either refusal in words.
pub fn check_limits(config: &LiveConfig, c: &Check) -> Result<(), String> {
    check(config, c).map_err(|r| match r {
        Refusal::Final(why) | Refusal::Mark(why) => why,
    })
}

/// The limits that don't depend on history: allowlist, market, reduce-only, notional, then
/// each trigger against the mark on chain.
pub fn check(config: &LiveConfig, c: &Check) -> Result<(), Refusal> {
    fixed_limits(config, c).map_err(Refusal::Final)?;
    let closing = if c.before > 0 { Side::Ask } else { Side::Bid };
    for o in &c.conditional_orders {
        check_against_mark(c.mark, closing, o).map_err(Refusal::Mark)?;
    }
    Ok(())
}

fn fixed_limits(config: &LiveConfig, c: &Check) -> Result<(), String> {
    if !config.is_live(&c.trader) {
        return Err(format!("{} is not a live trader", c.trader));
    }
    if !LIVE_SYMBOLS.contains(&c.symbol.as_str()) {
        return Err(format!(
            "{} is not a live market (only {})",
            c.symbol,
            LIVE_SYMBOLS.join(", ")
        ));
    }
    if c.market_orders.is_empty() && c.conditional_orders.is_empty() && c.close_lots.is_none() {
        return check_cancel_only(config, c);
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
    check_conditional_orders(c, held, closing)?;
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
    if !c.cancels.is_empty() && !c.market_orders.is_empty() && after != 0 {
        return Err(format!(
            "the close cancels the position's stop but would leave {} of {held} lots open \
             without it: its IOC fills short",
            after.unsigned_abs()
        ));
    }
    if !c.conditional_orders.is_empty() {
        check_resting(c, after, closing)?;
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

/// A transaction that places no market order and no conditional order: what the allowlist
/// leaves is Phoenix cancels, creating the conditional-orders account and the compute budget,
/// none of which can fill. So it needs no position on the order's side and no room under the
/// cap: Ratchet can cancel what it placed after the position closed, flipped or outgrew the
/// cap. The simulation must agree: the position unchanged and nothing filled.
fn check_cancel_only(config: &LiveConfig, c: &Check) -> Result<(), String> {
    let Some(after) = c.after else {
        return Err("the simulation didn't return the position after".into());
    };
    if after != c.before {
        return Err(format!(
            "a transaction that only cancels moved the position from {} to {after} lots in \
             simulation",
            c.before
        ));
    }
    if c.notional_bound_usdc != 0.0 || c.simulated_fill_usdc != 0.0 {
        return Err(format!(
            "a transaction that only cancels could fill {:.2} USDC (filled {:.2} in simulation), \
             the cap is {:.2}",
            c.notional_bound_usdc, c.simulated_fill_usdc, config.max_usdc
        ));
    }
    Ok(())
}

/// Each conditional order the transaction places: on its market, closing the position at
/// most, with its triggers the right way round, sized in lots (a percent could fill more
/// than the cap once the position grows).
fn check_conditional_orders(c: &Check, held: u64, closing: Side) -> Result<(), String> {
    for o in &c.conditional_orders {
        if o.asset_id != c.asset_id {
            return Err(format!(
                "a conditional order for asset {} in a {} transaction (asset {})",
                o.asset_id, c.symbol, c.asset_id
            ));
        }
        if o.greater.is_none() && o.less.is_none() {
            return Err("a conditional order without a trigger".into());
        }
        for (leg, greater) in [(o.greater, true), (o.less, false)] {
            let Some(leg) = leg else { continue };
            if leg.greater_than != greater {
                return Err("a conditional order's trigger direction doesn't match its leg".into());
            }
            if leg.side != closing {
                return Err(format!(
                    "reduce-only: a conditional {:?} order would grow the position",
                    leg.side
                ));
            }
            let worse = match closing {
                Side::Ask => leg.execution <= leg.trigger,
                Side::Bid => leg.execution >= leg.trigger,
            };
            if !worse {
                return Err(format!(
                    "a conditional order executes at {} for a trigger at {}: the limit is on the wrong side",
                    leg.execution, leg.trigger
                ));
            }
        }
        if let (Some(g), Some(l)) = (o.greater, o.less)
            && g.trigger <= l.trigger
        {
            return Err(format!(
                "a conditional order's rising trigger {} is not above its falling one {}",
                g.trigger, l.trigger
            ));
        }
        match (o.base_lots, o.percent) {
            (Some(lots), None) if lots > 0 && lots <= held => {}
            (Some(lots), None) => {
                return Err(format!(
                    "reduce-only: a conditional order for {lots} lots, the position {held}"
                ));
            }
            _ => {
                return Err(
                    "notional cap: a conditional order sized as a percent of the position could \
                     fill more than the cap once the position grows"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

/// How close to the mark a trigger may sit, in basis points of the mark: one closer could
/// fire on the next small move.
pub const MIN_TRIGGER_DISTANCE_BPS: u64 = 10;
/// How many slots old the mark on chain may be (about 20 seconds). Phoenix updates it every
/// few slots.
pub const MAX_MARK_AGE_SLOTS: u64 = 50;

/// Each trigger at least [`MIN_TRIGGER_DISTANCE_BPS`] from the mark on chain, on its side: a
/// long's stop below it and take-profit above, a short's the other way. One on the wrong side
/// would fire as soon as it lands; one a tick away, on the next move.
fn check_against_mark(
    mark: Option<ChainMark>,
    closing: Side,
    o: &ConditionalOrder,
) -> Result<(), String> {
    let Some(ChainMark {
        ticks: mark,
        set_at,
        read_at,
    }) = mark.filter(|m| m.ticks > 0)
    else {
        return Err("no mark price on chain to check the order's triggers against".into());
    };
    let age = read_at.saturating_sub(set_at);
    if age > MAX_MARK_AGE_SLOTS {
        return Err(format!(
            "the mark on chain is {age} slots old (at most {MAX_MARK_AGE_SLOTS}): too stale to \
             check the order's triggers against"
        ));
    }
    let (position, stop_rises) = match closing {
        Side::Ask => ("long", false),
        Side::Bid => ("short", true),
    };
    let min = (u128::from(mark) * u128::from(MIN_TRIGGER_DISTANCE_BPS)).div_ceil(10_000) as u64;
    for (leg, rises) in [(o.greater, true), (o.less, false)] {
        let Some(leg) = leg else { continue };
        let what = if rises == stop_rises {
            "stop"
        } else {
            "take-profit"
        };
        let (distance, side) = if rises {
            (i128::from(leg.trigger) - i128::from(mark), "above")
        } else {
            (i128::from(mark) - i128::from(leg.trigger), "below")
        };
        if distance < i128::from(min) {
            let off = u128::from(leg.trigger.abs_diff(mark)) * 10_000 / u128::from(mark);
            let at = match leg.trigger.cmp(&mark) {
                std::cmp::Ordering::Equal => "at the mark".to_string(),
                std::cmp::Ordering::Greater => format!("{} above", percent(off)),
                std::cmp::Ordering::Less => format!("{} below", percent(off)),
            };
            return Err(format!(
                "a {position}'s {what} must sit at least {} {side} the mark: its trigger is {} \
                 ticks, the mark {mark} ({at})",
                percent(u128::from(MIN_TRIGGER_DISTANCE_BPS)),
                leg.trigger,
            ));
        }
    }
    Ok(())
}

/// Basis points as a percent: `9` is `0.09%`.
fn percent(bps: u128) -> String {
    format!("{}.{:02}%", bps / 100, bps % 100)
}

/// The legs resting after a transaction that places conditional orders: each closes the
/// position, and those firing the same way add up to the position at most.
fn check_resting(c: &Check, after: i64, closing: Side) -> Result<(), String> {
    let Some(resting) = &c.resting_after else {
        return Err("the simulation didn't return the conditional orders after".into());
    };
    let held = after.unsigned_abs();
    for greater in [true, false] {
        let mut total = 0u64;
        for leg in resting.iter().filter(|l| l.greater_than == greater) {
            if leg.bid != (closing == Side::Bid) {
                return Err(
                    "reduce-only: a resting conditional order would grow the position".into(),
                );
            }
            total = total.saturating_add(leg.base_lots.unwrap_or(held));
        }
        if total > held {
            return Err(format!(
                "the conditional orders firing on a {} add up to {total} lots, the position {held}",
                if greater { "rise" } else { "fall" }
            ));
        }
    }
    Ok(())
}

/// What [`Wire::simulate`] reports for a live transaction.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LiveSim {
    pub error: Option<String>,
    /// `error` is the network's, not a program's: see [`Outcome::retry`].
    pub retry: bool,
    pub units: Option<u64>,
    /// The trader's base lots in the market after.
    pub position_after: Option<i64>,
    pub fill_usdc: f64,
    /// The simulation's program logs.
    pub logs: Vec<String>,
    /// The legs on the market resting after; `None`: not read.
    pub resting_after: Option<Vec<RestingLeg>>,
    /// The market's mark on chain, read alongside the simulation when the transaction places a
    /// trigger; `None`: not read.
    pub mark: Option<ChainMark>,
}

/// Proof that [`Gate::reserve`] cleared a transaction for one trader. Only this module can
/// make one; landing takes it by value. It carries the check and the limits it passed, which
/// [`SimulateFirst`] applies again to the final transaction.
pub struct Ticket {
    check: Check,
    config: LiveConfig,
    store: Option<Arc<crate::persist::Store>>,
    /// The order sending, as it is now: committed with the send's record.
    order: Option<crate::persist::SavedOrder>,
}

impl Ticket {
    pub fn trader(&self) -> Pubkey {
        self.check.trader
    }

    /// The order sending this transaction, saved with its record.
    pub fn for_order(mut self, order: Option<crate::persist::SavedOrder>) -> Self {
        self.order = order;
        self
    }

    /// Records the signed transaction's signature, with the order sending it, in one
    /// transaction before it is sent, so a restart knows it may still land. `Err`: it isn't
    /// committed, so it must not be sent.
    pub fn record(&self, signature: &str, last_valid_block_height: u64) -> anyhow::Result<()> {
        match &self.store {
            Some(store) => store
                .record_send(
                    &self.trader().to_string(),
                    &crate::persist::PendingSend {
                        signature: signature.to_string(),
                        last_valid_block_height,
                    },
                    self.order.as_ref(),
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
            let conditional_orders =
                conditional_orders(&bytes).map_err(|e| anyhow::anyhow!("refused to sign: {e}"))?;
            let cancels =
                cancelled_orders(&bytes).map_err(|e| anyhow::anyhow!("refused to sign: {e}"))?;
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
                conditional_orders,
                cancels,
                resting_after: sim.resting_after,
                simulated_fill_usdc: sim.fill_usdc,
                mark: sim.mark,
                ..check.clone()
            };
            match self::check(&self.ticket.config, &check) {
                Ok(()) => {}
                Err(Refusal::Final(e)) => {
                    anyhow::bail!("refused to sign the final transaction: {e}")
                }
                Err(Refusal::Mark(e)) => {
                    return Err(
                        MarkWait(format!("refused to sign the final transaction: {e}")).into(),
                    );
                }
            }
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
    /// How a send that may still land settled: `Some(true)` on chain with a final status,
    /// `Some(false)` never able to land (finalized height past `last_valid` and still no
    /// status), `None` not yet. Errors are "not settled".
    async fn settled(&self, signature: &str, last_valid: u64) -> anyhow::Result<Option<bool>>;
}

/// A send landing couldn't settle.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Unresolved {
    signature: String,
    last_valid_block_height: u64,
}

/// The allowlist, the limits and the sends in flight.
pub struct Gate {
    config: LiveConfig,
    in_flight: BTreeSet<Pubkey>,
    /// Sends landing couldn't settle, this run's and earlier runs': they may still land, so
    /// the trader gets nothing else until the chain shows a final status.
    unresolved: BTreeMap<Pubkey, Unresolved>,
    /// Where sends that may still land are recorded across restarts.
    store: Option<Arc<crate::persist::Store>>,
    /// Nothing is sent before this time (Unix ms): the record of sends that may still land
    /// couldn't be read at startup.
    blind_until_ms: u64,
    /// How each settled unresolved send ended (`true`: it landed), until [`Gate::resolved`]
    /// takes it.
    resolved: BTreeMap<Pubkey, (String, bool)>,
}

/// How long live mode sends nothing after starting with an unreadable record of sends that
/// may still land: longer than a blockhash stays valid (150 blocks, about a minute), so any
/// send it held has landed or expired by then.
pub const BLIND_MS: u64 = 180_000;

impl Gate {
    pub fn new(config: LiveConfig) -> Self {
        Self {
            config,
            in_flight: BTreeSet::new(),
            unresolved: BTreeMap::new(),
            store: None,
            blind_until_ms: 0,
            resolved: BTreeMap::new(),
        }
    }

    /// Records every send in `store` before it goes out, and holds each trader with a send
    /// an earlier run recorded until the chain settles it. If the record couldn't be read,
    /// sends nothing for [`BLIND_MS`] from `now_ms`.
    pub fn with_store(mut self, store: Arc<crate::persist::Store>, now_ms: u64) -> Self {
        let mut unknown = false;
        for (t, p) in store.pending() {
            match (
                t.parse(),
                p.signature.parse::<solana_transaction::Signature>(),
            ) {
                (Ok(trader), Ok(_)) => self.hold(trader, p.signature, p.last_valid_block_height),
                _ => {
                    store.note(format!(
                        "the pending send {} of {t} can't be checked on chain: nothing is sent \
                         for 3 minutes, until it has expired",
                        p.signature
                    ));
                    store.remove_pending(&t);
                    unknown = true;
                }
            }
        }
        if unknown || store.pending_unreadable() {
            self.blind_until_ms = now_ms + BLIND_MS;
        }
        self.store = Some(store);
        self
    }

    pub fn config(&self) -> &LiveConfig {
        &self.config
    }

    /// The only way to get a [`Ticket`]. Checks the allowlist and every limit on `check`, that
    /// nothing else is in flight for the trader and that no earlier send may still land; then
    /// holds the trader in flight until [`Gate::settle`].
    pub async fn reserve<W: Wire>(
        &mut self,
        wire: &W,
        check: &Check,
        now_ms: u64,
    ) -> Result<Ticket, String> {
        check_limits(&self.config, check)?;
        if now_ms < self.blind_until_ms {
            return Err(format!(
                "the record of live sends that may still land was missing or unreadable at startup; \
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
        self.in_flight.insert(trader);
        Ok(Ticket {
            check: check.clone(),
            config: self.config.clone(),
            store: self.store.clone(),
            order: None,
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
        let Ok(Some(landed)) = wire.settled(&u.signature, u.last_valid_block_height).await else {
            return false;
        };
        let signature = u.signature.clone();
        self.unresolved.remove(&trader);
        if let Some(store) = &self.store {
            store.remove_pending_if(&trader.to_string(), &signature);
        }
        self.resolved.insert(trader, (signature, landed));
        true
    }

    /// How `trader`'s send `signature`, which might still land, settled: `Some(true)` it
    /// landed, `Some(false)` it can't, `None` not settled yet (or no such send).
    pub async fn resolved<W: Wire>(
        &mut self,
        wire: &W,
        trader: Pubkey,
        signature: &str,
    ) -> Option<bool> {
        self.release(wire, trader).await;
        match self.resolved.get(&trader) {
            Some((s, landed)) if s == signature => {
                let landed = *landed;
                self.resolved.remove(&trader);
                Some(landed)
            }
            _ => None,
        }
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

/// Every `PlacePositionConditionalOrder` in `tx`, wrapped in Flight's `proxy_instruction`,
/// decoded. Refuses anything [`crate::privy::check`] refuses.
pub fn conditional_orders(tx: &[u8]) -> Result<Vec<ConditionalOrder>, String> {
    crate::privy::check(tx)?;
    let d = crate::register::decode(tx).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (program, data) in &d.instructions {
        if *program != crate::register::FLIGHT {
            continue;
        }
        let inner = crate::privy::proxied(data).ok_or("not a Flight proxy Ratchet sends")?;
        if inner.get(..8) == Some(&crate::privy::PLACE_POSITION_CONDITIONAL_ORDER[..]) {
            out.push(decode_conditional_order(&inner[8..])?);
        }
    }
    Ok(out)
}

/// The index of every Phoenix `CancelConditionalOrder` in `tx`. Refuses anything
/// [`crate::privy::check`] refuses.
pub fn cancelled_orders(tx: &[u8]) -> Result<Vec<u8>, String> {
    crate::privy::check(tx)?;
    let d = crate::register::decode(tx).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (program, data) in &d.instructions {
        if *program == crate::register::PHOENIX
            && data.get(..8) == Some(&crate::privy::CANCEL_CONDITIONAL_ORDER[..])
        {
            out.push(*data.get(8).ok_or("a cancel without its index")?);
        }
    }
    Ok(out)
}

/// A borsh `PlacePositionConditionalOrderData`.
fn decode_conditional_order(data: &[u8]) -> Result<ConditionalOrder, String> {
    let mut r = Reader(data);
    let asset_id = u32::from_le_bytes(r.take(4)?.try_into().expect("4"));
    let leg = |r: &mut Reader| -> Result<Option<TriggerLeg>, String> {
        if !r.tag()? {
            return Ok(None);
        }
        let greater_than = match r.u8()? {
            0 => true,
            1 => false,
            d => return Err(format!("bad trigger direction {d}")),
        };
        let side = match r.u8()? {
            0 => Side::Bid,
            1 => Side::Ask,
            s => return Err(format!("bad side {s}")),
        };
        if r.u8()? != 0 {
            return Err("a conditional order that isn't immediate-or-cancel".into());
        }
        Ok(Some(TriggerLeg {
            greater_than,
            side,
            trigger: r.u64()?,
            execution: r.u64()?,
        }))
    };
    let greater = leg(&mut r)?;
    let less = leg(&mut r)?;
    let base_lots = if r.tag()? { Some(r.u64()?) } else { None };
    let percent = if r.tag()? { Some(r.u8()?) } else { None };
    if !r.0.is_empty() {
        return Err("trailing bytes after a conditional order".into());
    }
    Ok(ConditionalOrder {
        asset_id,
        greater,
        less,
        base_lots,
        percent,
    })
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        if self.0.len() < n {
            return Err("short instruction data".into());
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
    fn tag(&mut self) -> Result<bool, String> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            t => Err(format!("bad option tag {t}")),
        }
    }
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
    /// The Phoenix asset id of the transaction's market.
    pub asset_id: u32,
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
    /// Nothing was sent, for a reason that may pass: the network failed (an RPC error, or a
    /// blockhash it didn't recognise), or the mark on chain held a trigger back
    /// ([`held_by_mark`]). The same send may go through later. A refusal by a program or any
    /// other limit is not one.
    pub retry: bool,
}

impl Outcome {
    /// Not sent: the network failed before the send, so trying again may work.
    pub fn unreached(why: String) -> Self {
        Self {
            retry: true,
            ..Self::refused(why)
        }
    }

    /// Not sent: the mark on chain held a trigger back ([`Refusal::Mark`]). It moves, so
    /// trying again may work.
    pub fn wait(why: String) -> Self {
        Self::unreached(format!("{MARK_HELD}{why}"))
    }

    pub fn refused(why: String) -> Self {
        warn(&format!("not sent: {why}"));
        Self {
            signature: None,
            status: None,
            refused: Some(why),
            error: None,
            retry: false,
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
        | Tx::PlaceTakeProfits { side, .. }
        | Tx::Cancel { side, .. } => (*side, None),
    };
    let symbol = a.tx.symbol().to_string();
    let blockhash = wire
        .latest_blockhash()
        .await
        .map_err(|e| Outcome::unreached(format!("couldn't read a blockhash: {e:#}")))?;
    let unsigned = crate::landing::wire(&live_transaction(&a.ixs, a.signer, blockhash));
    let market_orders = market_orders(&unsigned).map_err(Outcome::refused)?;
    let conditional_orders = conditional_orders(&unsigned).map_err(Outcome::refused)?;
    let cancels = cancelled_orders(&unsigned).map_err(Outcome::refused)?;
    let sim = wire
        .simulate(&unsigned, a.trader, &symbol)
        .await
        .map_err(|e| Outcome::unreached(format!("couldn't simulate: {e:#}")))?;
    if let Some(e) = sim.error {
        let why = format!("the simulation failed: {e}");
        return Err(if sim.retry {
            Outcome::unreached(why)
        } else {
            Outcome::refused(why)
        });
    }
    let check = Check {
        trader: a.trader,
        symbol,
        side,
        before: a.before,
        after: sim.position_after,
        close_lots,
        market_orders,
        asset_id: a.asset_id,
        mark: sim.mark,
        conditional_orders,
        cancels,
        resting_after: sim.resting_after,
        notional_bound_usdc: a.notional_bound_usdc,
        simulated_fill_usdc: sim.fill_usdc,
    };
    if let Err(Refusal::Mark(why)) = self::check(gate.config(), &check) {
        return Err(Outcome::wait(why));
    }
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
                retry: false,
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
                // Both blockhashes expired and nothing landed, or Privy couldn't be reached
                // to sign: the network's doing. Or the mark on chain held a trigger back
                // right before signing.
                retry: matches!(
                    e.downcast_ref::<LandError>(),
                    Some(LandError::Expired { .. })
                ) || crate::rpc::transient(&e)
                    || waits_on_mark(&e),
            }
        }
    }
}

#[cfg(test)]
mod tests;
