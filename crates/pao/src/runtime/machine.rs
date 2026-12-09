//! Order kinds behind one trait: each turns marks and simulation results into steps and
//! transactions. The state machines themselves are `trailing`, `cross` and friends; this is
//! the glue that sizes and describes what they ask for.

use std::collections::BTreeMap;

use phoenix_rise::api::PhoenixMetadata;
use phoenix_rise::math::quantities::Ticks;

use super::{CrossAction, Direction, OrderSpec, OrderState, SimResult, TraderInfo, Tx};
use crate::cross::{Action, CrossMarket, CrossOrder, Step as CrossStep, When};
use crate::mark::MarkTick;
use crate::trailing::{Backstop, PositionSide, Step, Trail, TrailConfig, TrailingStop};

/// What an order sees when it runs: every market's last mark (ticks) and the
/// trader's positions as the runtime tracks them (signed base lots by symbol).
pub(crate) struct Ctx<'a> {
    pub metadata: &'a PhoenixMetadata,
    pub marks: &'a BTreeMap<String, u64>,
    pub positions: &'a BTreeMap<String, i64>,
    /// The trader's take-profit-only orders on chain as last read (see
    /// [`TraderInfo::take_profits`]).
    pub take_profits: &'a super::TakeProfits,
    /// Every active conditional order on chain as last read (see [`TraderInfo::resting`]).
    pub resting: &'a super::RestingOrders,
    /// The trader's position sequence numbers as last read (see [`TraderInfo::sequences`]).
    pub sequences: &'a BTreeMap<String, u8>,
    /// Phoenix's margin and funding for the trader, for kinds that act on them.
    pub health: Option<&'a super::HealthRead>,
    /// When the mark being handled arrived (Unix milliseconds): the wall clock live, the
    /// recorded arrival time in a replay.
    pub now_ms: u64,
}

impl Ctx<'_> {
    pub fn price(&self, symbol: &str, ticks: u64) -> String {
        match self.metadata.get_market_calculator(symbol) {
            Some(c) => format!("{}", c.ticks_to_price(Ticks::new(ticks))),
            None => format!("{ticks} ticks"),
        }
    }

    pub fn open(&self, symbol: &str, side: PositionSide) -> u64 {
        open_lots(self.positions.get(symbol).copied().unwrap_or(0), side)
    }
}

pub(crate) fn open_lots(base_lots: i64, side: PositionSide) -> u64 {
    match side {
        PositionSide::Long => base_lots.max(0).unsigned_abs(),
        PositionSide::Short => base_lots.min(0).unsigned_abs(),
    }
}

