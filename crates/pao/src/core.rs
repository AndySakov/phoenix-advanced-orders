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
    /// The trader's live native stop, in ticks, if the trail replaces one: arming never
    /// loosens it.
    pub live_stop: Option<u64>,
}

/// A trailing-stop step, in mark order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEntry {
    pub id: String,
    pub step: crate::trailing::Step,
}

/// A cross-market firing, with the target market's last mark (ticks). A firing before the
/// target's first mark is held until that mark arrives.
#[derive(Clone, Debug, PartialEq)]
pub struct CrossFiring {
    pub id: String,
    pub step: crate::cross::Step,
    pub target_mark: u64,
}

/// What one mark did, across every order the engine runs.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineStep {
    Trail(TimelineEntry),
    Cross(CrossFiring),
}

/// An order the engine refuses before it sees a mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Trail {
        id: String,
        error: crate::trailing::ConfigError,
    },
    Cross(crate::cross::ConfigError),
}

type AssetIdOf<'a> = Box<dyn Fn(&str) -> Option<u32> + 'a>;
type TicksOf<'a> = Box<dyn Fn(&str, f64) -> Option<u64> + 'a>;

/// The engine's mark-driven half: trailing stops and cross-market orders, fed one mark at a
/// time. Repeated frames (same slot and slot index) are skipped. Position reads and
/// transactions are the caller's; the cross-market book is exposed for them.
pub struct Engine<'a> {
    specs: Vec<TrailingSpec>,
    stops: Vec<Option<crate::trailing::TrailingStop>>,
    pub cross: crate::cross::CrossMarket,
    /// Firings waiting for their target market's first mark.
    held: Vec<(String, crate::cross::Step)>,
    last: BTreeMap<String, (u64, u32)>,
    marks: BTreeMap<String, u64>,
    asset_id: AssetIdOf<'a>,
    to_ticks: TicksOf<'a>,
}

impl<'a> Engine<'a> {
    /// `asset_id` maps a symbol to its market; `to_ticks` converts a symbol's mark to ticks.
    pub fn new(
        specs: &[TrailingSpec],
        orders: &[crate::cross::CrossOrder],
        asset_id: impl Fn(&str) -> Option<u32> + 'a,
        to_ticks: impl Fn(&str, f64) -> Option<u64> + 'a,
    ) -> Result<Self, ConfigError> {
        for spec in specs {
            spec.config.check().map_err(|error| ConfigError::Trail {
                id: spec.id.clone(),
                error,
            })?;
        }
        let mut cross = crate::cross::CrossMarket::default();
        for order in orders {
            cross.arm(order.clone()).map_err(ConfigError::Cross)?;
        }
        Ok(Self {
            specs: specs.to_vec(),
            stops: vec![None; specs.len()],
            cross,
            held: Vec::new(),
            last: BTreeMap::new(),
            marks: BTreeMap::new(),
            asset_id: Box::new(asset_id),
            to_ticks: Box::new(to_ticks),
        })
    }

    /// The last mark of `symbol`, in ticks.
    pub fn mark(&self, symbol: &str) -> Option<u64> {
        self.marks.get(symbol).copied()
    }

    /// The trailing stop `id`, once armed.
    pub fn trailing(&self, id: &str) -> Option<&crate::trailing::TrailingStop> {
        let i = self.specs.iter().position(|s| s.id == id)?;
        self.stops[i].as_ref()
    }

    /// Takes one mark and returns what it did, trailing stops first, in spec order. A frame
    /// whose price isn't at least one tick (`to_ticks` gives `None` or 0) is dropped before
    /// anything sees it.
    pub fn on_tick(&mut self, tick: &MarkTick) -> Vec<EngineStep> {
        use crate::trailing::TrailingStop;
        let Some(mark) = (self.to_ticks)(&tick.symbol, tick.mark_price).filter(|&m| m > 0) else {
            return Vec::new();
        };
        let at = (tick.slot, tick.slot_index);
        if self.last.get(&tick.symbol).is_some_and(|prev| at <= *prev) {
            return Vec::new();
        }
        self.last.insert(tick.symbol.clone(), at);
        let mut out = Vec::new();
        self.marks.insert(tick.symbol.clone(), mark);
        for (spec, stop) in self.specs.iter().zip(self.stops.iter_mut()) {
            if spec.symbol != tick.symbol {
                continue;
            }
            let steps = match stop {
                Some(s) => s.on_mark(tick.slot, mark),
                None => match spec.live_stop.map_or_else(
                    || TrailingStop::arm(spec.config, tick.slot, mark),
                    |live| TrailingStop::arm_over(spec.config, tick.slot, mark, live),
                ) {
                    Ok((s, step)) => {
                        *stop = Some(s);
                        vec![step]
                    }
                    Err(_) => continue,
                },
            };
            out.extend(steps.into_iter().map(|step| {
                EngineStep::Trail(TimelineEntry {
                    id: spec.id.clone(),
                    step,
                })
            }));
        }
        let Some(id) = (self.asset_id)(&tick.symbol) else {
            return out;
        };
        let fired = self.cross.on_mark(id, tick.slot, tick.mark_price);
        for (order_id, step) in std::mem::take(&mut self.held).into_iter().chain(fired) {
            let target = self.cross.order(&order_id).expect("armed").target;
            let target_mark = self
                .marks
                .iter()
                .find(|(s, _)| (self.asset_id)(s) == Some(target))
                .map(|(_, m)| *m);
            match target_mark {
                Some(target_mark) => out.push(EngineStep::Cross(CrossFiring {
                    id: order_id,
                    step,
                    target_mark,
                })),
                None => self.held.push((order_id, step)),
            }
        }
        out
    }
}

/// Runs `specs` over the marks until the source ends. `to_ticks` converts a symbol's mark to
/// ticks. Repeated frames (same slot and slot index) are skipped.
pub async fn run_trailing(
    events: &mut dyn EventSource<Event = MarkTick>,
    specs: &[TrailingSpec],
    to_ticks: impl Fn(&str, f64) -> Option<u64>,
) -> Result<Vec<TimelineEntry>, ConfigError> {
    let mut engine = Engine::new(specs, &[], |_| None, to_ticks)?;
    let mut timeline = Vec::new();
    while let Some(tick) = events.next().await {
        for step in engine.on_tick(&tick) {
            if let EngineStep::Trail(entry) = step {
                timeline.push(entry);
            }
        }
    }
    Ok(timeline)
}

/// Arms `orders` and runs them over the marks until the source ends. `asset_id` maps a
/// symbol to its market; `to_ticks` converts a symbol's mark to ticks. Position reads and
/// transactions are the caller's: this returns each firing.
pub async fn run_cross(
    events: &mut dyn EventSource<Event = MarkTick>,
    orders: &[crate::cross::CrossOrder],
    asset_id: impl Fn(&str) -> Option<u32>,
    to_ticks: impl Fn(&str, f64) -> Option<u64>,
) -> Result<Vec<CrossFiring>, ConfigError> {
    let mut engine = Engine::new(&[], orders, asset_id, to_ticks)?;
    let mut firings = Vec::new();
    while let Some(tick) = events.next().await {
        for step in engine.on_tick(&tick) {
            if let EngineStep::Cross(firing) = step {
                firings.push(firing);
            }
        }
    }
    Ok(firings)
}
