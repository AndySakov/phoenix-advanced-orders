//! The liquidation buffer and the funding guard in the runtime. Both act on Phoenix's own
//! margin and funding figures (Hawkeye, read through [`super::Shadow::health`] about every
//! [`HEALTH_EVERY_MS`]) rather than on marks alone.
//!
//! Shadow mode never changes the chain, so after a simulated close fills, a fresh Hawkeye read
//! still shows the margin from before it. The world then takes Phoenix's margin from a
//! simulation of the close with `view_margin` after it ([`super::Shadow::margin_after`]) and
//! keeps it for that trader. A second trim would have to be simulated on top of the first,
//! which isn't on chain, so the buffer reports it instead of simulating it.

use std::collections::BTreeMap;

use super::machine::{Ctx, Intent, Machine};
use super::{OrderState, SimResult, Tx};
use crate::mark::MarkTick;
use crate::orders::funding_guard::{self, FundingGuard};
use crate::orders::liquidation_buffer::{self, LiquidationBuffer};

/// How often the world reads margin and funding for a trader with these orders.
pub const HEALTH_EVERY_MS: u64 = 15_000;
/// Failed simulations before an order gives up.
const MAX_FAILED_SIMS: u32 = 3;

/// Phoenix's margin and funding for one trader account.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HealthRead {
    /// Bumped by the world on every new read or simulated update.
    pub seq: u64,
    pub slot: u64,
    /// When the world took the read: the arrival time (Unix ms) of the mark it was taken on.
    pub at_ms: u64,
    pub effective_collateral: i64,
    pub maintenance_margin: u64,
    /// Projected one-hour funding rate by symbol, in micro-bps.
    pub funding_micro_bps: BTreeMap<String, i64>,
    /// The margin is Phoenix's view after a simulated fill, not the chain's.
    pub after_shadow_fill: bool,
}

impl HealthRead {
    pub fn ratio_bps(&self) -> Option<i64> {
        liquidation_buffer::Read {
            slot: self.slot,
            effective_collateral: self.effective_collateral,
            maintenance_margin: self.maintenance_margin,
            base_lots: 0,
        }
        .margin_ratio_bps()
    }
}

fn ratio(bps: Option<i64>) -> String {
    bps.map_or("none (no margin used)".into(), |b| {
        format!("{:.2}×", b as f64 / 10_000.0)
    })
}

fn step(step: &'static str, detail: String) -> Intent {
    Intent::Step { step, detail }
}

pub(crate) struct BufferOrder {
    symbol: String,
    floor_bps: i64,
    machine: LiquidationBuffer,
    seen: u64,
    sized_slot: Option<u64>,
    failed: u32,
    state: OrderState,
    detail: String,
}

impl BufferOrder {
    pub fn new(
        symbol: &str,
        order_id: &str,
        min_margin_ratio: f64,
        trim_pct: f64,
    ) -> Result<Self, String> {
        let floor = (min_margin_ratio * 10_000.0).round();
        if !(floor.is_finite() && floor > 10_000.0 && floor <= 1_000_000.0) {
            return Err(
                "min_margin_ratio must be over 1.0 (Phoenix liquidates under 1.0) and at most 100"
                    .into(),
            );
        }
        let pct = trim_pct.round();
        if !(1.0..=100.0).contains(&pct) {
            return Err("trim_pct must be 1 to 100".into());
        }
        let machine = LiquidationBuffer::new(order_id, floor as u32, pct as u8)
            .map_err(|e| format!("liquidation buffer refused: {e:?}"))?;
        Ok(Self {
            symbol: symbol.to_string(),
            floor_bps: floor as i64,
            machine,
            seen: 0,
            sized_slot: None,
            failed: 0,
            state: OrderState::Armed,
            detail: format!(
                "waiting for Phoenix's margin; trims {pct}% of the {symbol} position while the margin ratio is under {min_margin_ratio}×"
            ),
        })
    }

