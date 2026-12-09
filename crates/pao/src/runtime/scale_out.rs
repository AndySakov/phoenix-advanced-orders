//! The runtime's glue for [`crate::orders::scale_out`]. On the first mark it places one native
//! take-profit leg per level not yet reached, sized in base lots, in one transaction. When a
//! level with a leg crosses, Phoenix's keeper fills it (not simulated); after the backstop
//! delay the fired legs still on chain are cancelled first, in a transaction of their own, and
//! once that lands the position is read and a reduce-only IOC closes only what the keeper
//! left: the keeper can't fill a leg after the read the close is sized from.
//! Levels already reached at the first mark, and every level if the legs can't be placed, are
//! taken with IOCs at once.

use phoenix_rise::api::PhoenixMetadata;

use super::machine::{Ctx, Intent, Machine};
use super::{OrderState, ScaleLevel, SimResult, Tx};
use crate::mark::MarkTick;
use crate::orders::scale_out::{Level, ScaleOut, ScaleOutOrder, Step};
use crate::trailing::{DEFAULT_BACKSTOP_SLOTS, PositionSide};

/// Closes per firing before the order gives up and says why.
const CLOSE_TRIES: u32 = 3;
/// Slots between cancels of the legs after the position closed or flipped (about 10 s).
const CANCEL_EVERY_SLOTS: u64 = 25;

#[derive(Clone, Debug, PartialEq)]
enum Native {
    /// Waiting for the first mark.
    Unplaced,
    /// The placement is out; these level indexes have legs in it.
    Placing(Vec<usize>),
    /// These level indexes have legs on chain.
    Placed(Vec<usize>),
    /// No legs: every level is taken with IOCs.
    Off,
}

/// What a scale-out keeps across a restart.
#[derive(serde::Serialize, serde::Deserialize)]
struct ScaleOutMemory {
    /// The position's size when the order was armed: the levels' chunks come from it.
    basis_lots: u64,
    /// Which levels fired, nearest-first.
    fired: Vec<bool>,
    /// Each level's chunk, nearest-first, scaled down if the position shrank. Absent in what
    /// an earlier version saved: the chunks come from the basis then.
    #[serde(default)]
    chunks: Option<Vec<u64>>,
    /// The levels with native legs on chain (or in a placement that was out).
    legs: Option<Vec<usize>>,
    /// The legs couldn't be placed: every level is taken with IOCs.
    off: bool,
    attempts: u32,
}

pub(crate) struct ScaleOutMachine {
    id: String,
    symbol: String,
    asset: u32,
    side: PositionSide,
    /// Trigger ticks per level, nearest-first.
    triggers: Vec<u64>,
    engine: ScaleOut,
    native: Native,
    backstop_due: Option<u64>,
    /// The legs (trigger, lots) that fired since the last backstop.
    fired_legs: Vec<(u64, u64)>,
    /// The fired legs' cancel is out: the backstop reads once it settles.
    cancelling: bool,
    read_slot: u64,
    attempts: u32,
    /// The first slot the legs' cancel may be sent again.
    cancel_after: u64,
    /// A cancel of its legs landed (or, simulated, passed).
    cancelled: bool,
    state: OrderState,
    detail: String,
}

