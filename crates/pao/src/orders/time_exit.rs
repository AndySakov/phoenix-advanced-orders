//! Time exit: close a percentage of a position, reduce-only, at a wall-clock time. Once.
//!
//! It fires on the first clock read at or after `at_ms` (a late read fires late rather than
//! never) and never again. The client order id is derived from the order's id and `at_ms`, so
//! the same order always sends the same id. Phoenix does not dedupe by client order id, so
//! "once" is enforced here: the first position read after the firing fixes how many lots the
//! exit leaves, one close is out at a time, and a retry after a partial fill is sized from a
//! read taken after the previous close settled, down to that same amount.

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::trailing::PositionSide;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    PercentOutOfRange,
    /// `at_ms` is not a positive unix time in milliseconds.
    BadTime,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PercentOutOfRange => write!(f, "close_pct must be 1..=100"),
            Self::BadTime => write!(f, "at_unix_ms must be a positive unix time in ms"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// What a clock or position read did. `Close` needs a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// The time came: the next position read sizes the close.
    Fired {
        now_ms: i64,
        at_ms: i64,
        #[serde(serialize_with = "hex_u128")]
        client_order_id: u128,
    },
    /// Send a reduce-only IOC for `base_lots`.
    Close {
        slot: u64,
        base_lots: u64,
        #[serde(serialize_with = "hex_u128")]
        client_order_id: u128,
    },
    /// The position is down to what the exit leaves. Terminal.
    Done { slot: u64 },
    /// At the firing there was nothing to close: flat, or on the other side. Terminal.
    Flat { slot: u64 },
}