    pub fn on_mark(&mut self, ctx: &Ctx<'_>, _tick: &MarkTick, _mark: u64) -> Vec<Intent> {
        let (Some(h), Some(&mark)) = (ctx.health, ctx.marks.get(&self.symbol)) else {
            return Vec::new();
        };
        if h.seq <= self.seen || self.state.is_terminal() || self.state == OrderState::Fired {
            return Vec::new();
        }
        self.seen = h.seq;
        let base_lots = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        let read = liquidation_buffer::Read {
            slot: h.slot,
            effective_collateral: h.effective_collateral,
            maintenance_margin: h.maintenance_margin,
            base_lots,
        };
        let floor = ratio(Some(self.floor_bps));
        let source = if h.after_shadow_fill {
            "Phoenix's margin after the simulated fill"
        } else {
            "Phoenix's margin"
        };
        match self.machine.on_read(read) {
            None => {
                if self.sized_slot.is_none() {
                    self.state = OrderState::Armed;
                    self.detail = format!(
                        "watching: {source} ratio {} (floor {floor})",
                        ratio(read.margin_ratio_bps())
                    );
                }
                Vec::new()
            }
            Some(liquidation_buffer::Step::Done { .. }) => {
                self.state = OrderState::Done;
                self.detail = format!("the {} position is flat", self.symbol);
                Vec::new()
            }
            Some(liquidation_buffer::Step::Trim {
                slot,
                margin_ratio_bps,
                side,
                base_lots,
                n,
                client_order_id,
            }) if h.after_shadow_fill => {
                self.state = OrderState::Fired;
                self.detail = format!(
                    "{source}: ratio {}, still under {floor}. Trim {n} ({base_lots} lots) is not simulated: it needs the earlier fill on chain first (shadow mode)",
                    ratio(Some(margin_ratio_bps))
                );
                let _ = (slot, side, client_order_id);
                vec![step("held", self.detail.clone())]
            }
            Some(liquidation_buffer::Step::Trim {
                slot,
                margin_ratio_bps,
                side,
                base_lots,
                n,
                client_order_id,
            }) => {
                self.sized_slot = Some(slot);
                self.state = OrderState::Fired;
                self.detail = format!(
                    "trim {n}: ratio {} under {floor}, closing {base_lots} lots reduce-only",
                    ratio(Some(margin_ratio_bps))
                );
                vec![
                    step("trim", self.detail.clone()),
                    Intent::Tx(Tx::Close {
                        symbol: self.symbol.clone(),
                        side,
                        base_lots,
                        mark,
                        client_order_id,
                    }),
                ]
            }
        }
    }

    pub fn on_sim(&mut self, _ctx: &Ctx<'_>, _tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        if let Some(slot) = self.sized_slot.take() {
            self.machine.trim_settled(slot);
        }
        let filled = sim.fill.is_some_and(|f| f.base_lots > 0);
        if filled {
            self.state = OrderState::Armed;
            self.detail = "trim simulated; waiting for Phoenix's margin after it".into();
            return Vec::new();
        }
        self.failed += 1;
        if self.failed >= MAX_FAILED_SIMS {
            self.state = OrderState::Error;
            self.detail = format!(
                "{} trims failed in simulation; last: {}",
                self.failed,
                sim.error.as_deref().unwrap_or("no fill")
            );
        } else {
            self.state = OrderState::Armed;
            self.detail = format!(
                "trim failed in simulation ({}); retrying from the next read",
                sim.error.as_deref().unwrap_or("no fill")
            );
        }
        Vec::new()
    }

    pub fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}

pub(crate) struct FundingOrder {
    symbol: String,
    max_bps: f64,
    machine: FundingGuard,
    /// When the cost went over the threshold, while the clock runs (Unix ms).
    above_since: Option<u64>,
    seen: u64,
    sized_slot: Option<u64>,
    failed: u32,
    state: OrderState,
    detail: String,
}

impl FundingOrder {
    pub fn new(
        symbol: &str,
        order_id: &str,
        max_funding_bps_per_hour: f64,
        sustain_minutes: f64,
        close_pct: f64,
    ) -> Result<Self, String> {
        let max = (max_funding_bps_per_hour * 1e6).round();
        if !(max.is_finite() && max >= 1.0) {
            return Err("max_funding_bps_per_hour must be positive".into());
        }
        if !(sustain_minutes.is_finite() && (0.0..=10_080.0).contains(&sustain_minutes)) {
            return Err("sustain_minutes must be 0 to 10080 (a week)".into());
        }
        let pct = close_pct.round();
        if !(1.0..=100.0).contains(&pct) {
            return Err("close_pct must be 1 to 100".into());
        }
        let machine = FundingGuard::new(
            order_id,
            max as u64,
            (sustain_minutes * 60_000.0) as u64,
            pct as u8,
        )
        .map_err(|e| format!("funding guard refused: {e:?}"))?;
        Ok(Self {
            symbol: symbol.to_string(),
            max_bps: max_funding_bps_per_hour,
            machine,
            above_since: None,
            seen: 0,
            sized_slot: None,
            failed: 0,
            state: OrderState::Armed,
            detail: format!(
                "waiting for Phoenix's funding rate; closes {pct}% of the {symbol} position after it pays over {max_funding_bps_per_hour} bps/h for {sustain_minutes} min"
            ),
        })
    }