pub(crate) enum Intent {
    Step { step: &'static str, detail: String },
    Tx(Tx),
}

fn step(step: &'static str, detail: String) -> Intent {
    Intent::Step { step, detail }
}

/// An order kind the runtime can drive.
pub(crate) trait Machine {
    /// A new mark of `tick.symbol`, `mark` ticks (already deduplicated and nonzero).
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent>;
    /// The simulation of a transaction this order asked for. Positions in `ctx` already
    /// include its fill.
    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent>;
    fn state(&self) -> (OrderState, String);
    /// What this order learned while running that a fresh build from its params and a chain
    /// read can't know, saved so a restart takes it back with [`Machine::recall`]. `None`:
    /// nothing.
    fn memory(&self) -> Option<serde_json::Value> {
        None
    }
    /// Takes back what [`Machine::memory`] saved, before the first mark after a restart.
    fn recall(&mut self, _memory: &serde_json::Value) {}
    /// A live placement this order sent for `symbol` landed; `stop` is the stop it placed as
    /// read from chain after (index, trigger), `None` if the read doesn't show it. An order
    /// that replaces its stop replaces this one next.
    fn on_stop_landed(&mut self, _symbol: &str, _stop: Option<(u8, u64)>) {}
    /// `tx` wasn't sent because the network failed, or the mark on chain held it back (`why`).
    /// Returns whether this order tries again by itself; if not, it stops.
    fn on_unsent(&mut self, _tx: &Tx, _why: &str) -> bool {
        false
    }
}

/// Builds the machine for `spec` on `symbol` of `trader`, or says why it can't be armed.
pub(crate) fn build(
    spec: &OrderSpec,
    symbol: &str,
    trader: &TraderInfo,
    metadata: &PhoenixMetadata,
    order_id: &str,
    backstop_tries: Option<u32>,
) -> Result<Box<dyn Machine>, String> {
    if let OrderSpec::AutoProtect { trail_bps, symbols } = spec {
        return super::protect::build_auto_protect(*trail_bps, symbols.clone(), trader, order_id);
    }
    if let OrderSpec::DrawdownGuard { max_loss_usdc } = spec {
        return super::guard::build(*max_loss_usdc, trader, metadata, order_id);
    }
    let market = metadata
        .get_market(symbol)
        .ok_or_else(|| format!("unknown market {symbol}"))?;
    let lots = trader.positions.get(symbol).copied().unwrap_or(0);
    if lots == 0 {
        return Err(format!("{} has no {symbol} position", trader.trader));
    }
    let side = if lots > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    match spec {
        OrderSpec::Trailing {
            trail_bps,
            min_step_ticks,
            min_interval_slots,
            backstop_slots,
        } => {
            let config = TrailConfig {
                side,
                trail: Trail::Bps(*trail_bps),
                min_step: *min_step_ticks,
                min_interval_slots: *min_interval_slots,
            };
            config
                .check()
                .map_err(|e| format!("trailing stop refused: {e:?}"))?;
            let live = trader.stops.get(symbol).and_then(|s| s.first().copied());
            let detail = match live {
                Some((i, t)) => format!(
                    "waiting for the first {symbol} mark; will ratchet native stop #{i} (now at {})",
                    metadata
                        .get_market_calculator(symbol)
                        .map_or(t as f64, |c| c.ticks_to_price(Ticks::new(t)))
                ),
                None => format!(
                    "waiting for the first {symbol} mark; no native stop on chain, so the first step places one"
                ),
            };
            Ok(Box::new(TrailingOrder {
                symbol: symbol.to_string(),
                side,
                config,
                live,
                backstop_slots: *backstop_slots,
                backstop_tries,
                tries: 0,
                stop: None,
                recalled_high: None,
                on_chain: live.map(|(_, t)| t),
                covers: live.map(|_| lots.unsigned_abs()),
                resize_after: 0,
                cancel_after: 0,
                cancelled: false,
                own: None,
                backstop: None,
                backstop_for: None,
                state: OrderState::Armed,
                detail,
            }))
        }
        OrderSpec::Cross {
            ref_symbol,
            direction,
            level,
            action,
        } => {
            let reference = metadata
                .get_market(ref_symbol)
                .ok_or_else(|| format!("unknown market {ref_symbol}"))?
                .asset_id;
            let action = match *action {
                CrossAction::Close { close_pct } => Action::Close {
                    percent: whole_pct(close_pct)?,
                },
                CrossAction::Stop { stop_price } => Action::Stop {
                    trigger: metadata
                        .get_market_calculator(symbol)
                        .ok_or_else(|| format!("unknown market {symbol}"))?
                        .price_to_ticks(stop_price)
                        .map_err(|e| format!("stop price {stop_price}: {e:?}"))?
                        .as_inner(),
                },
            };
            let order = CrossOrder {
                id: order_id.to_string(),
                reference,
                when: match direction {
                    Direction::Below => When::AtOrBelow,
                    Direction::Above => When::AtOrAbove,
                },
                level_usd: *level,
                target: market.asset_id,
                side,
                action,
            };
            let mut cross = CrossMarket::default();
            cross
                .arm(order)
                .map_err(|e| format!("cross order refused: {e:?}"))?;
            let what = match action {
                Action::Close { percent } => format!("close {percent}% of"),
                Action::Stop { trigger } => format!("place a native stop at {trigger} ticks on"),
            };
            let dir = match direction {
                Direction::Below => "at or below",
                Direction::Above => "at or above",
            };
            Ok(Box::new(CrossMachine {
                id: order_id.to_string(),
                ref_symbol: ref_symbol.clone(),
                reference,
                symbol: symbol.to_string(),
                side,
                cross,
                fired: None,
                waiting: false,
                read_slot: 0,
                attempts: 0,
                state: OrderState::Armed,
                detail: format!(
                    "when {ref_symbol} trades {dir} {level}, {what} the {symbol} position"
                ),
            }))
        }
        OrderSpec::ScaleOut { levels } => {
            super::scale_out::build(levels, symbol, metadata, lots, order_id)
        }
        OrderSpec::Breakeven { trigger_profit_pct } => {
            super::protect::build_breakeven(*trigger_profit_pct, symbol, side, trader, metadata)
        }
        OrderSpec::AutoProtect { .. } => unreachable!("built before the position check"),
        OrderSpec::Bracket {
            trail_bps,
            take_profit_price,
        } => super::orders::bracket(
            symbol,
            side,
            *trail_bps,
            *take_profit_price,
            trader,
            metadata,
        ),
        OrderSpec::TimeExit {
            at_unix_ms,
            close_pct,
        } => super::orders::time_exit(symbol, side, *at_unix_ms, *close_pct, order_id),
        OrderSpec::LiquidationBuffer {
            min_margin_ratio,
            trim_pct,
        } => Ok(Box::new(super::health::BufferOrder::new(
            symbol,
            order_id,
            *min_margin_ratio,
            *trim_pct,
        )?)),
        OrderSpec::FundingGuard {
            max_funding_bps_per_hour,
            sustain_minutes,
            close_pct,
        } => Ok(Box::new(super::health::FundingOrder::new(
            symbol,
            order_id,
            *max_funding_bps_per_hour,
            *sustain_minutes,
            *close_pct,
        )?)),
        OrderSpec::DrawdownGuard { .. } => unreachable!("built before the position check"),
    }
}

/// A percentage the state machines can take: a whole number from 1 to 100.
pub(crate) fn whole_pct(p: f64) -> Result<u8, String> {
    if p.fract() == 0.0 && (1.0..=100.0).contains(&p) {
        Ok(p as u8)
    } else {
        Err(format!(
            "close_pct must be a whole number from 1 to 100, got {p}"
        ))
    }
}

/// A trailing stop on one position, and the backstop that closes what Phoenix's keeper
/// leaves after the stop crosses.
struct TrailingOrder {
    symbol: String,
    side: PositionSide,
    config: TrailConfig,
    /// The trader's live native stop (index, trigger): each placement replaces it. In shadow
    /// mode the chain never changes, so it stays the one to replace; in live mode it becomes
    /// the stop each placement lands.
    live: Option<(u8, u64)>,
    backstop_slots: u64,
    /// Backstop closes before giving up, if limited (the demo); `tries` made so far.
    backstop_tries: Option<u32>,
    tries: u32,
    stop: Option<TrailingStop>,
    /// The best mark an earlier run saw: the trail arms from it, never from a worse mark.
    recalled_high: Option<u64>,
    /// The trigger of the stop on chain as last placed or read; `None`: none.
    on_chain: Option<u64>,
    /// The lots the stop on chain was sized for: the position when it was placed, or when the
    /// order took over the trader's stop (which may be sized as a percent of the position).
    covers: Option<u64>,
    /// The first slot the stop may be placed again for a grown position.
    resize_after: u64,
    /// The first slot its stop's cancel may be sent again, after the position closed.
    cancel_after: u64,
    /// A cancel of its stop landed (or, simulated, passed).
    cancelled: bool,
    /// The trigger of the last stop this order landed on chain, this run or an earlier one.
    own: Option<u64>,
    backstop: Option<Backstop>,
    /// The sequence number of the position the backstop was armed for: it never closes
    /// another.
    backstop_for: Option<u8>,
    state: OrderState,
    detail: String,
}

/// What a trailing stop keeps across a restart.
#[derive(serde::Serialize, serde::Deserialize)]
struct TrailingMemory {
    /// The best mark seen, in ticks: the high for a long, the low for a short.
    high: Option<u64>,
    /// Backstop closes made.
    tries: u32,
    /// The trigger of the last stop the order landed, in ticks.
    #[serde(default)]
    own: Option<u64>,
}

impl TrailingOrder {
    fn place(&self, trigger: u64) -> Intent {
        Intent::Tx(Tx::PlaceStop {
            symbol: self.symbol.clone(),
            side: self.side,
            trigger,
            replace: self.live.map(|(i, _)| i),
        })
    }

