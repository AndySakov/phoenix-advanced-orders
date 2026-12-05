//! The engine core: one task reading marks through det, so a recording replays to the same
//! output.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use det::EventSource;

use crate::mark::MarkTick;

/// Per-market summary of a mark stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkSummary {
    pub ticks: u64,
    /// Ticks with a new (slot, slot index): the server repeats the last mark about every 50ms.
    pub updates: u64,
    pub last_at: (u64, u32),
    pub first_slot: u64,
    pub last_slot: u64,
    pub first: f64,
    pub last: f64,
    pub low: f64,
    pub high: f64,
}

/// Reads marks until the source ends (or `limit` ticks), and summarises each market.
pub async fn summarise_marks(
    events: &mut dyn EventSource<Event = MarkTick>,
    limit: Option<u64>,
) -> BTreeMap<String, MarkSummary> {
    let mut out: BTreeMap<String, MarkSummary> = BTreeMap::new();
    let mut seen = 0;
    while limit.is_none_or(|l| seen < l) {
        let Some(tick) = events.next().await else {
            break;
        };
        seen += 1;
        let s = out.entry(tick.symbol.clone()).or_default();
        if s.ticks == 0 {
            s.first_slot = tick.slot;
            s.first = tick.mark_price;
            s.low = tick.mark_price;
            s.high = tick.mark_price;
        }
        s.ticks += 1;
        if (tick.slot, tick.slot_index) != s.last_at {
            s.updates += 1;
            s.last_at = (tick.slot, tick.slot_index);
        }
        s.last_slot = tick.slot;
        s.last = tick.mark_price;
        s.low = s.low.min(tick.mark_price);
        s.high = s.high.max(tick.mark_price);
    }
    out
}

pub fn render_summary(summary: &BTreeMap<String, MarkSummary>) -> String {
    let mut out = String::new();
    for (symbol, s) in summary {
        writeln!(
            out,
            "{symbol}: {} ticks, {} updates, slots {}..{}, first {} last {} low {} high {}",
            s.ticks, s.updates, s.first_slot, s.last_slot, s.first, s.last, s.low, s.high
        )
        .unwrap();
    }
    out
}

/// One trailing stop for the core to run: armed on the first mark of `symbol`.
#[derive(Clone, Debug, PartialEq)]
pub struct TrailingSpec {
    pub id: String,
    pub symbol: String,
    pub config: crate::trailing::TrailConfig,
}

/// A trailing-stop step, in mark order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEntry {
    pub id: String,
    pub step: crate::trailing::Step,
}

/// Runs `specs` over the marks until the source ends. `to_ticks` converts a symbol's mark to
/// ticks. Repeated frames (same slot and slot index) are skipped.
pub async fn run_trailing(
    events: &mut dyn EventSource<Event = MarkTick>,
    specs: &[TrailingSpec],
    to_ticks: impl Fn(&str, f64) -> Option<u64>,
) -> Vec<TimelineEntry> {
    use crate::trailing::TrailingStop;
    let mut stops: Vec<Option<TrailingStop>> = vec![None; specs.len()];
    let mut last: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    let mut timeline = Vec::new();
    while let Some(tick) = events.next().await {
        let at = (tick.slot, tick.slot_index);
        if last.get(&tick.symbol).is_some_and(|prev| at <= *prev) {
            continue;
        }
        last.insert(tick.symbol.clone(), at);
        let Some(mark) = to_ticks(&tick.symbol, tick.mark_price) else {
            continue;
        };
        for (spec, stop) in specs.iter().zip(stops.iter_mut()) {
            if spec.symbol != tick.symbol {
                continue;
            }
            let steps = match stop {
                Some(s) => s.on_mark(tick.slot, mark),
                None => match TrailingStop::arm(spec.config, tick.slot, mark) {
                    Ok((s, step)) => {
                        *stop = Some(s);
                        vec![step]
                    }
                    Err(_) => continue,
                },
            };
            timeline.extend(steps.into_iter().map(|step| TimelineEntry {
                id: spec.id.clone(),
                step,
            }));
        }
    }
    timeline
}

/// A cross-market firing from [`run_cross`], with the target market's last mark (ticks)
/// before it, if one had arrived.
#[derive(Clone, Debug, PartialEq)]
pub struct CrossFiring {
    pub id: String,
    pub step: crate::cross::Step,
    pub target_mark: Option<u64>,
}

/// Arms `orders` and runs them over the marks until the source ends. `asset_id` maps a
/// symbol to its market; `to_ticks` converts a symbol's mark to ticks. Repeated frames are
/// skipped. Position reads and transactions are the caller's: this returns each firing.
pub async fn run_cross(
    events: &mut dyn EventSource<Event = MarkTick>,
    orders: &[crate::cross::CrossOrder],
    asset_id: impl Fn(&str) -> Option<u32>,
    to_ticks: impl Fn(&str, f64) -> Option<u64>,
) -> Result<Vec<CrossFiring>, crate::cross::ConfigError> {
    let mut market = crate::cross::CrossMarket::default();
    for order in orders {
        market.arm(order.clone())?;
    }
    let mut last: BTreeMap<String, (u64, u32)> = BTreeMap::new();
    let mut marks: BTreeMap<u32, u64> = BTreeMap::new();
    let mut firings = Vec::new();
    while let Some(tick) = events.next().await {
        let at = (tick.slot, tick.slot_index);
        if last.get(&tick.symbol).is_some_and(|prev| at <= *prev) {
            continue;
        }
        last.insert(tick.symbol.clone(), at);
        let Some(id) = asset_id(&tick.symbol) else {
            continue;
        };
        if let Some(ticks) = to_ticks(&tick.symbol, tick.mark_price) {
            marks.insert(id, ticks);
        }
        for (order_id, step) in market.on_mark(id, tick.slot, tick.mark_price) {
            let target = market.order(&order_id).expect("armed").target;
            firings.push(CrossFiring {
                id: order_id,
                step,
                target_mark: marks.get(&target).copied(),
            });
        }
    }
    Ok(firings)
}
