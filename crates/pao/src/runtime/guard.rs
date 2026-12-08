//! The drawdown guard in the runtime: account level, so it watches every position the runtime
//! tracks for the trader and every one of their markets, and closes them all through
//! [`Tx::Close`] once the loss reaches the limit.

use std::collections::BTreeMap;

use phoenix_rise::api::PhoenixMetadata;

use super::machine::{Ctx, Intent, Machine};
use super::{OrderState, SimResult, TraderInfo, Tx};
use crate::mark::MarkTick;
use crate::orders::guard::{DrawdownGuard, Phase, Position, Step, usdc_to_quote_lots};

/// Closes in a row that leave one market's position where it was before the guard gives up
/// with an error.
const GUARD_CLOSE_TRIES: u32 = 3;

pub(crate) struct GuardMachine {
    guard: DrawdownGuard,
    /// Base lots and virtual quote lots per symbol from one account read, for the entry price.
    entries: BTreeMap<String, (i64, i64)>,
    /// Symbol and tick size by asset id, and asset id by symbol.
    markets: BTreeMap<u64, (String, u64)>,
    asset: BTreeMap<String, u64>,
    read_slot: u64,
    /// Per symbol: closes since the position last shrank, and the size of the last close.
    tries: BTreeMap<String, (u32, u64)>,
    max_loss: u64,
    /// The whole percent of the limit the loss used when `detail` was last refreshed: the
    /// runtime publishes an order event on every change, so PnL isn't refreshed every mark.
    shown_pct: Option<i64>,
    state: OrderState,
    detail: String,
}

pub(crate) fn build(
    max_loss_usdc: f64,
    trader: &TraderInfo,
    metadata: &PhoenixMetadata,
    order_id: &str,
) -> Result<Box<dyn Machine>, String> {
    let max_loss = usdc_to_quote_lots(max_loss_usdc)
        .ok_or_else(|| format!("max loss must be a positive USDC amount, got {max_loss_usdc}"))?;
    let guard = DrawdownGuard::new(order_id, max_loss, false)
        .map_err(|e| format!("drawdown guard refused: {e:?}"))?;
    let mut markets = BTreeMap::new();
    let mut asset = BTreeMap::new();
    for symbol in metadata.symbols() {
        if let (Some(m), Some(c)) = (
            metadata.get_market(symbol),
            metadata.get_market_calculator(symbol),
        ) {
            markets.insert(
                u64::from(m.asset_id),
                (symbol.clone(), c.tick_size.as_inner()),
            );
            asset.insert(symbol.clone(), u64::from(m.asset_id));
        }
    }
    let entries = trader.entries.clone();
    let open = trader.positions.values().filter(|l| **l != 0).count();
    Ok(Box::new(GuardMachine {
        guard,
        entries,
        markets,
        asset,
        read_slot: 0,
        tries: BTreeMap::new(),
        max_loss,
        shown_pct: None,
        state: OrderState::Armed,
        detail: format!(
            "watching {open} position(s) on this trader; closes all of them reduce-only when unrealized loss reaches {max_loss_usdc} USDC"
        ),
    }))
}

impl GuardMachine {
    /// The runtime's positions as the guard reads them. A position keeps its entry price
    /// from the arming read while it stays on the same side, so a simulated partial close
    /// doesn't move it; a new or flipped position is priced from its first mark.
    fn read(&self, ctx: &Ctx<'_>) -> Vec<Position> {
        ctx.positions
            .iter()
            .filter(|(_, l)| **l != 0)
            .filter_map(|(symbol, &base_lots)| {
                let asset_id = *self.asset.get(symbol)?;
                let virtual_quote_lots = self
                    .entries
                    .get(symbol)
                    .filter(|(armed, _)| (*armed > 0) == (base_lots > 0) && *armed != 0)
                    .map(|&(armed, vq)| {
                        i64::try_from(i128::from(vq) * i128::from(base_lots) / i128::from(armed))
                            .unwrap_or(0)
                    });
                Some(Position {
                    asset_id,
                    base_lots,
                    virtual_quote_lots,
                })
            })
            .collect()
    }

    fn symbol(&self, asset_id: u64) -> String {
        self.markets
            .get(&asset_id)
            .map_or_else(|| format!("asset {asset_id}"), |(s, _)| s.clone())
    }

