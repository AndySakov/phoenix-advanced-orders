//! The bracket and the time exit as runtime machines: the glue between
//! [`crate::orders::bracket`] / [`crate::orders::time_exit`] and the runtime's intents.

use phoenix_rise::api::PhoenixMetadata;

use super::machine::{Ctx, Intent, Machine};
use super::{OrderState, SimResult, TraderInfo, Tx};
use crate::mark::MarkTick;
use crate::orders::bracket::{Bracket, BracketConfig, Step as BracketStep};
use crate::orders::time_exit::{Step as ExitStep, TimeExit};
use crate::trailing::{DEFAULT_BACKSTOP_SLOTS, PositionSide, Trail, TrailConfig};

/// Closes a time exit sends before it gives up, as the cross order does.
const EXIT_CLOSE_TRIES: u32 = 3;

fn step(step: &'static str, detail: String) -> Intent {
    Intent::Step { step, detail }
}

fn close(symbol: &str, side: PositionSide, base_lots: u64, mark: u64, id: u128) -> Intent {
    Intent::Tx(Tx::Close {
        symbol: symbol.to_string(),
        side,
        base_lots,
        mark,
        client_order_id: id,
    })
}

/// Builds a bracket on `symbol`, refusing parameters it can never arm with.
pub(crate) fn bracket(
    symbol: &str,
    side: PositionSide,
    trail_bps: u32,
    take_profit_price: f64,
    trader: &TraderInfo,
    metadata: &PhoenixMetadata,
) -> Result<Box<dyn Machine>, String> {
    let calc = metadata
        .get_market_calculator(symbol)
        .ok_or_else(|| format!("unknown market {symbol}"))?;
    let take_profit = calc
        .price_to_ticks(take_profit_price)
        .map_err(|e| format!("take-profit price {take_profit_price}: {e:?}"))?
        .as_inner();
    let config = BracketConfig {
        trail: TrailConfig {
            side,
            trail: Trail::Bps(trail_bps),
            min_step: 5,
            min_interval_slots: 25,
        },
        take_profit,
    };
    config
        .trail
        .check()
        .map_err(|e| format!("bracket refused: {e:?}"))?;
    let live = trader.stops.get(symbol).and_then(|s| s.first().copied());
    let detail = format!(
        "waiting for the first {symbol} mark; take-profit at {take_profit_price}{}",
        match live {
            Some((i, _)) => format!(", replacing native stop #{i}"),
            None => String::new(),
        }
    );
    Ok(Box::new(BracketMachine {
        symbol: symbol.to_string(),
        side,
        config,
        live,
        bracket: None,
        state: OrderState::Armed,
        detail,
    }))
}

struct BracketMachine {
    symbol: String,
    side: PositionSide,
    config: BracketConfig,
    /// The trader's live native stop (index, trigger): each placement replaces that order.
    /// In shadow mode the chain never changes, so it stays the one to replace; in live mode it
    /// becomes the order each placement lands.
    live: Option<(u8, u64)>,
    bracket: Option<Bracket>,
    state: OrderState,
    detail: String,
}

impl BracketMachine {
    fn place(&self, stop: u64, take_profit: u64) -> Intent {
        Intent::Tx(Tx::PlaceBracket {
            symbol: self.symbol.clone(),
            side: self.side,
            stop,
            take_profit,
            replace: self.live.map(|(i, _)| i),
        })
    }
}

