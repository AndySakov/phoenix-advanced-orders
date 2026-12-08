//! Breakeven: move a position's native stop to its entry price once the mark has moved the
//! trigger's share of the entry price in the position's favour. Once.
//!
//! Pure and in integer ticks. The trigger is a price move from entry, not a return on margin:
//! `trigger_bps` of 200 on a long entered at 100.00 fires at a mark of 102.00 or above, whatever
//! the leverage. The stop is never loosened: if the trader's live stop is already at or past
//! entry (above it for a long, below it for a short), it stays and nothing is placed. The mark
//! at the trigger is past entry by at least one tick, so the stop placed there can't fire at
//! once.

use serde::Serialize;

use crate::trailing::PositionSide;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ConfigError {
    /// The trigger is 0, or 10,000 bps or more (a short can't profit 100%).
    TriggerOutOfRange,
    ZeroEntry,
    /// A short's trigger rounds down to 0 ticks, which no mark reaches.
    TriggerAtZero,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TriggerOutOfRange => write!(f, "trigger_profit_pct must be over 0 and under 100"),
            Self::ZeroEntry => write!(f, "the position has no entry price"),
            Self::TriggerAtZero => {
                write!(f, "the trigger price rounds to zero")
            }
        }
    }
}

/// `trigger_profit_pct` as the API takes it, in whole basis points (2.0 % -> 200). Anything
/// that isn't a finite number over 0 and under 100 is refused.
pub fn pct_to_bps(pct: f64) -> Result<u32, ConfigError> {
    if !pct.is_finite() || pct <= 0.0 || pct >= 100.0 {
        return Err(ConfigError::TriggerOutOfRange);
    }
    let bps = (pct * 100.0).round();
    if bps < 1.0 {
        return Err(ConfigError::TriggerOutOfRange);
    }
    Ok(bps as u32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// The mark reached the trigger: place a native stop at `stop` (the entry), replacing the
    /// live one if there is one.
    Moved {
        slot: u64,
        mark: u64,
        stop: u64,
        replaces: Option<u64>,
    },
    /// The mark reached the trigger, but the live stop at `stop` is already at or past entry.
    KeptLive { slot: u64, mark: u64, stop: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakeven {
    side: PositionSide,
    entry: u64,
    trigger: u64,
    live: Option<u64>,
    done: bool,
}

impl Breakeven {
    /// Arms over a position entered at `entry` ticks with the trader's live stop at `live`.
    pub fn new(
        side: PositionSide,
        entry: u64,
        trigger_bps: u32,
        live: Option<u64>,
    ) -> Result<Self, ConfigError> {
        if trigger_bps == 0 || trigger_bps >= 10_000 {
            return Err(ConfigError::TriggerOutOfRange);
        }
        if entry == 0 {
            return Err(ConfigError::ZeroEntry);
        }
        let e = u128::from(entry);
        let trigger = match side {
            // ceil(entry * (10,000 + bps) / 10,000)
            PositionSide::Long => (e * u128::from(10_000 + trigger_bps)).div_ceil(10_000),
            // floor(entry * (10,000 - bps) / 10,000)
            PositionSide::Short => e * u128::from(10_000 - trigger_bps) / 10_000,
        };
        let trigger = u64::try_from(trigger).map_err(|_| ConfigError::TriggerOutOfRange)?;
        if trigger == 0 {
            return Err(ConfigError::TriggerAtZero);
        }
        Ok(Self {
            side,
            entry,
            trigger,
            live,
            done: false,
        })
    }

    pub fn entry(&self) -> u64 {
        self.entry
    }

    /// The mark, in ticks, at or past which the stop moves.
    pub fn trigger(&self) -> u64 {
        self.trigger
    }

    pub fn done(&self) -> bool {
        self.done
    }

    /// Takes the mark at `slot`. Returns a step the first time the mark reaches the trigger,
    /// and nothing before or after. A zero mark is a bad frame and is ignored.
    pub fn on_mark(&mut self, slot: u64, mark: u64) -> Option<Step> {
        if self.done || mark == 0 {
            return None;
        }
        let reached = match self.side {
            PositionSide::Long => mark >= self.trigger,
            PositionSide::Short => mark <= self.trigger,
        };
        if !reached {
            return None;
        }
        self.done = true;
        let kept = self.live.filter(|&live| match self.side {
            PositionSide::Long => live >= self.entry,
            PositionSide::Short => live <= self.entry,
        });
        Some(match kept {
            Some(stop) => Step::KeptLive { slot, mark, stop },
            None => Step::Moved {
                slot,
                mark,
                stop: self.entry,
                replaces: self.live,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_moves_its_stop_to_entry_at_the_trigger_once() {
        // 100.00 entry (10,000 ticks), +2%: trigger 10,200.
        let mut b = Breakeven::new(PositionSide::Long, 10_000, 200, Some(9_500)).unwrap();
        assert_eq!(b.trigger(), 10_200);
        assert_eq!(b.on_mark(1, 10_199), None);
        assert_eq!(
            b.on_mark(2, 10_200),
            Some(Step::Moved {
                slot: 2,
                mark: 10_200,
                stop: 10_000,
                replaces: Some(9_500)
            })
        );
        assert!(b.done());
        assert_eq!(b.on_mark(3, 10_500), None);
    }

    #[test]
    fn a_short_moves_its_stop_to_entry_when_the_mark_falls_far_enough() {
        // 56.07 entry, 1.5%: 5607 * 0.985 = 5522.895, floored to 5522.
        let mut b = Breakeven::new(PositionSide::Short, 5_607, 150, None).unwrap();
        assert_eq!(b.trigger(), 5_522);
        assert_eq!(b.on_mark(1, 5_523), None);
        assert_eq!(
            b.on_mark(2, 5_500),
            Some(Step::Moved {
                slot: 2,
                mark: 5_500,
                stop: 5_607,
                replaces: None
            })
        );
    }

    #[test]
    fn the_long_trigger_rounds_up_so_it_is_never_short_of_the_ask() {
        // 56.07 at 1.5%: 5607 * 1.015 = 5691.105, so 5692.
        let b = Breakeven::new(PositionSide::Long, 5_607, 150, None).unwrap();
        assert_eq!(b.trigger(), 5_692);
    }

    #[test]
    fn a_live_stop_already_past_entry_is_kept() {
        let mut long = Breakeven::new(PositionSide::Long, 10_000, 200, Some(10_050)).unwrap();
        assert_eq!(
            long.on_mark(7, 10_300),
            Some(Step::KeptLive {
                slot: 7,
                mark: 10_300,
                stop: 10_050
            })
        );
        let mut short = Breakeven::new(PositionSide::Short, 10_000, 200, Some(10_000)).unwrap();
        assert_eq!(
            short.on_mark(7, 9_800),
            Some(Step::KeptLive {
                slot: 7,
                mark: 9_800,
                stop: 10_000
            })
        );
    }

    #[test]
    fn a_zero_mark_and_an_adverse_move_do_nothing() {
        let mut b = Breakeven::new(PositionSide::Short, 10_000, 200, None).unwrap();
        assert_eq!(b.on_mark(1, 0), None);
        assert_eq!(b.on_mark(2, 12_000), None);
        assert!(!b.done());
    }

    #[test]
    fn bad_configs_are_refused() {
        assert_eq!(
            Breakeven::new(PositionSide::Long, 10_000, 0, None),
            Err(ConfigError::TriggerOutOfRange)
        );
        assert_eq!(
            Breakeven::new(PositionSide::Short, 10_000, 10_000, None),
            Err(ConfigError::TriggerOutOfRange)
        );
        assert_eq!(
            Breakeven::new(PositionSide::Long, 0, 200, None),
            Err(ConfigError::ZeroEntry)
        );
        // floor(1 * 0.9999) = 0: no mark can reach it.
        assert_eq!(
            Breakeven::new(PositionSide::Short, 1, 1, None),
            Err(ConfigError::TriggerAtZero)
        );
    }

    #[test]
    fn pct_converts_to_whole_bps() {
        assert_eq!(pct_to_bps(2.0), Ok(200));
        assert_eq!(pct_to_bps(0.25), Ok(25));
        assert_eq!(pct_to_bps(0.0), Err(ConfigError::TriggerOutOfRange));
        assert_eq!(pct_to_bps(100.0), Err(ConfigError::TriggerOutOfRange));
        assert_eq!(pct_to_bps(f64::NAN), Err(ConfigError::TriggerOutOfRange));
        assert_eq!(pct_to_bps(0.001), Err(ConfigError::TriggerOutOfRange));
    }
}