    /// The stop this order landed, as the last read holds it: at the index it landed at, with
    /// its trigger and no other leg. `None`: not this order's (the trader's, taken over at
    /// arming), or gone (fired, or cancelled in Phoenix).
    fn own_stop(&self, ctx: &Ctx<'_>) -> Option<super::Resting> {
        let (index, trigger) = self.live?;
        if self.own != Some(trigger) {
            return None;
        }
        ctx.resting.get(&self.symbol)?.iter().copied().find(|r| {
            let (stop, other) = match self.side {
                PositionSide::Long => (r.less, r.greater),
                PositionSide::Short => (r.greater, r.less),
            };
            r.index == index && stop == Some(trigger) && other.is_none()
        })
    }

    /// The position under an armed stop is gone (closed) or on the other side (flipped). A
    /// stop this order landed is cancelled first: the order stays open, sending the cancel at
    /// most once per ratchet interval, until a read no longer shows the stop. Then it stops
    /// and says so. A stop it didn't place (the trader's) stays on Phoenix.
    fn closed_or_flipped(&mut self, ctx: &Ctx<'_>, slot: u64) -> Option<Vec<Intent>> {
        let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        if ctx.open(&self.symbol, self.side) > 0 {
            return None;
        }
        let what = if position == 0 {
            format!(
                "the {} position is closed: nothing left to protect.",
                self.symbol
            )
        } else {
            format!(
                "the {} position flipped to {position} lots: this stop was for the other side and \
                 stops.",
                self.symbol
            )
        };
        let at = |t: u64| ctx.price(&self.symbol, t);
        if let (Some(mine), Some(t)) = (self.own_stop(ctx), self.on_chain) {
            self.detail = format!("{what} Cancelling its stop at {} on Phoenix", at(t));
            if slot < self.cancel_after {
                return Some(Vec::new());
            }
            self.cancel_after = slot + self.config.min_interval_slots;
            return Some(vec![
                step("cancel_stop", self.detail.clone()),
                Intent::Tx(Tx::Cancel {
                    symbol: self.symbol.clone(),
                    side: self.side,
                    orders: vec![mine],
                }),
            ]);
        }
        let stop = match (self.on_chain, self.cancelled) {
            (Some(t), true) => format!(" Its stop at {} is cancelled", at(t)),
            (Some(t), false) if position == 0 => format!(
                " Its stop at {} stays on Phoenix: cancel it there, or it acts on the next {} \
                 position",
                at(t),
                self.symbol
            ),
            (Some(t), false) => format!(" Its stop at {} stays on Phoenix: cancel it there", at(t)),
            (None, _) => String::new(),
        };
        self.state = if position == 0 {
            OrderState::Done
        } else {
            OrderState::Error
        };
        self.detail = format!("{what}{stop}");
        Some(vec![step(
            if position == 0 { "closed" } else { "flipped" },
            self.detail.clone(),
        )])
    }

