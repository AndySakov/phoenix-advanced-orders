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