pub(crate) fn build(
    levels: &[ScaleLevel],
    symbol: &str,
    metadata: &PhoenixMetadata,
    position: i64,
    order_id: &str,
) -> Result<Box<dyn Machine>, String> {
    let asset = metadata
        .get_market(symbol)
        .ok_or_else(|| format!("unknown market {symbol}"))?
        .asset_id;
    let calc = metadata
        .get_market_calculator(symbol)
        .ok_or_else(|| format!("unknown market {symbol}"))?;
    let side = if position > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let mut engine = ScaleOut::default();
    let chunks = engine
        .arm(ScaleOutOrder {
            id: order_id.to_string(),
            asset,
            side,
            basis_lots: position.unsigned_abs(),
            levels: levels
                .iter()
                .map(|l| Level {
                    price_usd: l.price,
                    percent: l.pct,
                })
                .collect(),
        })
        .map_err(|e| format!("scale-out refused: {e:?}"))?;
    let armed = engine.order(order_id).expect("armed").levels.clone();
    let triggers = armed
        .iter()
        .map(|l| {
            calc.price_to_ticks(l.price_usd)
                .map(|t| t.as_inner())
                .map_err(|e| format!("level {}: {e:?}", l.price_usd))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ladder = armed
        .iter()
        .zip(&chunks)
        .map(|(l, c)| format!("{c} lots at {}", l.price_usd))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Box::new(ScaleOutMachine {
        id: order_id.to_string(),
        symbol: symbol.to_string(),
        asset,
        side,
        triggers,
        engine,
        native: Native::Unplaced,
        backstop_due: None,
        fired_legs: Vec::new(),
        cancelling: false,
        read_slot: 0,
        attempts: 0,
        cancel_after: 0,
        cancelled: false,
        state: OrderState::Armed,
        detail: format!(
            "take profit on the {symbol} {} of {} lots: {ladder}",
            match side {
                PositionSide::Long => "long",
                PositionSide::Short => "short",
            },
            position.unsigned_abs()
        ),
    }))
}

impl ScaleOutMachine {
    fn read(&mut self, ctx: &Ctx<'_>) -> Vec<Intent> {
        let Some(&mark) = ctx.marks.get(&self.symbol) else {
            return Vec::new();
        };
        let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        let Some(steps) = self.engine.on_position(&self.id, self.read_slot, position) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for s in steps {
            match s {
                Step::Close {
                    base_lots,
                    client_order_id,
                    ..
                } => {
                    out.push(Intent::Step {
                        step: "close",
                        detail: format!(
                            "{base_lots} of {} lots reduce-only at mark {}",
                            ctx.open(&self.symbol, self.side),
                            ctx.price(&self.symbol, mark)
                        ),
                    });
                    out.push(Intent::Tx(Tx::Close {
                        symbol: self.symbol.clone(),
                        side: self.side,
                        base_lots,
                        mark,
                        client_order_id,
                    }));
                }
                Step::Taken { levels_left, .. } => {
                    self.attempts = 0;
                    let lots = ctx.open(&self.symbol, self.side);
                    if levels_left == 0 {
                        self.state = OrderState::Done;
                        self.detail =
                            format!("done: every level taken; {lots} {} lots left", self.symbol);
                    } else {
                        self.detail = format!(
                            "level taken; {levels_left} level(s) left; {lots} {} lots open",
                            self.symbol
                        );
                    }
                    out.push(Intent::Step {
                        step: if levels_left == 0 { "done" } else { "taken" },
                        detail: self.detail.clone(),
                    });
                }
                Step::Flat { .. } => {
                    self.state = OrderState::Done;
                    self.detail = format!(
                        "the {} position is flat or flipped: the rest of the ladder is cancelled",
                        self.symbol
                    );
                    out.push(Intent::Step {
                        step: "flat",
                        detail: self.detail.clone(),
                    });
                }
                Step::Fired { .. } => {}
            }
        }
        out
    }

    /// Between firings, keeps the legs on Phoenix in step with the position. Closed or
    /// flipped: its legs still on chain are cancelled (the order stays open, sending the cancel
    /// at most every [`CANCEL_EVERY_SLOTS`], until a read no longer shows them), then the
    /// ladder stops. Shrunk below what the legs add up to: once every leg is seen on chain,
    /// they are cancelled and placed again, scaled down to the position, so the first to fire
    /// can't take more than its share. Grown: the legs stay as they are.
    fn follow_position(&mut self, ctx: &Ctx<'_>, slot: u64) -> Vec<Intent> {
        if !matches!(self.native, Native::Placed(_)) {
            return Vec::new();
        }
        let position = ctx.positions.get(&self.symbol).copied().unwrap_or(0);
        let open = ctx.open(&self.symbol, self.side);
        if open == 0 {
            let what = if position == 0 {
                format!(
                    "the {} position is closed: the take-profit ladder stops.",
                    self.symbol
                )
            } else {
                format!(
                    "the {} position flipped to {position} lots: the take-profit ladder was for \
                     the other side and stops.",
                    self.symbol
                )
            };
            let mine = self.own_legs(ctx);
            if !mine.is_empty() {
                self.detail = format!("{what} Cancelling its legs on Phoenix");
                if slot < self.cancel_after {
                    return Vec::new();
                }
                self.cancel_after = slot + CANCEL_EVERY_SLOTS;
                return vec![
                    Intent::Step {
                        step: "cancel_legs",
                        detail: self.detail.clone(),
                    },
                    Intent::Tx(Tx::Cancel {
                        symbol: self.symbol.clone(),
                        side: self.side,
                        orders: mine,
                    }),
                ];
            }
            self.state = if position == 0 {
                OrderState::Done
            } else {
                OrderState::Error
            };
            self.detail = match (self.cancelled, position) {
                (true, _) => format!("{what} Its legs are cancelled"),
                (false, 0) => format!(
                    "{what} Its legs stay on Phoenix: cancel them there, or they act on the next \
                     {} position",
                    self.symbol
                ),
                (false, _) => format!("{what} Its legs stay on Phoenix: cancel them there"),
            };
            return vec![Intent::Step {
                step: "stopped",
                detail: self.detail.clone(),
            }];
        }
        let (_, before) = self.legs();
        if before.iter().map(|&(_, l)| l).sum::<u64>() <= open {
            return Vec::new();
        }
        let on_chain = ctx
            .take_profits
            .get(&self.symbol)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut cancel = Vec::new();
        for &(trigger, lots) in &before {
            match on_chain
                .iter()
                .find(|&&(i, t, l)| t == trigger && l == Some(lots) && !cancel.contains(&i))
            {
                Some(&(i, ..)) => cancel.push(i),
                None => return Vec::new(),
            }
        }
        if !self.engine.shrink_to(&self.id, open) {
            return Vec::new();
        }
        let (levels, legs) = self.legs();
        let was: u64 = before.iter().map(|&(_, l)| l).sum();
        self.detail = format!(
            "the {} position shrank to {open} lots: take-profit legs for {was} lots re-placed as {}",
            self.symbol,
            legs.iter()
                .map(|&(t, lots)| format!("{lots} lots at {}", ctx.price(&self.symbol, t)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.native = Native::Placing(levels);
        vec![
            Intent::Step {
                step: "resize_legs",
                detail: self.detail.clone(),
            },
            Intent::Tx(Tx::PlaceTakeProfits {
                symbol: self.symbol.clone(),
                side: self.side,
                legs,
                cancel,
            }),
        ]
    }

    /// The legs of levels not yet fired that the last read still holds: a take-profit-only
    /// order at the leg's trigger, for its lots.
    fn own_legs(&self, ctx: &Ctx<'_>) -> Vec<super::Resting> {
        let held = ctx
            .resting
            .get(&self.symbol)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut mine: Vec<super::Resting> = Vec::new();
        for (trigger, lots) in self.legs().1 {
            if let Some(r) = held.iter().copied().find(|r| {
                let (take_profit, other) = match self.side {
                    PositionSide::Long => (r.greater, r.less),
                    PositionSide::Short => (r.less, r.greater),
                };
                take_profit == Some(trigger)
                    && other.is_none()
                    && r.lots == Some(lots)
                    && !mine.contains(r)
            }) {
                mine.push(r);
            }
        }
        mine
    }

    /// The indexes of the legs that fired, as the last read shows them still on chain. Each
    /// is cancelled before the backstop closes: one the keeper filled meanwhile is already
    /// gone, so the read after the cancel shows its fill, and one it hadn't can no longer
    /// fill on top of the close.
    fn fired_legs_on_chain(&mut self, ctx: &Ctx<'_>) -> Vec<u8> {
        let on_chain = ctx
            .take_profits
            .get(&self.symbol)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut cancel = Vec::new();
        for (trigger, lots) in std::mem::take(&mut self.fired_legs) {
            if let Some(&(i, ..)) = on_chain
                .iter()
                .find(|&&(i, t, l)| t == trigger && l == Some(lots) && !cancel.contains(&i))
            {
                cancel.push(i);
            }
        }
        cancel
    }

    /// Legs for the levels not yet fired, nearest-first; a zero-lot chunk gets none.
    fn legs(&self) -> (Vec<usize>, Vec<(u64, u64)>) {
        self.engine
            .unfired(&self.id)
            .into_iter()
            .filter(|&(_, _, lots)| lots > 0)
            .map(|(k, _, lots)| (k, (self.triggers[k], lots)))
            .unzip()
    }
}

impl Machine for ScaleOutMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, _: u64) -> Vec<Intent> {
        if tick.symbol != self.symbol || self.state.is_terminal() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut read_now = false;
        for (_, s) in self.engine.on_mark(self.asset, tick.slot, tick.mark_price) {
            let Step::Fired {
                slot,
                level,
                mark_usd,
                level_usd,
                chunk_lots,
                client_order_id,
            } = s
            else {
                continue;
            };
            self.read_slot = self.read_slot.max(slot);
            self.state = OrderState::Fired;
            self.detail = format!(
                "level {} at {level_usd} fired: {chunk_lots} lots owed",
                level + 1
            );
            out.push(Intent::Step {
                step: "fired",
                detail: format!(
                    "{} {mark_usd} reached level {} at {level_usd}: {chunk_lots} lots owed · client order id {client_order_id:#034x}",
                    self.symbol,
                    level + 1
                ),
            });
            let has_leg = matches!(&self.native, Native::Placed(k) | Native::Placing(k) if k.contains(&level));
            if has_leg {
                let due = slot + DEFAULT_BACKSTOP_SLOTS;
                self.engine
                    .keeper_fills(&self.id, ctx.open(&self.symbol, self.side), due);
                self.backstop_due = Some(due);
                self.fired_legs.push((self.triggers[level], chunk_lots));
                out.push(Intent::Step {
                    step: "crossed",
                    detail: format!(
                        "live, Phoenix's keeper would fill the native leg for level {} (not simulated); backstop due at slot {due}",
                        level + 1
                    ),
                });
            } else {
                read_now = true;
            }
        }
        if read_now {
            out.extend(self.read(ctx));
        }
        if self.native == Native::Unplaced && !self.state.is_terminal() {
            let (levels, legs) = self.legs();
            if legs.is_empty() {
                self.native = Native::Off;
            } else {
                out.push(Intent::Step {
                    step: "place_legs",
                    detail: legs
                        .iter()
                        .map(|&(t, lots)| format!("{lots} lots at {}", ctx.price(&self.symbol, t)))
                        .collect::<Vec<_>>()
                        .join(", "),
                });
                self.native = Native::Placing(levels);
                out.push(Intent::Tx(Tx::PlaceTakeProfits {
                    symbol: self.symbol.clone(),
                    side: self.side,
                    legs,
                    cancel: Vec::new(),
                }));
            }
        }
        if self.backstop_due.is_none() && !self.cancelling && !self.state.is_terminal() {
            out.extend(self.follow_position(ctx, tick.slot));
        }
        if let Some(due) = self.backstop_due
            && tick.slot >= due
        {
            self.backstop_due = None;
            self.read_slot = self.read_slot.max(tick.slot);
            let cancel = self.fired_legs_on_chain(ctx);
            if cancel.is_empty() {
                out.push(Intent::Step {
                    step: "backstop",
                    detail: format!(
                        "{} slots after the crossing: closing what the keeper left, reduce-only",
                        DEFAULT_BACKSTOP_SLOTS
                    ),
                });
                out.extend(self.read(ctx));
            } else {
                self.cancelling = true;
                out.push(Intent::Step {
                    step: "backstop",
                    detail: format!(
                        "{} slots after the crossing the keeper hasn't filled {} fired leg(s): \
                         cancelling them first, then closing what is left, reduce-only",
                        DEFAULT_BACKSTOP_SLOTS,
                        cancel.len()
                    ),
                });
                out.push(Intent::Tx(Tx::PlaceTakeProfits {
                    symbol: self.symbol.clone(),
                    side: self.side,
                    legs: Vec::new(),
                    cancel,
                }));
            }
        }
        out
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        match tx {
            Tx::PlaceTakeProfits { legs, .. } if legs.is_empty() && self.cancelling => {
                self.cancelling = false;
                let mut out = vec![Intent::Step {
                    step: if sim.ok {
                        "legs_cancelled"
                    } else {
                        "cancel_failed"
                    },
                    detail: match &sim.error {
                        None => "the fired legs are cancelled: closing what is left".into(),
                        Some(e) => format!(
                            "the fired legs couldn't be cancelled ({e}): closing what is left"
                        ),
                    },
                }];
                out.extend(self.read(ctx));
                out
            }
            Tx::PlaceTakeProfits { legs, .. } => {
                let Native::Placing(levels) = std::mem::replace(&mut self.native, Native::Off)
                else {
                    return Vec::new();
                };
                if sim.ok {
                    self.native = Native::Placed(levels);
                    if self.state == OrderState::Armed {
                        self.detail = format!(
                            "{} native take-profit leg(s) placed in simulation (shadow mode: nothing sent); live, Phoenix's keeper would fill each at its level",
                            legs.len()
                        );
                    }
                    vec![Intent::Step {
                        step: "placed",
                        detail: format!(
                            "{} native take-profit leg(s) placed in simulation; nothing sent",
                            legs.len()
                        ),
                    }]
                } else {
                    // A level that crossed while the placement was out has no leg: its lots
                    // are owed and the next read closes them with an IOC.
                    self.backstop_due = None;
                    let mut out = vec![Intent::Step {
                        step: "legs_refused",
                        detail: format!(
                            "the native legs failed in simulation ({}): taking profit with IOCs at each level instead",
                            sim.error.as_deref().unwrap_or("unknown error")
                        ),
                    }];
                    out.extend(self.read(ctx));
                    out
                }
            }
            Tx::Close { .. } => {
                self.attempts += 1;
                self.engine.close_settled(&self.id, self.read_slot + 1);
                self.read_slot += 1;
                let mut out = self.read(ctx);
                if self.attempts >= CLOSE_TRIES && out.iter().any(|i| matches!(i, Intent::Tx(_))) {
                    out.retain(|i| {
                        !matches!(i, Intent::Tx(_) | Intent::Step { step: "close", .. })
                    });
                    self.state = OrderState::Error;
                    self.detail = format!(
                        "{CLOSE_TRIES} closes didn't take the level's lots; last: {}",
                        sim.error.as_deref().unwrap_or("no fill")
                    );
                    out.push(Intent::Step {
                        step: "error",
                        detail: self.detail.clone(),
                    });
                }
                out
            }
            Tx::Cancel { .. } => {
                self.cancelled |= sim.ok;
                Vec::new()
            }
            Tx::PlaceStop { .. } | Tx::PlaceBracket { .. } => Vec::new(),
        }
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }

    fn memory(&self) -> Option<serde_json::Value> {
        let order = self.engine.order(&self.id)?;
        let (legs, off) = match &self.native {
            Native::Unplaced => (None, false),
            Native::Placing(k) | Native::Placed(k) => (Some(k.clone()), false),
            Native::Off => (None, true),
        };
        serde_json::to_value(ScaleOutMemory {
            basis_lots: order.basis_lots,
            fired: self.engine.fired(&self.id),
            chunks: Some(self.engine.chunks(&self.id)),
            legs,
            off,
            attempts: self.attempts,
        })
        .ok()
    }

    fn recall(&mut self, memory: &serde_json::Value) {
        let Ok(m) = serde_json::from_value::<ScaleOutMemory>(memory.clone()) else {
            return;
        };
        let Some(mut order) = self.engine.order(&self.id).cloned() else {
            return;
        };
        order.basis_lots = m.basis_lots;
        let mut engine = ScaleOut::default();
        if engine.arm(order).is_err() {
            return;
        }
        engine.recall_fired(&self.id, &m.fired);
        if let Some(chunks) = &m.chunks {
            engine.recall_chunks(&self.id, chunks);
        }
        self.engine = engine;
        self.native = match (m.legs, m.off) {
            (Some(k), _) => Native::Placed(k),
            (None, true) => Native::Off,
            (None, false) => Native::Unplaced,
        };
        self.attempts = m.attempts;
        let left = m.fired.iter().filter(|f| !**f).count();
        self.detail = format!(
            "resumed with {left} of {} level(s) left, sized from the {} lots it was armed on",
            m.fired.len(),
            m.basis_lots
        );
    }
}