    pub fn on_mark(&mut self, ctx: &Ctx<'_>, _tick: &MarkTick, _mark: u64) -> Vec<Intent> {
        let (Some(h), Some(&mark)) = (ctx.health, ctx.marks.get(&self.symbol)) else {
            return Vec::new();
        };
        let Some(&rate) = h.funding_micro_bps.get(&self.symbol) else {
            return Vec::new();
        };
        if h.seq <= self.seen || self.state.is_terminal() || self.sized_slot.is_some() {
            return Vec::new();
        }
        self.seen = h.seq;
        let read = funding_guard::Read {
            slot: h.slot,
            unix_ms: h.at_ms,
            rate_micro_bps_per_hour: rate,
            base_lots: ctx.positions.get(&self.symbol).copied().unwrap_or(0),
        };
        let pays = read.cost_micro_bps_per_hour() as f64 / 1e6;
        match self.machine.on_read(read) {
            None => {
                if self.state != OrderState::Fired {
                    self.detail = match self.above_since {
                        Some(since) => format!(
                            "paying {pays:.4} bps/h, over {} bps/h for {} s so far",
                            self.max_bps,
                            h.at_ms.saturating_sub(since) / 1000
                        ),
                        None => format!(
                            "watching: the position pays {pays:.4} bps/h (Phoenix's projected rate), threshold {} bps/h",
                            self.max_bps
                        ),
                    };
                }
                Vec::new()
            }
            Some(funding_guard::Step::Above { .. }) => {
                self.above_since = Some(h.at_ms);
                self.detail = format!(
                    "paying {pays:.4} bps/h, over {} bps/h: the clock started",
                    self.max_bps
                );
                vec![step("above", self.detail.clone())]
            }
            Some(funding_guard::Step::Below { .. }) => {
                self.above_since = None;
                self.detail = format!(
                    "back to {pays:.4} bps/h, at or under {} bps/h: the clock stopped",
                    self.max_bps
                );
                vec![step("below", self.detail.clone())]
            }
            Some(funding_guard::Step::Done { .. }) => {
                self.state = OrderState::Done;
                self.detail = format!("the {} position was reduced", self.symbol);
                Vec::new()
            }
            Some(funding_guard::Step::Close {
                slot,
                above_for_ms,
                side,
                base_lots,
                client_order_id,
                ..
            }) => {
                self.sized_slot = Some(slot);
                self.state = OrderState::Fired;
                self.detail = format!(
                    "paid {pays:.4} bps/h for {} s: closing {base_lots} lots reduce-only",
                    above_for_ms / 1000
                );
                vec![
                    step("close", self.detail.clone()),
                    Intent::Tx(Tx::Close {
                        symbol: self.symbol.clone(),
                        side,
                        base_lots,
                        mark,
                        client_order_id,
                    }),
                ]
            }
        }
    }

    pub fn on_sim(&mut self, _ctx: &Ctx<'_>, _tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        if self.sized_slot.take().is_some() {
            self.machine.close_settled(0);
        }
        if sim.fill.is_some_and(|f| f.base_lots > 0) {
            self.detail = "close simulated; confirming from the next read".into();
            return Vec::new();
        }
        self.failed += 1;
        if self.failed >= MAX_FAILED_SIMS {
            self.state = OrderState::Error;
            self.detail = format!(
                "{} closes failed in simulation; last: {}",
                self.failed,
                sim.error.as_deref().unwrap_or("no fill")
            );
        } else {
            self.detail = format!(
                "close failed in simulation ({}); retrying from the next read",
                sim.error.as_deref().unwrap_or("no fill")
            );
        }
        Vec::new()
    }

    pub fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}

/// What a liquidation buffer keeps across a restart.
#[derive(serde::Serialize, serde::Deserialize)]
struct BufferMemory {
    /// Trims made (the steps taken).
    trims: u32,
    /// Trims that failed in simulation.
    failed: u32,
}