    fn act(&mut self, ctx: &Ctx<'_>, steps: Vec<Step>) -> Vec<Intent> {
        let mut out = Vec::new();
        for s in steps {
            match s {
                Step::Tripped { slot, .. } => {
                    self.read_slot = slot;
                    self.state = OrderState::Fired;
                    self.detail = self.guard.view(|a| self.symbol(a)).detail;
                    out.push(Intent::Step {
                        step: "tripped",
                        detail: self.detail.clone(),
                    });
                }
                Step::Close {
                    asset_id,
                    side,
                    base_lots,
                    client_order_id,
                    ..
                } => {
                    let symbol = self.symbol(asset_id);
                    let (tries, last) = self.tries.entry(symbol.clone()).or_insert((0, 0));
                    if base_lots < *last {
                        *tries = 0;
                    }
                    *last = base_lots;
                    if *tries >= GUARD_CLOSE_TRIES {
                        self.state = OrderState::Error;
                        self.detail = format!(
                            "{GUARD_CLOSE_TRIES} closes of {symbol} in a row didn't reduce it; the guard stopped"
                        );
                        out.retain(|i| !matches!(i, Intent::Tx(_)));
                        out.push(Intent::Step {
                            step: "error",
                            detail: self.detail.clone(),
                        });
                        return out;
                    }
                    *tries += 1;
                    let Some(&mark) = ctx.marks.get(&symbol) else {
                        continue;
                    };
                    out.push(Intent::Step {
                        step: "close",
                        detail: format!(
                            "{base_lots} {symbol} lots ({side:?}) reduce-only at mark {}",
                            ctx.price(&symbol, mark)
                        ),
                    });
                    out.push(Intent::Tx(Tx::Close {
                        symbol,
                        side,
                        base_lots,
                        mark,
                        client_order_id,
                    }));
                }
                Step::Done { .. } => {
                    self.state = OrderState::Done;
                    self.detail = "done: every position on the trader is closed".into();
                    out.push(Intent::Step {
                        step: "done",
                        detail: self.detail.clone(),
                    });
                }
            }
        }
        out
    }
}

impl Machine for GuardMachine {
    /// Every market's latest mark goes to the guard, not only the one that ticked, so a guard
    /// armed mid-stream measures from its first tick of any market.
    fn on_mark(&mut self, ctx: &Ctx<'_>, tick: &MarkTick, _: u64) -> Vec<Intent> {
        if self.guard.phase() != Phase::Watching || self.state.is_terminal() {
            return Vec::new();
        }
        let read = self.read(ctx);
        let mut steps = self.guard.on_positions(tick.slot, &read);
        if steps.is_empty() {
            let marks: Vec<(u64, u64)> = ctx
                .marks
                .iter()
                .filter_map(|(symbol, &m)| {
                    let asset_id = *self.asset.get(symbol)?;
                    let (_, tick_size) = self.markets.get(&asset_id)?;
                    Some((asset_id, m * tick_size))
                })
                .collect();
            if let Some(s) = marks
                .into_iter()
                .find_map(|(asset_id, qlpbl)| self.guard.on_mark(asset_id, tick.slot, qlpbl))
            {
                steps.push(s);
                steps.extend(self.guard.on_positions(tick.slot, &read));
            }
        }
        if steps.is_empty() {
            let pct = self.guard.pnl().map(|pnl| {
                i64::try_from((-i128::from(pnl)).max(0) * 100 / i128::from(self.max_loss))
                    .unwrap_or(i64::MAX)
            });
            if pct != self.shown_pct {
                self.shown_pct = pct;
                let detail = self.guard.view(|a| self.symbol(a)).detail;
                self.detail = match pct {
                    Some(p) => format!("{detail} ({p}% of the limit used)"),
                    None => detail,
                };
            }
        }
        self.act(ctx, steps)
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, _: &SimResult) -> Vec<Intent> {
        let Tx::Close { symbol, .. } = tx else {
            return Vec::new();
        };
        if self.state.is_terminal() {
            return Vec::new();
        }
        let Some(&asset_id) = self.asset.get(symbol) else {
            return Vec::new();
        };
        self.guard.close_settled(asset_id, self.read_slot + 1);
        self.read_slot += 1;
        let read = self.read(ctx);
        let steps = self.guard.on_positions(self.read_slot, &read);
        self.act(ctx, steps)
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}