    /// The position grew past the lots the stop on chain was sized for: the stop is placed
    /// again at its trigger, sized for the whole position, so the lots added are covered and
    /// the live gate checks the bigger fill against the cap (over it, the send is refused and
    /// the order stops). At most once per ratchet interval. A shrink needs nothing: Phoenix
    /// fills a stop only up to the position.
    fn resize(&mut self, ctx: &Ctx<'_>, slot: u64) -> Vec<Intent> {
        let open = ctx.open(&self.symbol, self.side);
        let (Some(covers), Some(trigger)) = (self.covers, self.on_chain) else {
            return Vec::new();
        };
        if self.state != OrderState::Armed || open <= covers || slot < self.resize_after {
            return Vec::new();
        }
        self.resize_after = slot + self.config.min_interval_slots;
        vec![
            step(
                "resized",
                format!(
                    "the {} position grew from {covers} to {open} lots: the stop at {} is placed \
                     again for all {open}, checked against the live cap",
                    self.symbol,
                    ctx.price(&self.symbol, trigger)
                ),
            ),
            self.place(trigger),
        ]
    }

    fn close(&self, base_lots: u64, mark: u64, slot: u64) -> Intent {
        Intent::Tx(Tx::Close {
            symbol: self.symbol.clone(),
            side: self.side,
            base_lots,
            mark,
            client_order_id: u128::from(slot),
        })
    }
}

impl Machine for TrailingOrder {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, mark: u64) -> Vec<Intent> {
        if tick.symbol == self.symbol
            && self.state == OrderState::Armed
            && let Some(stopped) = self.closed_or_flipped(ctx, tick.slot)
        {
            return stopped;
        }
        let mut out = Vec::new();
        let p = |t: u64| ctx.price(&self.symbol, t);
        if tick.symbol == self.symbol {
            let steps = match self.stop.as_mut() {
                Some(s) => s.on_mark(tick.slot, mark),
                None => {
                    let from = match (self.recalled_high.take(), self.side) {
                        (Some(h), PositionSide::Long) => mark.max(h),
                        (Some(h), PositionSide::Short) => mark.min(h),
                        (None, _) => mark,
                    };
                    let armed = match self.live {
                        Some((_, live)) => {
                            TrailingStop::arm_over(self.config, tick.slot, from, live)
                        }
                        None => TrailingStop::arm(self.config, tick.slot, from),
                    };
                    match armed {
                        Ok((s, first)) => {
                            self.stop = Some(s);
                            vec![first]
                        }
                        Err(e) => {
                            self.state = OrderState::Error;
                            self.detail = format!("couldn't arm at mark {}: {e:?}", p(mark));
                            return vec![step("error", self.detail.clone())];
                        }
                    }
                }
            };
            for s in steps {
                match s {
                    Step::Armed { mark, stop, .. } => {
                        self.detail = format!("native stop at {}", p(stop));
                        out.push(step(
                            "armed",
                            format!(
                                "trailing stop armed at mark {} → native stop {}",
                                p(mark),
                                p(stop)
                            ),
                        ));
                        out.push(self.place(stop));
                    }
                    Step::KeptLive { mark, stop, .. } => {
                        let (detail, whose) = if self.own == Some(stop) {
                            (format!("native stop at {}", p(stop)), "the order's")
                        } else {
                            (
                                format!("native stop at {} (the trader's own)", p(stop)),
                                "the trader's",
                            )
                        };
                        self.detail = detail;
                        out.push(step(
                            "kept_live",
                            format!(
                                "armed at mark {}: {whose} stop {} is already tighter than the trail, so it stays; nothing to place",
                                p(mark),
                                p(stop)
                            ),
                        ));
                    }
                    Step::Ratcheted { from, to, .. } => {
                        self.detail = format!("native stop at {}", p(to));
                        out.push(step("ratcheted", format!("{} → {}", p(from), p(to))));
                        out.push(self.place(to));
                    }
                    Step::RateLimited { wanted, .. } => out.push(step(
                        "rate_limited",
                        format!(
                            "wants {}, waits for the next allowed slot (at most one ratchet every {} slots)",
                            p(wanted),
                            self.config.min_interval_slots
                        ),
                    )),
                    Step::Crossed { slot, mark, stop } => {
                        self.state = OrderState::Fired;
                        self.detail = format!(
                            "stop {} crossed at {}; backstop due at slot {}",
                            p(stop),
                            p(mark),
                            slot + self.backstop_slots
                        );
                        out.push(step(
                            "crossed",
                            format!(
                                "mark {} reached the stop {}: Phoenix's keeper fires the native stop (not simulated); backstop due at slot {}",
                                p(mark),
                                p(stop),
                                slot + self.backstop_slots
                            ),
                        ));
                        self.backstop = Some(Backstop::new(self.side, slot, self.backstop_slots));
                        self.backstop_for = ctx.sequences.get(&self.symbol).copied();
                    }
                    Step::Breached { slot, mark, stop } => {
                        self.state = OrderState::Fired;
                        self.detail = format!("breached at {}: closing", p(mark));
                        out.push(step(
                            "breached",
                            format!(
                                "the trail wants {} but the mark is {}: placing it would fire at once, so the engine closes",
                                p(stop),
                                p(mark)
                            ),
                        ));
                        let open = ctx.open(&self.symbol, self.side);
                        if open > 0 {
                            out.push(self.close(open, mark, slot));
                        }
                        self.backstop = Some(Backstop::new(self.side, slot, self.backstop_slots));
                        self.backstop_for = ctx.sequences.get(&self.symbol).copied();
                    }
                    Step::NewHigh { .. } | Step::Backstop { .. } | Step::Closed { .. } => {}
                }
            }
            if !out.iter().any(|i| matches!(i, Intent::Tx(_))) {
                out.extend(self.resize(ctx, tick.slot));
            }
        }
        if self.backstop.is_some()
            && let (Some(armed), Some(&now)) = (self.backstop_for, ctx.sequences.get(&self.symbol))
            && armed != now
        {
            self.backstop = None;
            self.state = OrderState::Done;
            self.detail = "position closed: the one open now is another".into();
            out.push(step(
                "closed",
                format!(
                    "the {} position the stop protected was closed and another opened since: \
                     the backstop leaves the new one alone",
                    self.symbol
                ),
            ));
            return out;
        }
        if let Some(b) = self.backstop.as_mut() {
            let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
            match b.on_position(tick.slot, position) {
                Some(Step::Backstop { slot, base_lots }) => {
                    let Some(&mark) = ctx.marks.get(&self.symbol) else {
                        return out;
                    };
                    if let Some(max) = self.backstop_tries
                        && self.tries >= max
                    {
                        self.backstop = None;
                        self.state = OrderState::Error;
                        self.detail = format!(
                            "the backstop closed {max} times, {} slots apart, and the position is still {base_lots} lots: the engine stops retrying",
                            self.backstop_slots
                        );
                        out.push(step("error", self.detail.clone()));
                        return out;
                    }
                    self.tries += 1;
                    out.push(step(
                        "backstop",
                        format!(
                            "the position is still {base_lots} lots {} slots after the crossing: the engine closes it reduce-only at mark {}",
                            self.backstop_slots,
                            ctx.price(&self.symbol, mark)
                        ),
                    ));
                    out.push(self.close(base_lots, mark, slot));
                }
                Some(Step::Closed { .. }) => {
                    self.backstop = None;
                    self.state = OrderState::Done;
                    self.detail = "position flat".into();
                    out.push(step(
                        "closed",
                        "position flat: nothing left to close".into(),
                    ));
                }
                _ => {}
            }
        }
        out
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        if let (Tx::Cancel { .. }, true) = (tx, sim.ok) {
            self.cancelled = true;
        }
        if let (Tx::PlaceStop { trigger, .. }, true) = (tx, sim.ok) {
            self.on_chain = Some(*trigger);
            self.covers = Some(ctx.open(&self.symbol, self.side));
            if sim.live.as_ref().is_some_and(crate::live::Outcome::landed) {
                self.own = Some(*trigger);
            }
            if let Some(s) = self.stop.as_mut() {
                s.placed();
            }
        }
        Vec::new()
    }