impl Machine for BufferOrder {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent> {
        BufferOrder::on_mark(self, ctx, tick, mark)
    }
    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        BufferOrder::on_sim(self, ctx, tx, sim)
    }
    fn state(&self) -> (OrderState, String) {
        BufferOrder::state(self)
    }
    fn memory(&self) -> Option<serde_json::Value> {
        let m = BufferMemory {
            trims: self.machine.trims(),
            failed: self.failed,
        };
        (m.trims > 0 || m.failed > 0)
            .then(|| serde_json::to_value(m).ok())
            .flatten()
    }
    fn recall(&mut self, memory: &serde_json::Value) {
        if let Ok(m) = serde_json::from_value::<BufferMemory>(memory.clone()) {
            self.machine.recall(m.trims);
            self.failed = m.failed;
        }
    }
}

/// What a funding guard keeps across a restart.
#[derive(serde::Serialize, serde::Deserialize)]
struct FundingMemory {
    /// When the cost went over the threshold, while the clock runs (Unix ms).
    above_since_ms: Option<u64>,
    /// Closes sent.
    attempts: u32,
    /// Closes that failed in simulation.
    failed: u32,
}

impl Machine for FundingOrder {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent> {
        FundingOrder::on_mark(self, ctx, tick, mark)
    }
    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        FundingOrder::on_sim(self, ctx, tx, sim)
    }
    fn state(&self) -> (OrderState, String) {
        FundingOrder::state(self)
    }
    fn memory(&self) -> Option<serde_json::Value> {
        let m = FundingMemory {
            above_since_ms: self.machine.above_since_ms(),
            attempts: self.machine.attempts(),
            failed: self.failed,
        };
        (m.above_since_ms.is_some() || m.attempts > 0 || m.failed > 0)
            .then(|| serde_json::to_value(m).ok())
            .flatten()
    }
    fn recall(&mut self, memory: &serde_json::Value) {
        if let Ok(m) = serde_json::from_value::<FundingMemory>(memory.clone()) {
            self.machine.recall(m.above_since_ms, m.attempts);
            self.above_since = m.above_since_ms;
            self.failed = m.failed;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::OnceLock;

    use phoenix_rise::api::PhoenixMetadata;
    use solana_pubkey::Pubkey;
    use tokio::sync::broadcast;

    use super::super::world::{Publisher, World};
    use super::super::*;
    use crate::trailing::PositionSide;

    fn metadata() -> &'static PhoenixMetadata {
        static M: OnceLock<PhoenixMetadata> = OnceLock::new();
        M.get_or_init(|| {
            crate::executor::metadata_from_json(
                &std::fs::read(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../data/exchange/exchange.json"
                ))
                .unwrap(),
            )
            .unwrap()
        })
    }

    fn trader() -> Pubkey {
        Pubkey::new_from_array([3; 32])
    }

    /// A SOL long of 400 lots. Each health read is the next of `margins` (the last repeats);
    /// funding is `rate` micro-bps/h. `after` is Phoenix's margin after a fill.
    struct Fake {
        margins: RefCell<Vec<(i64, u64)>>,
        rate: i64,
        after: Option<(i64, u64)>,
        fills: bool,
        health: bool,
        sims: RefCell<Vec<Tx>>,
        reads: RefCell<u32>,
    }

    impl Fake {
        fn new(margins: &[(i64, u64)]) -> Self {
            Self {
                margins: RefCell::new(margins.to_vec()),
                rate: 0,
                after: None,
                fills: true,
                health: true,
                sims: RefCell::default(),
                reads: RefCell::new(0),
            }
        }
    }

    impl Shadow for Fake {
        async fn trader(&self, t: Pubkey) -> anyhow::Result<TraderInfo> {
            Ok(TraderInfo {
                trader: t,
                signer: Pubkey::new_from_array([7; 32]),
                fee_payer: Pubkey::new_from_array([8; 32]),
                subaccount_index: 0,
                positions: BTreeMap::from([("SOL".to_string(), 400)]),
                stops: BTreeMap::new(),
                take_profits: BTreeMap::new(),
                resting: BTreeMap::new(),
                entries: BTreeMap::new(),
                sequences: BTreeMap::new(),
                conditional_orders: true,
            })
        }

        async fn simulate(&self, _: &TraderInfo, tx: &Tx) -> SimResult {
            self.sims.borrow_mut().push(tx.clone());
            match tx {
                Tx::Close { base_lots, .. } if self.fills => SimResult {
                    ok: true,
                    fill: Some(FillLots {
                        base_lots: *base_lots,
                        ..FillLots::default()
                    }),
                    ..SimResult::default()
                },
                _ => SimResult {
                    ok: false,
                    error: Some("FAILED TraderCapabilityDenied".into()),
                    ..SimResult::default()
                },
            }
        }

        async fn health(&self, _: Pubkey, symbols: &[String]) -> anyhow::Result<HealthRead> {
            anyhow::ensure!(self.health, "no health here");
            let mut n = self.reads.borrow_mut();
            *n += 1;
            let mut margins = self.margins.borrow_mut();
            let (effective_collateral, maintenance_margin) = if margins.len() > 1 {
                margins.remove(0)
            } else {
                margins[0]
            };
            Ok(HealthRead {
                slot: 1_000 + u64::from(*n) * 10,
                effective_collateral,
                maintenance_margin,
                funding_micro_bps: symbols.iter().map(|s| (s.clone(), self.rate)).collect(),
                ..HealthRead::default()
            })
        }

        async fn margin_after(&self, _: &TraderInfo, _: &Tx) -> Option<(i64, u64)> {
            self.after
        }
    }

    /// Runs `spec` on SOL over marks at 60.00, one every `every_ms` for `n` marks.
    async fn run(fake: Fake, spec: OrderSpec, n: u64, every_ms: u64) -> (Vec<String>, Vec<Tx>) {
        let (tx, mut rx) = broadcast::channel(1 << 12);
        let shadow = Rc::new(fake);
        let mut world = World::new(
            shadow.clone(),
            metadata(),
            Publisher {
                tx,
                session: None,
                views: None,
                store: None,
            },
            "o",
        );
        world
            .add(
                NewOrder {
                    simulate: false,
                    trader: trader().to_string(),
                    symbol: "SOL".into(),
                    spec,
                },
                0,
            )
            .await
            .unwrap();
        for i in 0..n {
            let tick = MarkTick {
                symbol: "SOL".into(),
                slot: 2_000 + i,
                slot_index: 0,
                mark_price: 60.0,
            };
            world.on_tick(&tick, i * every_ms).await;
        }
        let mut lines = Vec::new();
        while let Ok(p) = rx.try_recv() {
            match p.event {
                Event::Step { step, detail, .. } => lines.push(format!("step {step}: {detail}")),
                Event::Sim { ok, fill, .. } => {
                    lines.push(format!("sim ok={ok} fill={:?}", fill.map(|f| f.lots)))
                }
                Event::Order { order } => {
                    lines.push(format!("order {:?}: {}", order.state, order.detail))
                }
                Event::Mark { .. } => {}
            }
        }
        let sims = shadow.sims.borrow().clone();
        (lines, sims)
    }

    fn buffer(ratio: f64, trim: f64) -> OrderSpec {
        OrderSpec::LiquidationBuffer {
            min_margin_ratio: ratio,
            trim_pct: trim,
        }
    }

    fn close(base_lots: u64) -> Tx {
        Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            base_lots,
            mark: 6000,
            client_order_id: crate::orders::liquidation_buffer::LiquidationBuffer::new(
                "o1", 15_000, 25,
            )
            .unwrap()
            .client_order_id(1),
        }
    }

    #[tokio::test]
    async fn the_buffer_trims_once_and_watches_phoenix_margin_after_the_fill() {
        let mut fake = Fake::new(&[(120, 100)]);
        fake.after = Some((170, 100));
        let (lines, sims) = run(fake, buffer(1.5, 25.0), 3, 20_000).await;
        for l in &lines {
            println!("{l}");
        }
        assert_eq!(sims, [close(100)]);
        assert_eq!(
            lines,
            [
                "order Armed: waiting for Phoenix's margin; trims 25% of the SOL position while the margin ratio is under 1.5×",
                "step trim: trim 1: ratio 1.20× under 1.50×, closing 100 lots reduce-only",
                "sim ok=true fill=Some(100)",
                "order Armed: trim simulated; waiting for Phoenix's margin after it",
                "order Armed: watching: Phoenix's margin after the simulated fill ratio 1.70× (floor 1.50×)",
            ]
        );
    }

    #[tokio::test]
    async fn a_second_trim_is_reported_not_simulated_in_shadow_mode() {
        let mut fake = Fake::new(&[(120, 100)]);
        fake.after = Some((130, 100));
        let (lines, sims) = run(fake, buffer(1.5, 25.0), 4, 20_000).await;
        assert_eq!(sims, [close(100)]);
        assert_eq!(
            lines.last().unwrap(),
            "order Fired: Phoenix's margin after the simulated fill: ratio 1.30×, still under 1.50×. Trim 2 (75 lots) is not simulated: it needs the earlier fill on chain first (shadow mode)"
        );
    }

    #[tokio::test]
    async fn the_buffer_watches_while_the_ratio_is_over_the_floor() {
        let (lines, sims) = run(Fake::new(&[(2_569, 100)]), buffer(1.5, 25.0), 3, 20_000).await;
        assert!(sims.is_empty());
        assert_eq!(
            lines.last().unwrap(),
            "order Armed: watching: Phoenix's margin ratio 25.69× (floor 1.50×)"
        );
    }

    #[tokio::test]
    async fn failed_trims_retry_from_fresh_reads_then_give_up() {
        let mut fake = Fake::new(&[(120, 100)]);
        fake.fills = false;
        let (lines, sims) = run(fake, buffer(1.5, 25.0), 6, 20_000).await;
        assert_eq!(sims.len(), 3);
        assert_eq!(
            lines.last().unwrap(),
            "order Error: 3 trims failed in simulation; last: FAILED TraderCapabilityDenied"
        );
    }

    #[tokio::test]
    async fn health_is_read_at_most_every_fifteen_seconds() {
        let fake = Fake::new(&[(2_569, 100)]);
        let (tx, _rx) = broadcast::channel(1 << 12);
        let shadow = Rc::new(fake);
        let mut world = World::new(
            shadow.clone(),
            metadata(),
            Publisher {
                tx,
                session: None,
                views: None,
                store: None,
            },
            "o",
        );
        world
            .add(
                NewOrder {
                    simulate: false,
                    trader: trader().to_string(),
                    symbol: "SOL".into(),
                    spec: buffer(1.5, 25.0),
                },
                0,
            )
            .await
            .unwrap();
        for (i, ts) in [0u64, 5_000, 14_999, 15_000, 29_000, 30_000]
            .into_iter()
            .enumerate()
        {
            let tick = MarkTick {
                symbol: "SOL".into(),
                slot: 2_000 + i as u64,
                slot_index: 0,
                mark_price: 60.0,
            };
            world.on_tick(&tick, ts).await;
        }
        assert_eq!(*shadow.reads.borrow(), 3);
    }

    #[tokio::test]
    async fn without_health_reads_the_buffer_waits_and_sends_nothing() {
        let mut fake = Fake::new(&[(120, 100)]);
        fake.health = false;
        let (lines, sims) = run(fake, buffer(1.5, 25.0), 3, 20_000).await;
        assert!(sims.is_empty());
        assert_eq!(lines.len(), 1);
    }

    fn funding(max_bps: f64, sustain_minutes: f64, close_pct: f64) -> OrderSpec {
        OrderSpec::FundingGuard {
            max_funding_bps_per_hour: max_bps,
            sustain_minutes,
            close_pct,
        }
    }

    #[tokio::test]
    async fn the_funding_guard_closes_after_the_cost_is_sustained_then_is_done() {
        let mut fake = Fake::new(&[(2_569, 100)]);
        fake.rate = 2_000_000;
        // A mark every 20 s: reads at 0, 20, 40, 60, 80 s.
        let (lines, sims) = run(fake, funding(1.0, 1.0, 50.0), 5, 20_000).await;
        for l in &lines {
            println!("{l}");
        }
        assert_eq!(sims.len(), 1);
        assert!(matches!(
            sims[0],
            Tx::Close {
                base_lots: 200,
                side: PositionSide::Long,
                ..
            }
        ));
        assert_eq!(
            lines,
            [
                "order Armed: waiting for Phoenix's funding rate; closes 50% of the SOL position after it pays over 1 bps/h for 1 min",
                "step above: paying 2.0000 bps/h, over 1 bps/h: the clock started",
                "order Armed: paying 2.0000 bps/h, over 1 bps/h: the clock started",
                "order Armed: paying 2.0000 bps/h, over 1 bps/h for 20 s so far",
                "order Armed: paying 2.0000 bps/h, over 1 bps/h for 40 s so far",
                "step close: paid 2.0000 bps/h for 60 s: closing 200 lots reduce-only",
                "sim ok=true fill=Some(200)",
                "order Fired: close simulated; confirming from the next read",
                "order Done: the SOL position was reduced",
            ]
        );
    }

    #[tokio::test]
    async fn a_short_earning_funding_is_never_closed() {
        let mut fake = Fake::new(&[(2_569, 100)]);
        fake.rate = -2_000_000;
        let (_, sims) = run(fake, funding(1.0, 0.0, 50.0), 5, 20_000).await;
        assert!(sims.is_empty());
    }
}
