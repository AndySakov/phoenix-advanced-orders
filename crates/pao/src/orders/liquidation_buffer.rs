//! Liquidation buffer: trims one position reduce-only, in steps, while the trader account's
//! margin ratio is under a floor.
//!
//! The margin ratio is Phoenix's effective collateral over its maintenance margin, both read
//! from Hawkeye's `view_margin` ([`crate::hawkeye::Margin`]). Phoenix can liquidate the
//! account when the ratio falls below 1 (`RiskTier::Liquidatable`), so the floor must be
//! above 1. Each trim closes `trim_pct` of the position as it was last read.
//!
//! One trim is in flight at a time. While it is out, reads are ignored; after the caller
//! settles it ([`LiquidationBuffer::trim_settled`]), reads older than the settle slot, or not
//! newer than the read the trim was sized from, are ignored too, so the next trim is sized
//! from a read that already shows the last one. The order is done when a read shows the
//! position flat.

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::trailing::PositionSide;

/// One read of the account's margin and the position, at one slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub slot: u64,
    /// Phoenix's effective collateral, in quote lots.
    pub effective_collateral: i64,
    /// Phoenix's maintenance margin, in quote lots.
    pub maintenance_margin: u64,
    /// Signed base lots of the position: positive long, negative short.
    pub base_lots: i64,
}

