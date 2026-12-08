//! The runtime's glue for [`crate::orders::scale_out`]: levels fire on the position's own
//! mark, each close is a reduce-only IOC the runtime simulates, and the next read is the
//! position with the simulated fill applied.

use super::machine::{Ctx, Intent, Machine};
use super::{OrderState, ScaleLevel, SimResult, Tx};
use crate::mark::MarkTick;
use crate::orders::scale_out::{Level, ScaleOut, ScaleOutOrder, Step};
use crate::trailing::PositionSide;

/// Closes per firing before the order gives up and says why.
const CLOSE_TRIES: u32 = 3;

pub(crate) struct ScaleOutMachine {
    id: String,
    symbol: String,
    asset: u32,
    side: PositionSide,
    engine: ScaleOut,
    read_slot: u64,
    attempts: u32,
    state: OrderState,
    detail: String,
}

pub(crate) fn build(
    levels: &[ScaleLevel],
    symbol: &str,
    asset: u32,
    position: i64,
    order_id: &str,
) -> Result<Box<dyn Machine>, String> {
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
    let ladder = engine
        .order(order_id)
        .expect("armed")
        .levels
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
        engine,
        read_slot: 0,
        attempts: 0,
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
}

impl Machine for ScaleOutMachine {
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, _: u64) -> Vec<Intent> {
        if tick.symbol != self.symbol {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (_, s) in self.engine.on_mark(self.asset, tick.slot, tick.mark_price) {
            if let Step::Fired {
                slot,
                level,
                mark_usd,
                level_usd,
                chunk_lots,
                client_order_id,
            } = s
            {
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
            }
        }
        if !out.is_empty() {
            out.extend(self.read(ctx));
        }
        out
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        let Tx::Close { .. } = tx else {
            return Vec::new();
        };
        self.attempts += 1;
        self.engine.close_settled(&self.id, self.read_slot + 1);
        self.read_slot += 1;
        let mut out = self.read(ctx);
        if self.attempts >= CLOSE_TRIES && out.iter().any(|i| matches!(i, Intent::Tx(_))) {
            out.retain(|i| !matches!(i, Intent::Tx(_) | Intent::Step { step: "close", .. }));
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

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}
