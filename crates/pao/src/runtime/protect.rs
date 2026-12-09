//! Auto-protect and breakeven in the runtime.
//!
//! Auto-protect is account level: it keeps one trailing stop (the runtime's own trailing
//! machine) on every position the runtime tracks for the trader, arming one when a position
//! appears and dropping it when the position goes flat or flips. The runtime's positions move
//! with simulated fills; it doesn't re-read the chain, so a position opened on Phoenix after
//! arming is picked up only when the trader account is read again.
//!
//! Breakeven moves the position's native stop to its entry once, through [`Tx::PlaceStop`].

use std::collections::BTreeMap;

use phoenix_rise::api::PhoenixMetadata;
use phoenix_rise::math::market_math::RoundingMode;
use phoenix_rise::math::quantities::{BaseLots, QuoteLots};

use super::machine::{Ctx, Intent, Machine};
use super::{OrderSpec, OrderState, SimResult, TraderInfo, Tx};
use crate::mark::MarkTick;
use crate::orders::auto_protect::{AutoProtect, Step as PlanStep};
use crate::orders::breakeven::{Breakeven, Step as BeStep, pct_to_bps};
use crate::trailing::PositionSide;

fn step(step: &'static str, detail: String) -> Intent {
    Intent::Step { step, detail }
}