fn hex_u128<S: serde::Serializer>(v: &u128, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&format!("{v:#034x}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    Waiting,
    Fired,
    /// See `cross::Progress::Closing`.
    Closing {
        leave: u64,
        sent: bool,
        fresh_from: u64,
    },
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeExit {
    side: PositionSide,
    at_ms: i64,
    close_pct: u8,
    client_order_id: u128,
    progress: Progress,
}

impl TimeExit {
    /// `id` names the order (say, the trader and symbol); `side` is the position's side when
    /// armed, the only side the exit closes.
    pub fn new(
        id: &str,
        side: PositionSide,
        at_ms: i64,
        close_pct: u8,
    ) -> Result<Self, ConfigError> {
        if close_pct == 0 || close_pct > 100 {
            return Err(ConfigError::PercentOutOfRange);
        }
        if at_ms <= 0 {
            return Err(ConfigError::BadTime);
        }
        Ok(Self {
            side,
            at_ms,
            close_pct,
            client_order_id: client_order_id(id, at_ms),
            progress: Progress::Waiting,
        })
    }

    pub fn at_ms(&self) -> i64 {
        self.at_ms
    }

    pub fn close_pct(&self) -> u8 {
        self.close_pct
    }

    pub fn client_order_id(&self) -> u128 {
        self.client_order_id
    }

    pub fn has_fired(&self) -> bool {
        self.progress != Progress::Waiting
    }

    pub fn is_done(&self) -> bool {
        self.progress == Progress::Done
    }

    pub fn on_clock(&mut self, now_ms: i64) -> Option<Step> {
        if self.progress != Progress::Waiting || now_ms < self.at_ms {
            return None;
        }
        self.progress = Progress::Fired;
        Some(Step::Fired {
            now_ms,
            at_ms: self.at_ms,
            client_order_id: self.client_order_id,
        })
    }

    /// Takes the position read at `slot`, in signed base lots. `None` before the firing,
    /// after the end, while a close is out (see [`TimeExit::close_settled`]), or for a read
    /// older than the last settled close.
    pub fn on_position(&mut self, slot: u64, base_lots: i64) -> Option<Step> {
        let open = match self.side {
            PositionSide::Long => base_lots.max(0).unsigned_abs(),
            PositionSide::Short => base_lots.min(0).unsigned_abs(),
        };
        if self.progress == Progress::Fired {
            if open == 0 {
                self.progress = Progress::Done;
                return Some(Step::Flat { slot });
            }
            self.progress = Progress::Closing {
                leave: open - crate::cross::close_size(open, self.close_pct),
                sent: false,
                fresh_from: 0,
            };
        }
        match self.progress {
            Progress::Closing { sent: true, .. } => None,
            Progress::Closing { fresh_from, .. } if slot < fresh_from => None,
            Progress::Closing { leave, .. } if open > leave => {
                self.progress = Progress::Closing {
                    leave,
                    sent: true,
                    fresh_from: slot,
                };
                Some(Step::Close {
                    slot,
                    base_lots: open - leave,
                    client_order_id: self.client_order_id,
                })
            }
            Progress::Closing { .. } => {
                self.progress = Progress::Done;
                Some(Step::Done { slot })
            }
            Progress::Waiting | Progress::Fired | Progress::Done => None,
        }
    }

    /// The close finished at `slot`, filled or not. The next read at or after `slot`, and
    /// after the read the close was sized from, sizes any retry from what is left.
    pub fn close_settled(&mut self, slot: u64) {
        if let Progress::Closing {
            leave,
            sent: true,
            fresh_from: sized_at,
        } = self.progress
        {
            self.progress = Progress::Closing {
                leave,
                sent: false,
                fresh_from: slot.max(sized_at.saturating_add(1)),
            };
        }
    }
}

/// The first 16 bytes (LE) of sha256("time_exit" ‖ id ‖ at_ms LE).
fn client_order_id(id: &str, at_ms: i64) -> u128 {
    let digest = Sha256::new()
        .chain_update(b"time_exit")
        .chain_update(id.as_bytes())
        .chain_update(at_ms.to_le_bytes())
        .finalize();
    u128::from_le_bytes(digest[..16].try_into().expect("16 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tuesday 2026-12-08 21:00 EAT.
    const AT: i64 = 1_796_752_800_000;

    fn half_long() -> TimeExit {
        TimeExit::new("trader-SOL", PositionSide::Long, AT, 50).unwrap()
    }

    #[test]
    fn it_fires_at_the_time_and_only_once() {
        let mut t = half_long();
        assert_eq!(t.on_clock(AT - 1), None);
        assert!(!t.has_fired());
        assert_eq!(
            t.on_clock(AT),
            Some(Step::Fired {
                now_ms: AT,
                at_ms: AT,
                client_order_id: t.client_order_id()
            })
        );
        assert_eq!(t.on_clock(AT + 1), None);
        assert_eq!(t.on_clock(AT + 86_400_000), None);
    }

    #[test]
    fn a_late_clock_read_fires_late() {
        let mut t = half_long();
        assert!(matches!(
            t.on_clock(AT + 60_000),
            Some(Step::Fired { now_ms, .. }) if now_ms == AT + 60_000
        ));
    }

    #[test]
    fn the_same_order_gives_the_same_client_order_id() {
        let a = half_long().client_order_id();
        assert_eq!(a, half_long().client_order_id());
        let other_time = TimeExit::new("trader-SOL", PositionSide::Long, AT + 1, 50).unwrap();
        let other_id = TimeExit::new("trader-BTC", PositionSide::Long, AT, 50).unwrap();
        assert_ne!(a, other_time.client_order_id());
        assert_ne!(a, other_id.client_order_id());
    }

    #[test]
    fn position_reads_before_the_firing_do_nothing() {
        let mut t = half_long();
        assert_eq!(t.on_position(10, 1_000), None);
    }

    #[test]
    fn it_closes_the_percentage_of_the_first_read_and_finishes() {
        let mut t = half_long();
        t.on_clock(AT);
        let id = t.client_order_id();
        assert_eq!(
            t.on_position(100, 1_811),
            Some(Step::Close {
                slot: 100,
                base_lots: 905,
                client_order_id: id
            })
        );
        // A read while the close is out is ignored, even if it shows the old size.
        assert_eq!(t.on_position(101, 1_811), None);
        t.close_settled(102);
        assert_eq!(t.on_position(102, 906), Some(Step::Done { slot: 102 }));
        assert!(t.is_done());
        assert_eq!(t.on_position(103, 906), None);
    }

    #[test]
    fn a_partial_fill_retries_only_down_to_what_the_exit_leaves() {
        let mut t = half_long();
        t.on_clock(AT);
        t.on_position(100, 1_000);
        t.close_settled(105);
        // A read older than the settle can't size the retry.
        assert_eq!(t.on_position(104, 1_000), None);
        // 300 of 500 filled: 700 left, the exit leaves 500, so 200 more.
        assert!(matches!(
            t.on_position(105, 700),
            Some(Step::Close { base_lots: 200, .. })
        ));
        t.close_settled(110);
        assert_eq!(t.on_position(110, 500), Some(Step::Done { slot: 110 }));
    }

    #[test]
    fn a_close_that_settles_at_an_older_slot_still_needs_a_newer_read() {
        let mut t = half_long();
        t.on_clock(AT);
        t.on_position(100, 1_000);
        t.close_settled(90);
        assert_eq!(t.on_position(100, 1_000), None);
        assert!(t.on_position(101, 1_000).is_some());
    }

    #[test]
    fn a_full_close_of_a_short_buys_back_everything() {
        let mut t = TimeExit::new("s", PositionSide::Short, AT, 100).unwrap();
        t.on_clock(AT);
        assert!(matches!(
            t.on_position(7, -67_967),
            Some(Step::Close {
                base_lots: 67_967,
                ..
            })
        ));
    }

    #[test]
    fn a_flat_or_flipped_position_at_the_firing_ends_it() {
        let mut t = half_long();
        t.on_clock(AT);
        assert_eq!(t.on_position(7, -5), Some(Step::Flat { slot: 7 }));
        assert!(t.is_done());
    }

    #[test]
    fn one_lot_closes_at_least_one_lot() {
        let mut t = TimeExit::new("x", PositionSide::Long, AT, 1).unwrap();
        t.on_clock(AT);
        assert!(matches!(
            t.on_position(7, 1),
            Some(Step::Close { base_lots: 1, .. })
        ));
    }

    #[test]
    fn bad_config_is_refused() {
        assert_eq!(
            TimeExit::new("x", PositionSide::Long, AT, 0),
            Err(ConfigError::PercentOutOfRange)
        );
        assert_eq!(
            TimeExit::new("x", PositionSide::Long, AT, 101),
            Err(ConfigError::PercentOutOfRange)
        );
        assert_eq!(
            TimeExit::new("x", PositionSide::Long, 0, 50),
            Err(ConfigError::BadTime)
        );
    }

    #[test]
    fn steps_serialize_with_a_hex_client_order_id() {
        let json = serde_json::to_value(Step::Close {
            slot: 1,
            base_lots: 2,
            client_order_id: 255,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "step": "close",
                "slot": 1,
                "base_lots": 2,
                "client_order_id": "0x000000000000000000000000000000ff"
            })
        );
    }
}