impl Machine for BracketMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent> {
        let mut out = Vec::new();
        let p = |t: u64| ctx.price(&self.symbol, t);
        if tick.symbol == self.symbol {
            let steps = match self.bracket.as_mut() {
                Some(b) => b.on_mark(tick.slot, mark),
                None => match Bracket::arm(
                    self.config,
                    tick.slot,
                    mark,
                    self.live.map(|(_, t)| t),
                    DEFAULT_BACKSTOP_SLOTS,
                ) {
                    Ok((b, first)) => {
                        self.bracket = Some(b);
                        vec![first]
                    }
                    Err(e) => {
                        self.state = OrderState::Error;
                        self.detail = format!("couldn't arm at mark {}: {e}", p(mark));
                        return vec![step("error", self.detail.clone())];
                    }
                },
            };
            for s in steps {
                match s {
                    BracketStep::Armed {
                        mark,
                        stop,
                        take_profit,
                        ..
                    } => {
                        self.detail =
                            format!("stop leg {}, take-profit leg {}", p(stop), p(take_profit));
                        out.push(step(
                            "armed",
                            format!(
                                "bracket armed at mark {} → one native order: stop leg {}, take-profit leg {}",
                                p(mark),
                                p(stop),
                                p(take_profit)
                            ),
                        ));
                        out.push(self.place(stop, take_profit));
                    }
                    BracketStep::Ratcheted {
                        from,
                        to,
                        take_profit,
                        ..
                    } => {
                        self.detail =
                            format!("stop leg {}, take-profit leg {}", p(to), p(take_profit));
                        out.push(step(
                            "ratcheted",
                            format!(
                                "stop leg {} → {}, take-profit leg stays at {}",
                                p(from),
                                p(to),
                                p(take_profit)
                            ),
                        ));
                        out.push(self.place(to, take_profit));
                    }
                    BracketStep::RateLimited { wanted, .. } => out.push(step(
                        "rate_limited",
                        format!(
                            "wants the stop leg at {}, waits for the next allowed slot (at most one ratchet every {} slots)",
                            p(wanted),
                            self.config.trail.min_interval_slots
                        ),
                    )),
                    BracketStep::StopCrossed { slot, mark, stop } => {
                        self.state = OrderState::Fired;
                        self.detail = format!("stop leg {} crossed at {}", p(stop), p(mark));
                        out.push(step(
                            "crossed",
                            format!(
                                "mark {} reached the stop leg {}: Phoenix's keeper fires it and retires the take-profit leg (not simulated); backstop due at slot {}",
                                p(mark),
                                p(stop),
                                slot + DEFAULT_BACKSTOP_SLOTS
                            ),
                        ));
                    }
                    BracketStep::TakeProfitReached {
                        slot,
                        mark,
                        take_profit,
                    } => {
                        self.state = OrderState::Fired;
                        self.detail =
                            format!("take-profit leg {} reached at {}", p(take_profit), p(mark));
                        out.push(step(
                            "take_profit",
                            format!(
                                "mark {} reached the take-profit leg {}: Phoenix's keeper fires it and retires the stop leg (not simulated); backstop due at slot {}",
                                p(mark),
                                p(take_profit),
                                slot + DEFAULT_BACKSTOP_SLOTS
                            ),
                        ));
                    }
                    BracketStep::Breached { slot, mark, stop } => {
                        self.state = OrderState::Fired;
                        self.detail = format!("breached at {}: closing", p(mark));
                        out.push(step(
                            "breached",
                            format!(
                                "the trail wants the stop leg at {} but the mark is {}: placing it would fire at once, so the engine closes",
                                p(stop),
                                p(mark)
                            ),
                        ));
                        let open = ctx.open(&self.symbol, self.side);
                        if open > 0 {
                            out.push(close(
                                &self.symbol,
                                self.side,
                                open,
                                mark,
                                u128::from(slot),
                            ));
                        }
                    }
                    BracketStep::NewHigh { .. }
                    | BracketStep::Backstop { .. }
                    | BracketStep::CancelLegs { .. }
                    | BracketStep::Closed { .. } => {}
                }
            }
        }
        let Some(b) = self.bracket.as_mut().filter(|b| b.exiting()) else {
            return out;
        };
        let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        for s in b.on_position(tick.slot, position) {
            match s {
                BracketStep::Backstop { slot, base_lots } => {
                    let Some(&mark) = ctx.marks.get(&self.symbol) else {
                        continue;
                    };
                    out.push(step(
                        "backstop",
                        format!(
                            "the position is still {base_lots} lots {DEFAULT_BACKSTOP_SLOTS} slots after the leg fired: the engine closes it reduce-only at mark {}",
                            ctx.price(&self.symbol, mark)
                        ),
                    ));
                    out.push(close(
                        &self.symbol,
                        self.side,
                        base_lots,
                        mark,
                        u128::from(slot),
                    ));
                }
                BracketStep::CancelLegs { .. } => out.push(step(
                    "cancel_legs",
                    "position flat: the engine cancels any leg still active (shadow mode: the bracket never landed, so nothing to send)".into(),
                )),
                BracketStep::Closed { .. } => {
                    self.state = OrderState::Done;
                    self.detail = "position flat".into();
                    out.push(step("closed", "position flat: the bracket is done".into()));
                }
                _ => {}
            }
        }
        out
    }

    fn on_sim(&mut self, _: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        if matches!(tx, Tx::PlaceBracket { .. }) && !sim.ok {
            return vec![step(
                "place_failed",
                format!(
                    "the bracket placement failed in simulation: {}",
                    sim.error.as_deref().unwrap_or("unknown error")
                ),
            )];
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

/// Builds a time exit on `symbol`, refusing parameters it can never run with.
pub(crate) fn time_exit(
    symbol: &str,
    side: PositionSide,
    at_unix_ms: i64,
    close_pct: f64,
    order_id: &str,
) -> Result<Box<dyn Machine>, String> {
    let close_pct =
        super::machine::whole_pct(close_pct).map_err(|e| format!("time exit refused: {e}"))?;
    let exit = TimeExit::new(&format!("{order_id}-{symbol}"), side, at_unix_ms, close_pct)
        .map_err(|e| format!("time exit refused: {e}"))?;
    Ok(Box::new(TimeExitMachine {
        symbol: symbol.to_string(),
        side,
        exit,
        last_slot: 0,
        attempts: 0,
        state: OrderState::Armed,
        detail: format!("closes {close_pct}% reduce-only at {}", iso(at_unix_ms)),
    }))
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(
        || format!("{ms} ms"),
        |t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
    )
}

struct TimeExitMachine {
    symbol: String,
    side: PositionSide,
    exit: TimeExit,
    last_slot: u64,
    attempts: u32,
    state: OrderState,
    detail: String,
}

impl Machine for TimeExitMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, _: u64) -> Vec<Intent> {
        let mut out = Vec::new();
        self.last_slot = tick.slot;
        let now = i64::try_from(ctx.now_ms).unwrap_or(i64::MAX);
        if let Some(ExitStep::Fired { now_ms, .. }) = self.exit.on_clock(now) {
            self.state = OrderState::Fired;
            self.detail = format!("fired at {}", iso(now_ms));
            out.push(step(
                "fired",
                format!(
                    "it is {}: close {}% of the {} position reduce-only, client order id {:#034x}",
                    iso(now_ms),
                    self.exit.close_pct(),
                    self.symbol,
                    self.exit.client_order_id()
                ),
            ));
        }
        if !self.exit.has_fired() || self.exit.is_done() || self.state == OrderState::Error {
            return out;
        }
        // The close is limited off the target's mark: wait for one.
        let Some(&mark) = ctx.marks.get(&self.symbol) else {
            return out;
        };
        let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        match self.exit.on_position(tick.slot, position) {
            Some(ExitStep::Close {
                base_lots,
                client_order_id,
                ..
            }) => {
                out.push(step(
                    "close",
                    format!(
                        "close {base_lots} of {} lots reduce-only at mark {}",
                        crate::runtime::machine::open_lots(position, self.side),
                        ctx.price(&self.symbol, mark)
                    ),
                ));
                out.push(close(
                    &self.symbol,
                    self.side,
                    base_lots,
                    mark,
                    client_order_id,
                ));
            }
            Some(ExitStep::Done { .. }) => {
                self.state = OrderState::Done;
                self.detail = format!("done: closed {}%", self.exit.close_pct());
                out.push(step("done", self.detail.clone()));
            }
            Some(ExitStep::Flat { .. }) => {
                self.state = OrderState::Done;
                self.detail = "nothing to close: the position was flat".into();
                out.push(step("flat", self.detail.clone()));
            }
            Some(ExitStep::Fired { .. }) | None => {}
        }
        out
    }

    fn on_sim(&mut self, _: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        if !matches!(tx, Tx::Close { .. }) {
            return Vec::new();
        }
        self.exit.close_settled(self.last_slot);
        let filled = sim.fill.is_some_and(|f| f.base_lots > 0);
        if filled {
            return Vec::new();
        }
        self.attempts += 1;
        if self.attempts < EXIT_CLOSE_TRIES {
            return Vec::new();
        }
        self.state = OrderState::Error;
        self.detail = format!(
            "{EXIT_CLOSE_TRIES} closes didn't fill; last: {}",
            sim.error.as_deref().unwrap_or("no fill")
        );
        vec![step("error", self.detail.clone())]
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}