fn tx_symbol(tx: &Tx) -> Option<&str> {
    match tx {
        Tx::PlaceStop { symbol, .. } | Tx::Close { symbol, .. } | Tx::Cancel { symbol, .. } => {
            Some(symbol)
        }
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

pub(crate) struct AutoProtectMachine {
    plan: AutoProtect,
    trailing: OrderSpec,
    trader: TraderInfo,
    order_id: String,
    children: BTreeMap<String, Box<dyn Machine>>,
    /// Trailing stops whose position closed or flipped, run until they finish: each cancels
    /// the stop it landed first.
    leaving: BTreeMap<String, Box<dyn Machine>>,
    detail: String,
    error: Option<String>,
}

pub(crate) fn build_auto_protect(
    trail_bps: u32,
    symbols: Option<Vec<String>>,
    trader: &TraderInfo,
    order_id: &str,
) -> Result<Box<dyn Machine>, String> {
    let symbols = symbols.map(|s| s.iter().map(|x| x.trim().to_ascii_uppercase()).collect());
    let plan =
        AutoProtect::new(trail_bps, symbols).map_err(|e| format!("auto-protect refused: {e}"))?;
    let open = trader.positions.values().filter(|l| **l != 0).count();
    Ok(Box::new(AutoProtectMachine {
        plan,
        trailing: OrderSpec::Trailing {
            trail_bps,
            min_step_ticks: super::default_min_step(),
            min_interval_slots: super::default_min_interval(),
            backstop_slots: super::default_backstop(),
        },
        trader: trader.clone(),
        order_id: order_id.to_string(),
        children: BTreeMap::new(),
        leaving: BTreeMap::new(),
        detail: format!(
            "{open} open position(s); arms a {}% trailing stop on each at its first mark",
            f64::from(trail_bps) / 100.0
        ),
        error: None,
    }))
}

impl AutoProtectMachine {
    fn sync(&mut self, ctx: &Ctx<'_>) -> Vec<Intent> {
        let mut out = Vec::new();
        for s in self.plan.on_positions(ctx.positions) {
            match s {
                PlanStep::Drop { symbol, side } => {
                    if let Some(child) = self.children.remove(&symbol) {
                        self.leaving.insert(symbol.clone(), child);
                    }
                    out.push(step(
                        "dropped",
                        format!("{symbol} {side:?} is flat or flipped: its trailing stop stops"),
                    ));
                }
                PlanStep::Arm { symbol, side } => {
                    let mut trader = self.trader.clone();
                    trader.positions = ctx.positions.clone();
                    let id = format!("{}-{symbol}", self.order_id);
                    match super::machine::build(
                        &self.trailing,
                        &symbol,
                        &trader,
                        ctx.metadata,
                        &id,
                        None,
                    ) {
                        Ok(m) => {
                            self.children.insert(symbol.clone(), m);
                            out.push(step(
                                "guarding",
                                format!("{symbol} {side:?}: trailing stop arms at the next {symbol} mark"),
                            ));
                        }
                        Err(e) => {
                            out.push(step("error", format!("{symbol}: {e}")));
                            self.error = Some(format!("{symbol}: {e}"));
                        }
                    }
                }
            }
        }
        out
    }

    fn refresh(&mut self) {
        if self.children.is_empty() {
            self.detail = "no open position to protect; waiting for one".into();
            return;
        }
        self.detail = self
            .children
            .iter()
            .map(|(s, m)| format!("{s}: {}", m.state().1))
            .collect::<Vec<_>>()
            .join("; ");
    }
}

impl Machine for AutoProtectMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent> {
        let mut out = self.sync(ctx);
        for child in self.leaving.values_mut().chain(self.children.values_mut()) {
            out.extend(child.on_mark(ctx, tick, mark));
        }
        self.leaving.retain(|_, m| !m.state().0.is_terminal());
        self.refresh();
        out
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        let mut out = Vec::new();
        let from = if matches!(tx, Tx::Cancel { .. }) {
            &mut self.leaving
        } else {
            &mut self.children
        };
        if let Some(child) = tx_symbol(tx).and_then(|s| from.get_mut(s)) {
            out.extend(child.on_sim(ctx, tx, sim));
        }
        out.extend(self.sync(ctx));
        self.refresh();
        out
    }

    fn state(&self) -> (OrderState, String) {
        if let Some(e) = &self.error {
            return (OrderState::Error, e.clone());
        }
        let fired = self
            .children
            .values()
            .any(|m| m.state().0 == OrderState::Fired);
        let state = if fired {
            OrderState::Fired
        } else {
            OrderState::Armed
        };
        (state, self.detail.clone())
    }

    fn on_stop_landed(&mut self, symbol: &str, stop: Option<(u8, u64)>) {
        if let Some(child) = self.children.get_mut(symbol) {
            child.on_stop_landed(symbol, stop);
        }
    }

    fn on_unsent(&mut self, tx: &Tx, why: &str) -> bool {
        let from = if matches!(tx, Tx::Cancel { .. }) {
            &mut self.leaving
        } else {
            &mut self.children
        };
        let retries = tx_symbol(tx)
            .and_then(|s| from.get_mut(s))
            .is_some_and(|child| child.on_unsent(tx, why));
        self.refresh();
        retries
    }
}

pub(crate) struct BreakevenMachine {
    symbol: String,
    side: PositionSide,
    order: Breakeven,
    live: Option<(u8, u64)>,
    state: OrderState,
    detail: String,
}

pub(crate) fn build_breakeven(
    trigger_profit_pct: f64,
    symbol: &str,
    side: PositionSide,
    trader: &TraderInfo,
    metadata: &PhoenixMetadata,
) -> Result<Box<dyn Machine>, String> {
    let bps = pct_to_bps(trigger_profit_pct).map_err(|e| e.to_string())?;
    let calc = metadata
        .get_market_calculator(symbol)
        .ok_or_else(|| format!("unknown market {symbol}"))?;
    let (base, vq) = trader
        .entries
        .get(symbol)
        .copied()
        .filter(|(base, vq)| *base != 0 && *vq != 0)
        .ok_or_else(|| format!("the {symbol} position has no entry price to move the stop to"))?;
    let entry_price = calc.price_from_lots(
        BaseLots::new(base.unsigned_abs()),
        QuoteLots::new(vq.unsigned_abs()),
    );
    let entry = calc
        .price_to_ticks_rounded(
            entry_price,
            match side {
                PositionSide::Long => RoundingMode::Ceil,
                PositionSide::Short => RoundingMode::Floor,
            },
        )
        .map_err(|e| format!("entry price {entry_price}: {e:?}"))?
        .as_inner();
    let live = trader.stops.get(symbol).and_then(|s| s.first().copied());
    let order = Breakeven::new(side, entry, bps, live.map(|(_, t)| t))
        .map_err(|e| format!("breakeven refused: {e}"))?;
    let price = |t: u64| {
        format!(
            "{}",
            calc.ticks_to_price(phoenix_rise::math::quantities::Ticks::new(t))
        )
    };
    let detail = format!(
        "moves the {symbol} stop to entry {} once the mark reaches {} (+{trigger_profit_pct}%)",
        price(entry),
        price(order.trigger())
    );
    Ok(Box::new(BreakevenMachine {
        symbol: symbol.to_string(),
        side,
        order,
        live,
        state: OrderState::Armed,
        detail,
    }))
}

impl Machine for BreakevenMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent> {
        if tick.symbol != self.symbol {
            return Vec::new();
        }
        let p = |t: u64| ctx.price(&self.symbol, t);
        match self.order.on_mark(tick.slot, mark) {
            None => Vec::new(),
            Some(BeStep::KeptLive { mark, stop, .. }) => {
                self.state = OrderState::Done;
                self.detail = format!(
                    "mark {} reached the trigger; the trader's stop {} is already at or past entry, so it stays",
                    p(mark),
                    p(stop)
                );
                vec![step("kept_live", self.detail.clone())]
            }
            Some(BeStep::Moved { mark, stop, .. }) => {
                self.state = OrderState::Fired;
                self.detail = format!(
                    "mark {} reached the trigger: stop → entry {}",
                    p(mark),
                    p(stop)
                );
                vec![
                    step("moved", self.detail.clone()),
                    Intent::Tx(Tx::PlaceStop {
                        symbol: self.symbol.clone(),
                        side: self.side,
                        trigger: stop,
                        replace: self.live.map(|(i, _)| i),
                    }),
                ]
            }
        }
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        let Tx::PlaceStop { trigger, .. } = tx else {
            return Vec::new();
        };
        if sim.ok {
            self.state = OrderState::Done;
            self.detail = format!("native stop at entry {}", ctx.price(&self.symbol, *trigger));
        } else {
            self.state = OrderState::Error;
            self.detail = format!(
                "moving the stop to entry failed in simulation: {}",
                sim.error.as_deref().unwrap_or("no error given")
            );
        }
        Vec::new()
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }

    fn on_stop_landed(&mut self, symbol: &str, stop: Option<(u8, u64)>) {
        if symbol == self.symbol {
            self.live = stop;
        }
    }
}