    fn on_unsent(&mut self, tx: &Tx, why: &str) -> bool {
        let (Tx::PlaceStop { .. }, Some(s)) = (tx, self.stop.as_mut()) else {
            return false;
        };
        if self.state.is_terminal() || self.state == OrderState::Fired {
            return false;
        }
        s.unsent(self.on_chain);
        self.detail = format!(
            "the stop wasn't moved, {}. Trying again",
            super::world::unsent(why)
        );
        true
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }

    fn memory(&self) -> Option<serde_json::Value> {
        let high = self
            .stop
            .as_ref()
            .map(TrailingStop::high)
            .or(self.recalled_high);
        if high.is_none() && self.tries == 0 && self.own.is_none() {
            return None;
        }
        serde_json::to_value(TrailingMemory {
            high,
            tries: self.tries,
            own: self.own,
        })
        .ok()
    }

    fn recall(&mut self, memory: &serde_json::Value) {
        if let Ok(m) = serde_json::from_value::<TrailingMemory>(memory.clone()) {
            self.recalled_high = m.high;
            self.tries = m.tries;
            self.own = m.own;
        }
    }

    fn on_stop_landed(&mut self, symbol: &str, stop: Option<(u8, u64)>) {
        if symbol == self.symbol {
            self.live = stop;
            self.on_chain = stop.map(|(_, t)| t);
        }
    }
}

