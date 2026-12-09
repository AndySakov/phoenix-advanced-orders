//! Trailing stop: a native Phoenix position stop that the engine ratchets behind the mark.
//!
//! Pure and in integer ticks. The high-water mark is the best mark since arming (highest for
//! a long, lowest for a short). The stop sits `trail` behind it, rounded away from the mark so
//! it is never tighter than asked. A new stop is placed only when it beats the live one by at
//! least `min_step` ticks, and at most once per `min_interval_slots`. A stop never loosens.
//! Once the mark crosses the live stop, Phoenix's keeper fires it; the trailing stop reports
//! the crossing and does nothing more. [`Backstop`] then watches the position and closes what
//! the keeper left.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionSide {
    Long,
    Short,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trail {
    /// A fraction of the high-water mark, in basis points (1..10,000).
    Bps(u32),
    Ticks(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrailConfig {
    pub side: PositionSide,
    pub trail: Trail,
    /// The least improvement, in ticks, worth a ratchet transaction. At least 1.
    pub min_step: u64,
    /// The fewest slots between two ratchets.
    pub min_interval_slots: u64,
}

impl TrailConfig {
    /// What [`TrailingStop::arm`] checks before it sees a mark: a trail between 1 and 9,999
    /// bps or at least 1 tick, and a minimum step of at least 1.
    pub fn check(self) -> Result<(), ConfigError> {
        match self.trail {
            Trail::Bps(bps) if bps == 0 || bps >= 10_000 => Err(ConfigError::TrailOutOfRange),
            Trail::Ticks(0) => Err(ConfigError::TrailOutOfRange),
            _ if self.min_step == 0 => Err(ConfigError::ZeroMinStep),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Armed,
    /// The mark crossed the live stop, or the trail was breached. Terminal.
    Crossed,
}

/// What a mark did to the trailing stop. `Armed` and `Ratcheted` each need a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The first mark: place the native stop at `stop`.
    Armed { slot: u64, mark: u64, stop: u64 },
    /// The first mark, but the trader's live stop at `stop` is already at least as tight as
    /// the trail's: it stays (nothing to place) and the trail ratchets from it.
    KeptLive { slot: u64, mark: u64, stop: u64 },
    /// A better high-water mark.
    NewHigh { slot: u64, high: u64 },
    /// Replace the native stop at `from` with one at `to` (cancel + place).
    Ratcheted { slot: u64, from: u64, to: u64 },
    /// The stop would improve by `wanted`, but the last ratchet was too recent.
    RateLimited { slot: u64, wanted: u64 },
    /// The mark reached the live stop: Phoenix's keeper fires it.
    Crossed { slot: u64, mark: u64, stop: u64 },
    /// The stop the trail wants is already at or through the mark, so placing it would fire
    /// at once: the engine exits with a reduce-only IOC instead.
    Breached { slot: u64, mark: u64, stop: u64 },
    /// The position is still open past the backstop threshold: close `base_lots` with a
    /// reduce-only IOC.
    Backstop { slot: u64, base_lots: u64 },
    /// The position is flat (or on the other side, which isn't ours to close). Terminal.
    Closed { slot: u64 },
}

/// Slots to wait after a crossing for Phoenix's keeper before the engine closes the
/// position itself: about 4.3 seconds at the 215 ms slots measured on 2026-12-05 (2,786 slots
/// in 598.5 s), about 5 s live.
pub const DEFAULT_BACKSTOP_SLOTS: u64 = 20;

/// Closes what the keeper hasn't, once a stop has crossed or been breached. Fed fresh
/// position reads, it sizes each close to what is left, so a keeper fill that lands first
/// shrinks or cancels it; the close is reduce-only, so one landing at the same time can't
/// flip the position. A close that doesn't fill is retried every `after_slots`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backstop {
    side: PositionSide,
    after_slots: u64,
    due: u64,
    closed: bool,
}

impl Backstop {
    /// Armed by the `Crossed` or `Breached` step at `slot`.
    pub fn new(side: PositionSide, slot: u64, after_slots: u64) -> Self {
        Self {
            side,
            after_slots,
            due: slot.saturating_add(after_slots),
            closed: false,
        }
    }

    /// Takes the position read at `slot`, in signed base lots.
    pub fn on_position(&mut self, slot: u64, base_lots: i64) -> Option<Step> {
        if self.closed {
            return None;
        }
        let open = match self.side {
            PositionSide::Long => base_lots.max(0).unsigned_abs(),
            PositionSide::Short => base_lots.min(0).unsigned_abs(),
        };
        if open == 0 {
            self.closed = true;
            return Some(Step::Closed { slot });
        }
        if slot < self.due {
            return None;
        }
        self.due = slot.saturating_add(self.after_slots);
        Some(Step::Backstop {
            slot,
            base_lots: open,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrailingStop {
    config: TrailConfig,
    phase: Phase,
    high: u64,
    stop: u64,
    last_ratchet_slot: u64,
    /// Whether the last mark was rate limited, so a run of limited marks reports once.
    limited: bool,
    /// Ratchets in a row the network failed to send: each doubles the wait before the next.
    failures: u32,
}

/// The most doublings of the ratchet interval after failed sends.
pub(crate) const MAX_BACKOFF: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    TrailOutOfRange,
    ZeroMinStep,
    /// The first stop would be at or past zero.
    StopUnderflow,
    /// The first mark was 0 ticks: a price under one tick, not a mark.
    ZeroMark,
}

impl TrailingStop {
    /// Arms at the first mark, `mark` ticks at `slot`, and returns the stop to place.
    pub fn arm(config: TrailConfig, slot: u64, mark: u64) -> Result<(Self, Step), ConfigError> {
        if mark == 0 {
            return Err(ConfigError::ZeroMark);
        }
        config.check()?;
        let stop = stop_for(config, mark).ok_or(ConfigError::StopUnderflow)?;
        let trailing = Self {
            config,
            phase: Phase::Armed,
            high: mark,
            stop,
            last_ratchet_slot: slot,
            limited: false,
            failures: 0,
        };
        Ok((trailing, Step::Armed { slot, mark, stop }))
    }

    /// [`TrailingStop::arm`] over the trader's live stop at `live` ticks, which it never
    /// loosens: if `live` is at least as tight as the trail's first stop, the trail starts
    /// from it.
    pub fn arm_over(
        config: TrailConfig,
        slot: u64,
        mark: u64,
        live: u64,
    ) -> Result<(Self, Step), ConfigError> {
        let (mut trailing, step) = Self::arm(config, slot, mark)?;
        let tighter = match config.side {
            PositionSide::Long => live >= trailing.stop,
            PositionSide::Short => live <= trailing.stop,
        };
        if !tighter {
            return Ok((trailing, step));
        }
        trailing.stop = live;
        Ok((
            trailing,
            Step::KeptLive {
                slot,
                mark,
                stop: live,
            },
        ))
    }

    /// The last stop wasn't sent because the network failed: the stop on chain is still
    /// `on_chain` (`None`: none), so the next allowed mark places the trail's stop again,
    /// after a wait that doubles with each failure in a row.
    pub fn unsent(&mut self, on_chain: Option<u64>) {
        self.stop = on_chain.unwrap_or(match self.config.side {
            PositionSide::Long => 0,
            PositionSide::Short => u64::MAX,
        });
        self.failures = (self.failures + 1).min(MAX_BACKOFF);
        self.limited = false;
    }

    /// The last stop was placed: the ratchet interval is back to the configured one.
    pub fn placed(&mut self) {
        self.failures = 0;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn high(&self) -> u64 {
        self.high
    }

    /// The live native stop's trigger, in ticks.
    pub fn stop(&self) -> u64 {
        self.stop
    }

    /// Takes the mark at `slot` and returns what changed, in order.
    /// A zero mark is ignored: a price under one tick (which `price_to_ticks` gives as 0) is a
    /// bad frame, not a crossing.
    pub fn on_mark(&mut self, slot: u64, mark: u64) -> Vec<Step> {
        let mut steps = Vec::new();
        if self.phase == Phase::Crossed || mark == 0 {
            return steps;
        }
        let long = self.config.side == PositionSide::Long;
        if (long && mark <= self.stop) || (!long && mark >= self.stop) {
            self.phase = Phase::Crossed;
            steps.push(Step::Crossed {
                slot,
                mark,
                stop: self.stop,
            });
            return steps;
        }
        if (long && mark > self.high) || (!long && mark < self.high) {
            self.high = mark;
            steps.push(Step::NewHigh { slot, high: mark });
        }
        let Some(wanted) = stop_for(self.config, self.high) else {
            return steps;
        };
        let gain = if long {
            wanted.saturating_sub(self.stop)
        } else {
            self.stop.saturating_sub(wanted)
        };
        if gain < self.config.min_step {
            self.limited = false;
            return steps;
        }
        let interval = match self.failures {
            0 => self.config.min_interval_slots,
            n => self.config.min_interval_slots.max(1) << n,
        };
        if slot.saturating_sub(self.last_ratchet_slot) < interval {
            if !self.limited {
                steps.push(Step::RateLimited { slot, wanted });
            }
            self.limited = true;
            return steps;
        }
        if (long && mark <= wanted) || (!long && mark >= wanted) {
            self.phase = Phase::Crossed;
            steps.push(Step::Breached {
                slot,
                mark,
                stop: wanted,
            });
            return steps;
        }
        steps.push(Step::Ratcheted {
            slot,
            from: self.stop,
            to: wanted,
        });
        self.stop = wanted;
        self.last_ratchet_slot = slot;
        self.limited = false;
        steps
    }
}

/// The stop `trail` behind `high`, rounded away from the mark. `None` if it would be zero or
/// below, or overflow.
fn stop_for(config: TrailConfig, high: u64) -> Option<u64> {
    let stop = match (config.side, config.trail) {
        (PositionSide::Long, Trail::Ticks(t)) => high.checked_sub(t)?,
        (PositionSide::Short, Trail::Ticks(t)) => high.checked_add(t)?,
        // floor(high * (10,000 - bps) / 10,000)
        (PositionSide::Long, Trail::Bps(bps)) => {
            u64::try_from(u128::from(high) * u128::from(10_000 - bps) / 10_000).ok()?
        }
        // ceil(high * (10,000 + bps) / 10,000)
        (PositionSide::Short, Trail::Bps(bps)) => {
            u64::try_from((u128::from(high) * u128::from(10_000 + bps)).div_ceil(10_000)).ok()?
        }
    };
    (stop > 0).then_some(stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(trail: Trail) -> TrailConfig {
        TrailConfig {
            side: PositionSide::Long,
            trail,
            min_step: 1,
            min_interval_slots: 0,
        }
    }

    fn short(trail: Trail) -> TrailConfig {
        TrailConfig {
            side: PositionSide::Short,
            ..long(trail)
        }
    }

    #[test]
    fn a_long_arms_below_the_mark_rounded_down() {
        // 56.07 at 0.30%: 5607 * 0.997 = 5590.179, so 5590 (55.90).
        let (t, step) = TrailingStop::arm(long(Trail::Bps(30)), 100, 5607).unwrap();
        assert_eq!(
            step,
            Step::Armed {
                slot: 100,
                mark: 5607,
                stop: 5590
            }
        );
        assert_eq!((t.high(), t.stop(), t.phase()), (5607, 5590, Phase::Armed));
    }

    #[test]
    fn a_short_arms_above_the_mark_rounded_up() {
        // 56.07 at 0.30%: 5607 * 1.003 = 5623.821, so 5624.
        let (_, step) = TrailingStop::arm(short(Trail::Bps(30)), 100, 5607).unwrap();
        assert_eq!(
            step,
            Step::Armed {
                slot: 100,
                mark: 5607,
                stop: 5624
            }
        );
        // BTC 45906 at 0.30%: 45906 * 1.003 = 46043.718, so 46044.
        let (t, _) = TrailingStop::arm(short(Trail::Bps(30)), 1, 45906).unwrap();
        assert_eq!(t.stop(), 46044);
    }

    #[test]
    fn an_exact_trail_is_not_rounded() {
        // 10,000 * 0.995 = 9,950 exactly; 10,000 * 1.005 = 10,050 exactly.
        assert_eq!(
            TrailingStop::arm(long(Trail::Bps(50)), 0, 10_000)
                .unwrap()
                .0
                .stop(),
            9_950
        );
        assert_eq!(
            TrailingStop::arm(short(Trail::Bps(50)), 0, 10_000)
                .unwrap()
                .0
                .stop(),
            10_050
        );
    }

    #[test]
    fn a_tick_trail_is_a_fixed_distance() {
        assert_eq!(
            TrailingStop::arm(long(Trail::Ticks(25)), 0, 5607)
                .unwrap()
                .0
                .stop(),
            5582
        );
        assert_eq!(
            TrailingStop::arm(short(Trail::Ticks(25)), 0, 5607)
                .unwrap()
                .0
                .stop(),
            5632
        );
    }

    #[test]
    fn a_long_ratchets_up_with_new_highs_and_never_down() {
        let (mut t, _) = TrailingStop::arm(long(Trail::Ticks(20)), 0, 5600).unwrap();
        assert_eq!(
            t.on_mark(1, 5610),
            vec![
                Step::NewHigh {
                    slot: 1,
                    high: 5610
                },
                Step::Ratcheted {
                    slot: 1,
                    from: 5580,
                    to: 5590
                }
            ]
        );
        // A pullback that doesn't reach the stop changes nothing.
        assert_eq!(t.on_mark(2, 5595), vec![]);
        assert_eq!(t.stop(), 5590);
        assert_eq!(
            t.on_mark(3, 5625),
            vec![
                Step::NewHigh {
                    slot: 3,
                    high: 5625
                },
                Step::Ratcheted {
                    slot: 3,
                    from: 5590,
                    to: 5605
                }
            ]
        );
    }

    #[test]
    fn a_short_ratchets_down_with_new_lows() {
        let (mut t, _) = TrailingStop::arm(short(Trail::Ticks(20)), 0, 5600).unwrap();
        assert_eq!(t.stop(), 5620);
        assert_eq!(
            t.on_mark(1, 5590),
            vec![
                Step::NewHigh {
                    slot: 1,
                    high: 5590
                },
                Step::Ratcheted {
                    slot: 1,
                    from: 5620,
                    to: 5610
                }
            ]
        );
        assert_eq!(t.on_mark(2, 5605), vec![]);
        assert_eq!(t.stop(), 5610);
    }

    #[test]
    fn a_ratchet_smaller_than_the_min_step_waits() {
        let config = TrailConfig {
            min_step: 5,
            ..long(Trail::Ticks(20))
        };
        let (mut t, _) = TrailingStop::arm(config, 0, 5600).unwrap();
        // 4 ticks better: under the step.
        assert_eq!(
            t.on_mark(1, 5604),
            vec![Step::NewHigh {
                slot: 1,
                high: 5604
            }]
        );
        assert_eq!(t.stop(), 5580);
        // 5 ticks better than the live stop: ratchet.
        assert_eq!(
            t.on_mark(2, 5605),
            vec![
                Step::NewHigh {
                    slot: 2,
                    high: 5605
                },
                Step::Ratcheted {
                    slot: 2,
                    from: 5580,
                    to: 5585
                }
            ]
        );
    }

    #[test]
    fn ratchets_are_rate_limited_and_catch_up_when_allowed() {
        let config = TrailConfig {
            min_interval_slots: 10,
            ..long(Trail::Ticks(20))
        };
        let (mut t, _) = TrailingStop::arm(config, 100, 5600).unwrap();
        assert_eq!(
            t.on_mark(105, 5610),
            vec![
                Step::NewHigh {
                    slot: 105,
                    high: 5610
                },
                Step::RateLimited {
                    slot: 105,
                    wanted: 5590
                }
            ]
        );
        // Still limited: reported once per run.
        assert_eq!(
            t.on_mark(108, 5615),
            vec![Step::NewHigh {
                slot: 108,
                high: 5615
            }]
        );
        // 10 slots after arming, on a flat mark: it catches up to the high-water mark.
        assert_eq!(
            t.on_mark(110, 5612),
            vec![Step::Ratcheted {
                slot: 110,
                from: 5580,
                to: 5595
            }]
        );
    }

    #[test]
    fn a_catch_up_ratchet_through_the_mark_is_a_breach_not_a_stop() {
        // Phoenix accepts a long stop above the mark (shadow run, 2026-12-05) and its keeper
        // would fire it at once. After a rate-limited rise to 5615 the wanted stop is 5595,
        // but the mark has fallen to 5590: exit now instead of placing that stop.
        let config = TrailConfig {
            min_interval_slots: 10,
            ..long(Trail::Ticks(20))
        };
        let (mut t, _) = TrailingStop::arm(config, 100, 5600).unwrap();
        t.on_mark(105, 5615);
        assert_eq!(
            t.on_mark(110, 5590),
            vec![Step::Breached {
                slot: 110,
                mark: 5590,
                stop: 5595
            }]
        );
        assert_eq!((t.phase(), t.stop()), (Phase::Crossed, 5580));
        assert_eq!(t.on_mark(111, 5700), vec![]);
        // Short: low 5585 wants 5605; the mark is back at 5605.
        let config = TrailConfig {
            min_interval_slots: 10,
            ..short(Trail::Ticks(20))
        };
        let (mut s, _) = TrailingStop::arm(config, 100, 5600).unwrap();
        s.on_mark(105, 5585);
        assert_eq!(
            s.on_mark(110, 5605),
            vec![Step::Breached {
                slot: 110,
                mark: 5605,
                stop: 5605
            }]
        );
    }

    #[test]
    fn the_backstop_closes_what_the_keeper_left_after_the_threshold() {
        let mut b = Backstop::new(PositionSide::Long, 110, DEFAULT_BACKSTOP_SLOTS);
        assert_eq!(b.on_position(129, 594), None);
        assert_eq!(
            b.on_position(130, 594),
            Some(Step::Backstop {
                slot: 130,
                base_lots: 594
            })
        );
        // Not again until the close has had its own 20 slots.
        assert_eq!(b.on_position(149, 594), None);
        // A partial fill: size to what is left.
        assert_eq!(
            b.on_position(150, 200),
            Some(Step::Backstop {
                slot: 150,
                base_lots: 200
            })
        );
        assert_eq!(b.on_position(151, 0), Some(Step::Closed { slot: 151 }));
        assert_eq!(b.on_position(200, 0), None);
        assert_eq!(b.on_position(300, 594), None);
    }

    #[test]
    fn the_backstop_stands_down_when_the_keeper_fills_first() {
        let mut b = Backstop::new(PositionSide::Short, 110, 20);
        assert_eq!(b.on_position(115, -46), None);
        assert_eq!(b.on_position(118, 0), Some(Step::Closed { slot: 118 }));
        assert_eq!(b.on_position(130, -46), None);
        // A short is closed by its absolute size.
        let mut b = Backstop::new(PositionSide::Short, 110, 20);
        assert_eq!(
            b.on_position(130, -46),
            Some(Step::Backstop {
                slot: 130,
                base_lots: 46
            })
        );
        // A long backstop never buys back a short it finds.
        let mut b = Backstop::new(PositionSide::Long, 110, 20);
        assert_eq!(b.on_position(130, -5), Some(Step::Closed { slot: 130 }));
    }

    #[test]
    fn crossing_the_stop_is_reported_once_and_ends_it() {
        let (mut t, _) = TrailingStop::arm(long(Trail::Ticks(20)), 0, 5600).unwrap();
        assert_eq!(
            t.on_mark(1, 5580),
            vec![Step::Crossed {
                slot: 1,
                mark: 5580,
                stop: 5580
            }]
        );
        assert_eq!(t.phase(), Phase::Crossed);
        assert_eq!(t.on_mark(2, 5700), vec![]);
        assert_eq!(t.on_mark(3, 5500), vec![]);
        let (mut s, _) = TrailingStop::arm(short(Trail::Ticks(20)), 0, 5600).unwrap();
        assert_eq!(
            s.on_mark(1, 5650),
            vec![Step::Crossed {
                slot: 1,
                mark: 5650,
                stop: 5620
            }]
        );
    }

    #[test]
    fn bad_configs_are_refused() {
        for trail in [Trail::Bps(0), Trail::Bps(10_000), Trail::Ticks(0)] {
            assert_eq!(
                TrailingStop::arm(long(trail), 0, 5600).unwrap_err(),
                ConfigError::TrailOutOfRange
            );
        }
        let zero_step = TrailConfig {
            min_step: 0,
            ..long(Trail::Bps(30))
        };
        assert_eq!(
            TrailingStop::arm(zero_step, 0, 5600).unwrap_err(),
            ConfigError::ZeroMinStep
        );
        assert_eq!(
            TrailingStop::arm(long(Trail::Ticks(5600)), 0, 5600).unwrap_err(),
            ConfigError::StopUnderflow
        );
    }

    #[test]
    fn a_zero_mark_does_not_cross_a_long() {
        let (mut t, _) = TrailingStop::arm(long(Trail::Ticks(20)), 0, 5600).unwrap();
        assert_eq!(t.on_mark(1, 0), vec![]);
        assert_eq!((t.phase(), t.stop()), (Phase::Armed, 5580));
    }

    #[test]
    fn a_zero_mark_does_not_move_a_short() {
        let (mut t, _) = TrailingStop::arm(short(Trail::Bps(100)), 0, 10_000).unwrap();
        assert_eq!(t.on_mark(1, 0), vec![]);
        assert_eq!(
            t.on_mark(2, 9000),
            vec![
                Step::NewHigh {
                    slot: 2,
                    high: 9000
                },
                Step::Ratcheted {
                    slot: 2,
                    from: 10_100,
                    to: 9090
                }
            ]
        );
    }

    #[test]
    fn a_short_does_not_arm_at_a_zero_mark() {
        assert_eq!(
            TrailingStop::arm(short(Trail::Ticks(20)), 0, 0).unwrap_err(),
            ConfigError::ZeroMark
        );
    }

    #[test]
    fn arming_over_a_tighter_live_stop_keeps_it_and_trails_from_it() {
        // 0.80% under 5600 is 5555; the trader's own stop at 5590 is tighter.
        let (mut t, step) = TrailingStop::arm_over(long(Trail::Bps(80)), 0, 5600, 5590).unwrap();
        assert_eq!(
            step,
            Step::KeptLive {
                slot: 0,
                mark: 5600,
                stop: 5590
            }
        );
        assert_eq!(
            t.on_mark(1, 5620),
            vec![Step::NewHigh {
                slot: 1,
                high: 5620
            }]
        );
        // 0.80% under 5640 is 5594: past 5590, so it ratchets from the trader's stop.
        assert_eq!(
            t.on_mark(2, 5640),
            vec![
                Step::NewHigh {
                    slot: 2,
                    high: 5640
                },
                Step::Ratcheted {
                    slot: 2,
                    from: 5590,
                    to: 5594
                }
            ]
        );
    }

    #[test]
    fn arming_over_a_looser_live_stop_places_the_trail() {
        assert_eq!(
            TrailingStop::arm_over(long(Trail::Bps(80)), 0, 5600, 5500)
                .unwrap()
                .1,
            Step::Armed {
                slot: 0,
                mark: 5600,
                stop: 5555
            }
        );
        assert_eq!(
            TrailingStop::arm_over(short(Trail::Bps(80)), 0, 5600, 5700)
                .unwrap()
                .1,
            Step::Armed {
                slot: 0,
                mark: 5600,
                stop: 5645
            }
        );
    }

    #[test]
    fn a_short_keeps_a_lower_live_stop() {
        assert_eq!(
            TrailingStop::arm_over(short(Trail::Bps(80)), 0, 5600, 5620)
                .unwrap()
                .1,
            Step::KeptLive {
                slot: 0,
                mark: 5600,
                stop: 5620
            }
        );
    }
}
