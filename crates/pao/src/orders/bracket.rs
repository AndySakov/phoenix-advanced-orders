//! Bracket: a trailing stop and a fixed take-profit on one position, as a single native
//! Phoenix position conditional order with both legs.
//!
//! A Phoenix position conditional order holds a less-than and a greater-than trigger leg on
//! one market, sized together. For a long the less-than leg is the stop and the greater-than
//! leg the take-profit; a short is the mirror. The engine ratchets the stop leg like
//! [`TrailingStop`] does, re-placing both legs in one Flight-wrapped transaction (cancel the
//! order, place it again), so the take-profit rides along unchanged. Phoenix's keeper fires
//! whichever leg the mark reaches first. Then [`Backstop`] closes what the keeper left, and
//! once the position is flat the engine cancels the order, so the other leg can't fire on a
//! later position.
//!
//! Pure and in integer ticks. The stop always sits strictly between zero and the take-profit:
//! it trails the high-water mark, which is below the take-profit for a long (a mark at or past
//! it ends the bracket), above it for a short.

use serde::Serialize;

use crate::trailing::{self, Backstop, ConfigError as TrailError, PositionSide, TrailConfig};
use crate::trailing::{Phase, TrailingStop};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BracketConfig {
    pub trail: TrailConfig,
    /// The take-profit trigger, in ticks: above the arming mark for a long, below for a short.
    pub take_profit: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Trail(TrailError),
    /// The take-profit is at or through the arming mark, so it would fire at once.
    TakeProfitThroughMark,
}