impl Read {
    /// Effective collateral over maintenance margin, in basis points (10_000 = 1.0). `None`
    /// when there is no maintenance margin (nothing can be liquidated).
    pub fn margin_ratio_bps(&self) -> Option<i64> {
        if self.maintenance_margin == 0 {
            return None;
        }
        let ratio =
            i128::from(self.effective_collateral) * 10_000 / i128::from(self.maintenance_margin);
        Some(i64::try_from(ratio).unwrap_or(if ratio < 0 { i64::MIN } else { i64::MAX }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// The floor must be above 1.0: below it Phoenix can already liquidate.
    FloorAtOrBelowLiquidation,
    /// `trim_pct` must be 1 to 100.
    TrimPct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send a reduce-only IOC closing `base_lots` of the position.
    Trim {
        slot: u64,
        /// The ratio that triggered it, in basis points.
        margin_ratio_bps: i64,
        side: PositionSide,
        base_lots: u64,
        /// 1 for the first trim, 2 for the next, ...
        n: u32,
        client_order_id: u128,
    },
    /// A read shows the position flat.
    Done { slot: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Watching,
    Trimming,
    Done,
}

pub struct LiquidationBuffer {
    id: String,
    floor_bps: i64,
    trim_pct: u8,
    phase: Phase,
    last_slot: Option<u64>,
    /// While a trim is out: the slot of the read it was sized from.
    in_flight: Option<u64>,
    /// After a trim settles, the first slot a read may have to count.
    fresh_from: u64,
    trims: u32,
    last_ratio_bps: Option<i64>,
}

impl LiquidationBuffer {
    /// `min_margin_ratio_bps`: the floor, in basis points of effective collateral over
    /// maintenance margin (15_000 = 1.5x). `trim_pct`: share of the position each trim closes.
    pub fn new(
        id: impl Into<String>,
        min_margin_ratio_bps: u32,
        trim_pct: u8,
    ) -> Result<Self, ConfigError> {
        if min_margin_ratio_bps <= 10_000 {
            return Err(ConfigError::FloorAtOrBelowLiquidation);
        }
        if !(1..=100).contains(&trim_pct) {
            return Err(ConfigError::TrimPct);
        }
        Ok(Self {
            id: id.into(),
            floor_bps: i64::from(min_margin_ratio_bps),
            trim_pct,
            phase: Phase::Watching,
            last_slot: None,
            in_flight: None,
            fresh_from: 0,
            trims: 0,
            last_ratio_bps: None,
        })
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn trims(&self) -> u32 {
        self.trims
    }

    /// Takes back the trims an earlier run made, so their client order ids aren't reused.
    pub fn recall(&mut self, trims: u32) {
        self.trims = trims;
    }

    /// The last margin ratio read, in basis points.
    pub fn margin_ratio_bps(&self) -> Option<i64> {
        self.last_ratio_bps
    }

    /// The client order id of trim `n`: the first 16 bytes of `sha256(id || n as u32 LE)`,
    /// little-endian.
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
            || read.slot < self.fresh_from
        {
            return None;
        }
        self.last_slot = Some(read.slot);
        if read.base_lots == 0 {
            self.phase = Phase::Done;
            return Some(Step::Done { slot: read.slot });
        }
        let ratio = read.margin_ratio_bps()?;
        self.last_ratio_bps = Some(ratio);
        if ratio >= self.floor_bps {
            self.phase = Phase::Watching;
            return None;
        }
        let size = read.base_lots.unsigned_abs();
        let base_lots = (u128::from(size) * u128::from(self.trim_pct)).div_ceil(100);
        let base_lots = u64::try_from(base_lots).unwrap_or(size).clamp(1, size);
        self.trims += 1;
        self.in_flight = Some(read.slot);
        self.phase = Phase::Trimming;
        Some(Step::Trim {
            slot: read.slot,
            margin_ratio_bps: ratio,
            side: if read.base_lots > 0 {
                PositionSide::Long
            } else {
                PositionSide::Short
            },
            base_lots,
            n: self.trims,
            client_order_id: self.client_order_id(self.trims),
        })
    }

    /// The trim in flight finished at `slot`, filled or not.
    pub fn trim_settled(&mut self, slot: u64) {
        if let Some(sized_from) = self.in_flight.take() {
            self.fresh_from = slot.max(sized_from.saturating_add(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(slot: u64, collateral: i64, maintenance: u64, base_lots: i64) -> Read {
        Read {
            slot,
            effective_collateral: collateral,
            maintenance_margin: maintenance,
            base_lots,
        }
    }

    fn buffer() -> LiquidationBuffer {
        LiquidationBuffer::new("lb", 15_000, 25).unwrap()
    }

    #[test]
    fn refuses_a_floor_phoenix_already_liquidates_under() {
        assert_eq!(
            LiquidationBuffer::new("lb", 10_000, 25).err(),
            Some(ConfigError::FloorAtOrBelowLiquidation)
        );
        assert_eq!(
            LiquidationBuffer::new("lb", 15_000, 0).err(),
            Some(ConfigError::TrimPct)
        );
        assert_eq!(
            LiquidationBuffer::new("lb", 15_000, 101).err(),
            Some(ConfigError::TrimPct)
        );
    }

    #[test]
    fn the_ratio_is_collateral_over_maintenance() {
        assert_eq!(
            read(1, 25_108_415, 979_732, 83).margin_ratio_bps(),
            Some(256_278)
        );
        assert_eq!(read(1, -5, 10, 1).margin_ratio_bps(), Some(-5_000));
        assert_eq!(read(1, 868_147_953, 0, 0).margin_ratio_bps(), None);
    }

    #[test]
    fn watches_while_the_ratio_is_at_or_over_the_floor() {
        let mut b = buffer();
        assert_eq!(b.on_read(read(10, 150, 100, 400)), None);
        assert_eq!(b.phase(), Phase::Watching);
        assert_eq!(b.margin_ratio_bps(), Some(15_000));
    }

    #[test]
    fn trims_a_long_by_trim_pct_rounded_up_when_under_the_floor() {
        let mut b = buffer();
        let step = b.on_read(read(10, 149, 100, 401));
        assert_eq!(
            step,
            Some(Step::Trim {
                slot: 10,
                margin_ratio_bps: 14_900,
                side: PositionSide::Long,
                base_lots: 101,
                n: 1,
                client_order_id: b.client_order_id(1),
            })
        );
        assert_eq!(b.phase(), Phase::Trimming);
    }

    #[test]
    fn trims_a_short_by_trim_pct_of_its_size() {
        let mut b = buffer();
        match b.on_read(read(10, 120, 100, -8)) {
            Some(Step::Trim {
                side, base_lots, ..
            }) => {
                assert_eq!(side, PositionSide::Short);
                assert_eq!(base_lots, 2);
            }
            other => panic!("expected a trim, got {other:?}"),
        }
    }

    #[test]
    fn never_trims_less_than_one_lot() {
        let mut b = LiquidationBuffer::new("lb", 15_000, 1).unwrap();
        assert!(matches!(
            b.on_read(read(10, 100, 100, 3)),
            Some(Step::Trim { base_lots: 1, .. })
        ));
    }

    #[test]
    fn one_trim_in_flight_and_the_next_is_sized_from_a_read_after_it_settles() {
        let mut b = buffer();
        assert!(b.on_read(read(10, 120, 100, 400)).is_some());
        // Still out: ignored, however bad.
        assert_eq!(b.on_read(read(11, 50, 100, 400)), None);
        b.trim_settled(14);
        // Older than the settle slot: it can't show the trim yet.
        assert_eq!(b.on_read(read(13, 120, 100, 400)), None);
        let step = b.on_read(read(14, 130, 100, 300));
        assert!(matches!(
            step,
            Some(Step::Trim {
                slot: 14,
                base_lots: 75,
                n: 2,
                ..
            })
        ));
        assert_ne!(b.client_order_id(1), b.client_order_id(2));
    }

    #[test]
    fn a_settle_at_the_sizing_slot_still_needs_a_newer_read() {
        let mut b = buffer();
        assert!(b.on_read(read(10, 120, 100, 400)).is_some());
        b.trim_settled(10);
        assert_eq!(b.on_read(read(10, 120, 100, 400)), None);
        assert!(b.on_read(read(11, 120, 100, 400)).is_some());
    }

    #[test]
    fn stops_trimming_once_the_ratio_recovers_and_resumes_if_it_falls_again() {
        let mut b = buffer();
        assert!(b.on_read(read(10, 120, 100, 400)).is_some());
        b.trim_settled(12);
        assert_eq!(b.on_read(read(12, 160, 100, 300)), None);
        assert_eq!(b.phase(), Phase::Watching);
        assert!(matches!(
            b.on_read(read(20, 140, 100, 300)),
            Some(Step::Trim { n: 2, .. })
        ));
    }

    #[test]
    fn done_when_a_read_shows_the_position_flat() {
        let mut b = buffer();
        assert!(b.on_read(read(10, 120, 100, 4)).is_some());
        b.trim_settled(11);
        assert_eq!(
            b.on_read(read(11, 120, 0, 0)),
            Some(Step::Done { slot: 11 })
        );
        assert_eq!(b.phase(), Phase::Done);
        assert_eq!(b.on_read(read(12, 50, 100, 4)), None);
    }

    #[test]
    fn ignores_a_read_older_than_the_last() {
        let mut b = buffer();
        assert_eq!(b.on_read(read(10, 200, 100, 4)), None);
        assert_eq!(b.on_read(read(9, 50, 100, 4)), None);
        assert_eq!(b.phase(), Phase::Watching);
    }
}
