//! Funding guard: reduces a position once the funding it pays has stayed above a threshold
//! for a sustained time.
//!
//! The rate is Phoenix's projected one-hour funding rate for the market, read from Hawkeye's
//! `view_funding` ([`crate::hawkeye::Funding`]), in millionths of a basis point per hour.
//! Checked on 2026-12-08 against `GET /v1/funding/SOL/rates` (hourly intervals, percent):
//! 0.001359% there, 135_547 micro-bps from Hawkeye. A positive rate means longs pay shorts
//! (a SOL long read the same day carried negative unsettled funding at a positive rate).
//!
//! The cost to the position is the rate with the sign of its side: positive is paid. When the
//! cost has been above `max` on every read for `sustain`, the guard closes `close_pct` of the
//! position once, reduce-only, sized from that read. A read at or under `max` restarts the
//! clock. If the close settles and a later read shows the position no smaller, it closes again
//! from that read; once a read shows it smaller (or flat), the guard is done.

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::trailing::PositionSide;

/// One read of the market's funding rate and the position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub slot: u64,
    pub unix_ms: u64,
    /// Phoenix's projected one-hour funding rate, in millionths of a basis point per hour.
    pub rate_micro_bps_per_hour: i64,
    /// Signed base lots of the position: positive long, negative short.
    pub base_lots: i64,
}