/// Closes made per firing before a cross order gives up, as `pao demo` does.
const CROSS_CLOSE_TRIES: u32 = 3;

/// One cross-market order. A firing before the target market's first mark waits for it.
struct CrossMachine {
    id: String,
    ref_symbol: String,
    reference: u32,
    symbol: String,
    side: PositionSide,
    cross: CrossMarket,
    fired: Option<u128>,
    /// Fired, waiting for the target's first mark.
    waiting: bool,
    /// The slot the next position read is taken at.
    read_slot: u64,
    attempts: u32,
    state: OrderState,
    detail: String,
}

impl CrossMachine {
    fn read(&mut self, ctx: &Ctx<'_>) -> Vec<Intent> {
        let Some(&target_mark) = ctx.marks.get(&self.symbol) else {
            self.waiting = true;
            return Vec::new();
        };
        let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        let Some(steps) = self
            .cross
            .on_position(&self.id, self.read_slot, position, target_mark)
        else {
            return Vec::new();
        };
        let p = |t: u64| ctx.price(&self.symbol, t);
        let mut out = Vec::new();
        for s in steps {
            match s {
                CrossStep::Close {
                    base_lots,
                    client_order_id,
                    ..
                } => {
                    out.push(step(
                        "close",
                        format!(
                            "{base_lots} of {} lots reduce-only at mark {}",
                            ctx.open(&self.symbol, self.side),
                            p(target_mark)
                        ),
                    ));
                    out.push(Intent::Tx(Tx::Close {
                        symbol: self.symbol.clone(),
                        side: self.side,
                        base_lots,
                        mark: target_mark,
                        client_order_id,
                    }));
                }
                CrossStep::PlaceStop { trigger, .. } => {
                    out.push(step("place_stop", format!("native stop at {}", p(trigger))));
                    out.push(Intent::Tx(Tx::PlaceStop {
                        symbol: self.symbol.clone(),
                        side: self.side,
                        trigger,
                        replace: None,
                    }));
                }
                CrossStep::Breached { mark, trigger, .. } => out.push(step(
                    "breached",
                    format!(
                        "{} mark {} is already through the stop {}: closing instead",
                        self.symbol,
                        p(mark),
                        p(trigger)
                    ),
                )),
                CrossStep::Done { .. } => {
                    self.state = OrderState::Done;
                    self.detail = format!(
                        "done: the {} position is at or under what the order leaves",
                        self.symbol
                    );
                    out.push(step("done", self.detail.clone()));
                }
                CrossStep::Flat { .. } => {
                    self.state = OrderState::Done;
                    self.detail = format!(
                        "nothing to act on: the {} position is flat or flipped",
                        self.symbol
                    );
                    out.push(step("flat", self.detail.clone()));
                }
                CrossStep::Fired { .. } => {}
            }
        }
        out
    }
}