impl From<TrailError> for ConfigError {
    fn from(e: TrailError) -> Self {
        Self::Trail(e)
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Trail(e) => write!(f, "trail: {e:?}"),
            Self::TakeProfitThroughMark => {
                write!(f, "the take-profit is at or through the mark")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// What a mark or a position read did to the bracket. `Armed`, `Ratcheted`, `Backstop` and
/// `CancelLegs` each need a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// The first mark: replace the trader's live stop (if any) with one conditional order
    /// holding the stop leg at `stop` and the take-profit leg at `take_profit`. `stop` is the
    /// trader's own stop when that is at least as tight as the trail's (it never loosens).
    Armed {
        slot: u64,
        mark: u64,
        stop: u64,
        take_profit: u64,
    },
    /// A better high-water mark.
    NewHigh { slot: u64, high: u64 },
    /// Re-place the order with its stop leg moved from `from` to `to` and the take-profit
    /// unchanged (cancel + place, one transaction).
    Ratcheted {
        slot: u64,
        from: u64,
        to: u64,
        take_profit: u64,
    },
    /// The stop would improve by `wanted`, but the last ratchet was too recent.
    RateLimited { slot: u64, wanted: u64 },
    /// The mark reached the stop leg: Phoenix's keeper fires it.
    StopCrossed { slot: u64, mark: u64, stop: u64 },
    /// The mark reached the take-profit leg: Phoenix's keeper fires it.
    TakeProfitReached {
        slot: u64,
        mark: u64,
        take_profit: u64,
    },
    /// The stop the trail wants is already at or through the mark: exit with a reduce-only
    /// IOC instead of placing it.
    Breached { slot: u64, mark: u64, stop: u64 },
    /// The position is still open past the backstop threshold: close `base_lots` with a
    /// reduce-only IOC.
    Backstop { slot: u64, base_lots: u64 },
    /// The position is flat: cancel the order, both legs, if Phoenix left either active.
    CancelLegs { slot: u64 },
    /// Nothing left to do. Terminal.
    Closed { slot: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bracket {
    side: PositionSide,
    take_profit: u64,
    trailing: TrailingStop,
    backstop_slots: u64,
    backstop: Option<Backstop>,
    done: bool,
}

impl Bracket {
    /// Arms at the first mark over the trader's live stop at `live` ticks, if they have one.
    pub fn arm(
        config: BracketConfig,
        slot: u64,
        mark: u64,
        live: Option<u64>,
        backstop_slots: u64,
    ) -> Result<(Self, Step), ConfigError> {
        let side = config.trail.side;
        let tp_ok = match side {
            PositionSide::Long => config.take_profit > mark,
            PositionSide::Short => config.take_profit < mark,
        };
        let (trailing, step) = match live {
            Some(live) => TrailingStop::arm_over(config.trail, slot, mark, live)?,
            None => TrailingStop::arm(config.trail, slot, mark)?,
        };
        if !tp_ok {
            return Err(ConfigError::TakeProfitThroughMark);
        }
        let stop = match step {
            trailing::Step::Armed { stop, .. } | trailing::Step::KeptLive { stop, .. } => stop,
            other => unreachable!("arm returns Armed or KeptLive, not {other:?}"),
        };
        let bracket = Self {
            side,
            take_profit: config.take_profit,
            trailing,
            backstop_slots,
            backstop: None,
            done: false,
        };
        Ok((
            bracket,
            Step::Armed {
                slot,
                mark,
                stop,
                take_profit: config.take_profit,
            },
        ))
    }

    /// The live stop leg's trigger, in ticks.
    pub fn stop(&self) -> u64 {
        self.trailing.stop()
    }

    pub fn take_profit(&self) -> u64 {
        self.take_profit
    }

    pub fn side(&self) -> PositionSide {
        self.side
    }

    /// Whether a leg has fired (or the trail was breached), so marks no longer matter.
    pub fn exiting(&self) -> bool {
        self.backstop.is_some()
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Takes the mark at `slot` and returns what changed, in order. A zero mark is ignored.
    pub fn on_mark(&mut self, slot: u64, mark: u64) -> Vec<Step> {
        if self.exiting() || self.done || mark == 0 {
            return Vec::new();
        }
        let through_tp = match self.side {
            PositionSide::Long => mark >= self.take_profit,
            PositionSide::Short => mark <= self.take_profit,
        };
        if through_tp {
            self.backstop = Some(Backstop::new(self.side, slot, self.backstop_slots));
            return vec![Step::TakeProfitReached {
                slot,
                mark,
                take_profit: self.take_profit,
            }];
        }
        let steps: Vec<Step> = self
            .trailing
            .on_mark(slot, mark)
            .into_iter()
            .map(|s| match s {
                trailing::Step::NewHigh { slot, high } => Step::NewHigh { slot, high },
                trailing::Step::Ratcheted { slot, from, to } => Step::Ratcheted {
                    slot,
                    from,
                    to,
                    take_profit: self.take_profit,
                },
                trailing::Step::RateLimited { slot, wanted } => Step::RateLimited { slot, wanted },
                trailing::Step::Crossed { slot, mark, stop } => {
                    Step::StopCrossed { slot, mark, stop }
                }
                trailing::Step::Breached { slot, mark, stop } => {
                    Step::Breached { slot, mark, stop }
                }
                other => unreachable!("on_mark doesn't return {other:?}"),
            })
            .collect();
        if self.trailing.phase() == Phase::Crossed {
            self.backstop = Some(Backstop::new(self.side, slot, self.backstop_slots));
        }
        steps
    }

    /// Takes the position read at `slot`, in signed base lots, once a leg has fired.
    pub fn on_position(&mut self, slot: u64, base_lots: i64) -> Vec<Step> {
        let Some(backstop) = self.backstop.as_mut().filter(|_| !self.done) else {
            return Vec::new();
        };
        match backstop.on_position(slot, base_lots) {
            Some(trailing::Step::Backstop { slot, base_lots }) => {
                vec![Step::Backstop { slot, base_lots }]
            }
            Some(trailing::Step::Closed { slot }) => {
                self.done = true;
                vec![Step::CancelLegs { slot }, Step::Closed { slot }]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trailing::Trail;

    fn long(take_profit: u64) -> BracketConfig {
        BracketConfig {
            trail: TrailConfig {
                side: PositionSide::Long,
                trail: Trail::Bps(100),
                min_step: 1,
                min_interval_slots: 0,
            },
            take_profit,
        }
    }

    fn short(take_profit: u64) -> BracketConfig {
        let mut c = long(take_profit);
        c.trail.side = PositionSide::Short;
        c
    }

    #[test]
    fn a_long_arms_with_the_stop_below_and_the_take_profit_above() {
        // 1% below 5,600 is 5,544.
        let (b, step) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        assert_eq!(
            step,
            Step::Armed {
                slot: 10,
                mark: 5_600,
                stop: 5_544,
                take_profit: 5_800
            }
        );
        assert_eq!((b.stop(), b.take_profit()), (5_544, 5_800));
    }

    #[test]
    fn a_short_arms_with_the_stop_above_and_the_take_profit_below() {
        // 1% above 5,600 is 5,656.
        let (_, step) = Bracket::arm(short(5_400), 10, 5_600, None, 20).unwrap();
        assert_eq!(
            step,
            Step::Armed {
                slot: 10,
                mark: 5_600,
                stop: 5_656,
                take_profit: 5_400
            }
        );
    }

    #[test]
    fn a_take_profit_at_or_through_the_mark_is_refused() {
        assert_eq!(
            Bracket::arm(long(5_600), 10, 5_600, None, 20),
            Err(ConfigError::TakeProfitThroughMark)
        );
        assert_eq!(
            Bracket::arm(long(5_500), 10, 5_600, None, 20),
            Err(ConfigError::TakeProfitThroughMark)
        );
        assert_eq!(
            Bracket::arm(short(5_700), 10, 5_600, None, 20),
            Err(ConfigError::TakeProfitThroughMark)
        );
    }

    #[test]
    fn a_bad_trail_is_refused_before_the_take_profit_is_checked() {
        let mut c = long(5_500);
        c.trail.trail = Trail::Bps(0);
        assert_eq!(
            Bracket::arm(c, 10, 5_600, None, 20),
            Err(ConfigError::Trail(TrailError::TrailOutOfRange))
        );
    }

    #[test]
    fn a_tighter_live_stop_is_kept_as_the_stop_leg() {
        let (b, step) = Bracket::arm(long(5_800), 10, 5_600, Some(5_580), 20).unwrap();
        assert_eq!(
            step,
            Step::Armed {
                slot: 10,
                mark: 5_600,
                stop: 5_580,
                take_profit: 5_800
            }
        );
        assert_eq!(b.stop(), 5_580);
    }

    #[test]
    fn a_looser_live_stop_is_replaced_by_the_trail() {
        let (b, _) = Bracket::arm(long(5_800), 10, 5_600, Some(5_000), 20).unwrap();
        assert_eq!(b.stop(), 5_544);
    }

    #[test]
    fn a_ratchet_moves_the_stop_and_carries_the_take_profit() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        // 1% below 5,700 is 5,643.
        assert_eq!(
            b.on_mark(11, 5_700),
            vec![
                Step::NewHigh {
                    slot: 11,
                    high: 5_700
                },
                Step::Ratcheted {
                    slot: 11,
                    from: 5_544,
                    to: 5_643,
                    take_profit: 5_800
                }
            ]
        );
    }

    #[test]
    fn the_take_profit_fires_once_and_marks_after_it_do_nothing() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        assert_eq!(
            b.on_mark(12, 5_800),
            vec![Step::TakeProfitReached {
                slot: 12,
                mark: 5_800,
                take_profit: 5_800
            }]
        );
        assert!(b.exiting());
        assert_eq!(b.on_mark(13, 5_000), vec![]);
        assert_eq!(b.on_mark(14, 6_000), vec![]);
    }

    #[test]
    fn a_short_takes_profit_at_or_below_its_level() {
        let (mut b, _) = Bracket::arm(short(5_400), 10, 5_600, None, 20).unwrap();
        assert_eq!(b.on_mark(11, 5_401).len(), 2); // new low and a ratchet
        assert_eq!(
            b.on_mark(12, 5_399),
            vec![Step::TakeProfitReached {
                slot: 12,
                mark: 5_399,
                take_profit: 5_400
            }]
        );
    }

    #[test]
    fn the_stop_crossing_ends_the_bracket_and_the_take_profit_no_longer_fires() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        assert_eq!(
            b.on_mark(11, 5_544),
            vec![Step::StopCrossed {
                slot: 11,
                mark: 5_544,
                stop: 5_544
            }]
        );
        assert!(b.exiting());
        assert_eq!(b.on_mark(12, 5_900), vec![]);
    }

    #[test]
    fn the_stop_never_reaches_the_take_profit() {
        // A 1-tick trail: the highest mark short of the take-profit leaves the stop below it.
        let mut c = long(5_800);
        c.trail.trail = Trail::Ticks(1);
        let (mut b, _) = Bracket::arm(c, 10, 5_600, None, 20).unwrap();
        b.on_mark(11, 5_799);
        assert_eq!(b.stop(), 5_798);
        assert!(b.stop() < b.take_profit());
        assert_eq!(b.on_mark(12, 5_800)[0].clone(), {
            Step::TakeProfitReached {
                slot: 12,
                mark: 5_800,
                take_profit: 5_800,
            }
        });
    }

    #[test]
    fn after_a_leg_fires_the_backstop_closes_the_rest_then_cancels_the_legs() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        b.on_mark(100, 5_800);
        // Before the backstop is due, an open position is left to the keeper.
        assert_eq!(b.on_position(110, 482), vec![]);
        assert_eq!(
            b.on_position(120, 482),
            vec![Step::Backstop {
                slot: 120,
                base_lots: 482
            }]
        );
        assert_eq!(
            b.on_position(125, 0),
            vec![Step::CancelLegs { slot: 125 }, Step::Closed { slot: 125 }]
        );
        assert!(b.is_done());
        assert_eq!(b.on_position(130, 0), vec![]);
    }

    #[test]
    fn a_keeper_fill_before_the_backstop_goes_straight_to_cancel() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        b.on_mark(100, 5_500);
        assert_eq!(
            b.on_position(105, 0),
            vec![Step::CancelLegs { slot: 105 }, Step::Closed { slot: 105 }]
        );
    }

    #[test]
    fn position_reads_before_a_leg_fires_do_nothing() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        assert_eq!(b.on_position(50, 0), vec![]);
        assert!(!b.is_done());
    }

    #[test]
    fn a_zero_mark_is_ignored() {
        let (mut b, _) = Bracket::arm(long(5_800), 10, 5_600, None, 20).unwrap();
        assert_eq!(b.on_mark(11, 0), vec![]);
        assert!(!b.exiting());
    }

    #[test]
    fn steps_serialize_with_a_step_tag() {
        let json = serde_json::to_value(Step::Ratcheted {
            slot: 1,
            from: 2,
            to: 3,
            take_profit: 4,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({"step": "ratcheted", "slot": 1, "from": 2, "to": 3, "take_profit": 4})
        );
    }
}