impl Read {
    /// What the position pays per hour, in micro-bps: positive is a cost, negative is earned.
    pub fn cost_micro_bps_per_hour(&self) -> i64 {
        match self.base_lots.signum() {
            1 => self.rate_micro_bps_per_hour,
            -1 => self.rate_micro_bps_per_hour.saturating_neg(),
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    ZeroMax,
    ClosePct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The cost went above the threshold; the clock started.
    Above {
        slot: u64,
        cost_micro_bps_per_hour: i64,
    },
    /// The cost fell back to or under the threshold before `sustain`; the clock stopped.
    Below {
        slot: u64,
        cost_micro_bps_per_hour: i64,
    },
    /// Send a reduce-only IOC closing `base_lots` of the position.
    Close {
        slot: u64,
        cost_micro_bps_per_hour: i64,
        above_for_ms: u64,
        side: PositionSide,
        base_lots: u64,
        client_order_id: u128,
    },
    /// A read after the close shows the position reduced.
    Done { slot: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Watching,
    Closing,
    Done,
}

pub struct FundingGuard {
    id: String,
    max: i64,
    sustain_ms: u64,
    close_pct: u8,
    phase: Phase,
    last_slot: Option<u64>,
    above_since_ms: Option<u64>,
    /// While a close is out: the read it was sized from.
    in_flight: Option<Read>,
    /// After a close settles: the size it was sized from and the first slot a read may count.
    settled: Option<(u64, u64)>,
    attempts: u32,
}

impl FundingGuard {
    /// `max_micro_bps_per_hour`: the cost above which the clock runs (1 bps/h = 1_000_000).
    pub fn new(
        id: impl Into<String>,
        max_micro_bps_per_hour: u64,
        sustain_ms: u64,
        close_pct: u8,
    ) -> Result<Self, ConfigError> {
        if max_micro_bps_per_hour == 0 {
            return Err(ConfigError::ZeroMax);
        }
        if !(1..=100).contains(&close_pct) {
            return Err(ConfigError::ClosePct);
        }
        Ok(Self {
            id: id.into(),
            max: i64::try_from(max_micro_bps_per_hour).unwrap_or(i64::MAX),
            sustain_ms,
            close_pct,
            phase: Phase::Watching,
            last_slot: None,
            above_since_ms: None,
            in_flight: None,
            settled: None,
            attempts: 0,
        })
    }

    /// When the cost went over the threshold, while the clock runs (Unix ms).
    pub fn above_since_ms(&self) -> Option<u64> {
        self.above_since_ms
    }

    /// Closes sent so far.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Takes back the clock and the closes an earlier run counted.
    pub fn recall(&mut self, above_since_ms: Option<u64>, attempts: u32) {
        self.above_since_ms = above_since_ms;
        self.attempts = attempts;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The client order id of close attempt `n`: the first 16 bytes of
    /// `sha256(id || n as u32 LE)`, little-endian.
    pub fn client_order_id(&self, n: u32) -> u128 {
        let mut h = Sha256::new();
        h.update(self.id.as_bytes());
        h.update(n.to_le_bytes());
        u128::from_le_bytes(h.finalize()[..16].try_into().expect("32-byte digest"))
    }

    pub fn on_read(&mut self, read: Read) -> Option<Step> {
        if self.phase == Phase::Done
            || self.last_slot.is_some_and(|s| read.slot < s)
            || self.in_flight.is_some()
        {
            return None;
        }
        if let Some((sized, fresh_from)) = self.settled {
            if read.slot < fresh_from {
                return None;
            }
            self.last_slot = Some(read.slot);
            if read.base_lots.unsigned_abs() < sized {
                self.phase = Phase::Done;
                return Some(Step::Done { slot: read.slot });
            }
            return Some(self.close(read, 0));
        }
        self.last_slot = Some(read.slot);
        if read.base_lots == 0 {
            self.above_since_ms = None;
            return None;
        }
        let cost = read.cost_micro_bps_per_hour();
        if cost <= self.max {
            return self.above_since_ms.take().map(|_| Step::Below {
                slot: read.slot,
                cost_micro_bps_per_hour: cost,
            });
        }
        let Some(since) = self.above_since_ms else {
            self.above_since_ms = Some(read.unix_ms);
            if self.sustain_ms == 0 {
                return Some(self.close(read, 0));
            }
            return Some(Step::Above {
                slot: read.slot,
                cost_micro_bps_per_hour: cost,
            });
        };
        let above_for = read.unix_ms.saturating_sub(since);
        (above_for >= self.sustain_ms).then(|| self.close(read, above_for))
    }

    /// The close in flight finished at `slot`, filled or not.
    pub fn close_settled(&mut self, slot: u64) {
        if let Some(sized) = self.in_flight.take() {
            self.settled = Some((
                sized.base_lots.unsigned_abs(),
                slot.max(sized.slot.saturating_add(1)),
            ));
        }
    }

    fn close(&mut self, read: Read, above_for_ms: u64) -> Step {
        let size = read.base_lots.unsigned_abs();
        let base_lots = (u128::from(size) * u128::from(self.close_pct)).div_ceil(100);
        self.attempts += 1;
        self.in_flight = Some(read);
        self.settled = None;
        self.phase = Phase::Closing;
        Step::Close {
            slot: read.slot,
            cost_micro_bps_per_hour: read.cost_micro_bps_per_hour(),
            above_for_ms,
            side: if read.base_lots > 0 {
                PositionSide::Long
            } else {
                PositionSide::Short
            },
            base_lots: u64::try_from(base_lots).unwrap_or(size).clamp(1, size),
            client_order_id: self.client_order_id(self.attempts),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;

    fn read(slot: u64, minute: u64, rate: i64, base_lots: i64) -> Read {
        Read {
            slot,
            unix_ms: minute * MIN,
            rate_micro_bps_per_hour: rate,
            base_lots,
        }
    }

    /// 1 bps/h, sustained 10 minutes, close half.
    fn guard() -> FundingGuard {
        FundingGuard::new("fg", 1_000_000, 10 * MIN, 50).unwrap()
    }

    #[test]
    fn refuses_a_zero_threshold_or_a_close_pct_outside_1_to_100() {
        assert_eq!(
            FundingGuard::new("fg", 0, MIN, 50).err(),
            Some(ConfigError::ZeroMax)
        );
        assert_eq!(
            FundingGuard::new("fg", 1, MIN, 0).err(),
            Some(ConfigError::ClosePct)
        );
        assert_eq!(
            FundingGuard::new("fg", 1, MIN, 101).err(),
            Some(ConfigError::ClosePct)
        );
    }

    #[test]
    fn longs_pay_a_positive_rate_and_shorts_a_negative_one() {
        assert_eq!(read(1, 0, 135_547, 83).cost_micro_bps_per_hour(), 135_547);
        assert_eq!(read(1, 0, 135_547, -83).cost_micro_bps_per_hour(), -135_547);
        assert_eq!(read(1, 0, -34_547, -90).cost_micro_bps_per_hour(), 34_547);
        assert_eq!(read(1, 0, 135_547, 0).cost_micro_bps_per_hour(), 0);
    }

    #[test]
    fn closes_once_the_cost_stays_above_the_threshold_for_sustain() {
        let mut g = guard();
        assert_eq!(
            g.on_read(read(1, 0, 1_500_000, 401)),
            Some(Step::Above {
                slot: 1,
                cost_micro_bps_per_hour: 1_500_000
            })
        );
        assert_eq!(g.on_read(read(2, 9, 1_500_000, 401)), None);
        assert_eq!(
            g.on_read(read(3, 10, 1_200_000, 401)),
            Some(Step::Close {
                slot: 3,
                cost_micro_bps_per_hour: 1_200_000,
                above_for_ms: 10 * MIN,
                side: PositionSide::Long,
                base_lots: 201,
                client_order_id: g.client_order_id(1),
            })
        );
        assert_eq!(g.phase(), Phase::Closing);
    }

    #[test]
    fn a_read_at_the_threshold_restarts_the_clock() {
        let mut g = guard();
        assert!(g.on_read(read(1, 0, 1_500_000, 10)).is_some());
        assert_eq!(
            g.on_read(read(2, 5, 1_000_000, 10)),
            Some(Step::Below {
                slot: 2,
                cost_micro_bps_per_hour: 1_000_000
            })
        );
        assert!(matches!(
            g.on_read(read(3, 6, 1_500_000, 10)),
            Some(Step::Above { .. })
        ));
        assert_eq!(g.on_read(read(4, 15, 1_500_000, 10)), None);
        assert!(matches!(
            g.on_read(read(5, 16, 1_500_000, 10)),
            Some(Step::Close { .. })
        ));
    }

    #[test]
    fn a_short_earning_a_high_positive_rate_never_closes() {
        let mut g = guard();
        assert_eq!(g.on_read(read(1, 0, 9_000_000, -10)), None);
        assert_eq!(g.on_read(read(2, 60, 9_000_000, -10)), None);
        assert_eq!(g.phase(), Phase::Watching);
    }

    #[test]
    fn a_short_paying_a_negative_rate_closes() {
        let mut g = FundingGuard::new("fg", 1_000_000, 0, 100).unwrap();
        assert!(matches!(
            g.on_read(read(1, 0, -2_000_000, -7)),
            Some(Step::Close {
                side: PositionSide::Short,
                base_lots: 7,
                ..
            })
        ));
    }

    #[test]
    fn done_when_a_read_after_the_close_shows_the_position_smaller() {
        let mut g = FundingGuard::new("fg", 1_000_000, 0, 50).unwrap();
        assert!(g.on_read(read(10, 0, 2_000_000, 400)).is_some());
        assert_eq!(g.on_read(read(11, 1, 2_000_000, 400)), None);
        g.close_settled(13);
        assert_eq!(g.on_read(read(12, 1, 2_000_000, 400)), None);
        assert_eq!(
            g.on_read(read(13, 1, 2_000_000, 200)),
            Some(Step::Done { slot: 13 })
        );
        assert_eq!(g.on_read(read(14, 2, 9_000_000, 200)), None);
    }

    #[test]
    fn closes_again_from_a_fresh_read_when_the_close_did_not_fill() {
        let mut g = FundingGuard::new("fg", 1_000_000, 0, 50).unwrap();
        assert!(g.on_read(read(10, 0, 2_000_000, 400)).is_some());
        g.close_settled(10);
        assert_eq!(g.on_read(read(10, 0, 2_000_000, 400)), None);
        assert_eq!(
            g.on_read(read(11, 0, 2_000_000, 400)),
            Some(Step::Close {
                slot: 11,
                cost_micro_bps_per_hour: 2_000_000,
                above_for_ms: 0,
                side: PositionSide::Long,
                base_lots: 200,
                client_order_id: g.client_order_id(2),
            })
        );
    }
}