impl Machine for CrossMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, _: u64) -> Vec<Intent> {
        let mut out = Vec::new();
        if tick.symbol == self.ref_symbol && self.fired.is_none() {
            for (_, s) in self
                .cross
                .on_mark(self.reference, tick.slot, tick.mark_price)
            {
                if let CrossStep::Fired {
                    slot,
                    mark_usd,
                    level_usd,
                    client_order_id,
                } = s
                {
                    self.fired = Some(client_order_id);
                    self.read_slot = slot;
                    self.state = OrderState::Fired;
                    self.detail = format!("{} {mark_usd} crossed {level_usd}", self.ref_symbol);
                    out.push(step(
                        "fired",
                        format!(
                            "{} {mark_usd} crossed {level_usd} · client order id {client_order_id:#034x}",
                            self.ref_symbol
                        ),
                    ));
                    self.waiting = true;
                }
            }
        }
        if self.waiting && ctx.marks.contains_key(&self.symbol) {
            self.waiting = false;
            out.extend(self.read(ctx));
        }
        out
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        match tx {
            Tx::PlaceTakeProfits { .. } => Vec::new(),
            Tx::Close { .. } => {
                self.attempts += 1;
                self.cross.close_settled(&self.id, self.read_slot + 1);
                self.read_slot += 1;
                if self.attempts < CROSS_CLOSE_TRIES {
                    return self.read(ctx);
                }
                let mut out = self.read(ctx);
                if out.iter().any(|i| matches!(i, Intent::Tx(_))) {
                    out.retain(|i| !matches!(i, Intent::Tx(_)));
                    self.state = OrderState::Error;
                    self.detail = format!(
                        "{CROSS_CLOSE_TRIES} closes didn't bring the position down to what the order leaves; last: {}",
                        sim.error.as_deref().unwrap_or("no fill")
                    );
                    out.retain(|i| !matches!(i, Intent::Step { step: "close", .. }));
                    out.push(step("error", self.detail.clone()));
                }
                out
            }
            Tx::PlaceBracket { .. } | Tx::Cancel { .. } => Vec::new(),
            Tx::PlaceStop { .. } => {
                if sim.ok {
                    match self.cross.stop_placed(&self.id, self.read_slot, true) {
                        Some(CrossStep::Done { .. }) => {
                            self.state = OrderState::Done;
                            self.detail = "done: the native stop is placed".into();
                            vec![step("done", self.detail.clone())]
                        }
                        _ => Vec::new(),
                    }
                } else {
                    self.state = OrderState::Error;
                    self.detail = format!(
                        "the stop placement failed: {}",
                        sim.error.as_deref().unwrap_or("unknown error")
                    );
                    vec![step("error", self.detail.clone())]
                }
            }
        }
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}
