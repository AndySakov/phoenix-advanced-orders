//! Cross-market conditional: one market's mark acts on a position in another market, e.g.
//! "close half my SOL long if BTC trades at or below 45,700". Phoenix can't express this:
//! each native conditional order fires on its own market's mark.
//!
//! The reference side is a [`triggers::Book`], so an order fires exactly once and each firing
//! has a stable id that becomes the order's `client_order_id`. The target side is driven by
//! position reads: the first read after a firing fixes how much of the position the action
//! leaves, and every read after closes only what is above that. One close is out at a time:
//! reads are ignored until the caller settles it ([`CrossMarket::close_settled`]), and so are
//! reads older than the slot it settled at. So a retry after a partial fill, or a read taken
//! while a close is in flight, can't close more than asked, and a long's close never buys.
//! Lots the trader adds after the firing are closed too, down to the same `leave`.

use std::collections::BTreeMap;

use triggers::{AssetId, Book, Kind, Order, State};

use crate::trailing::PositionSide;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    AtOrBelow,
    AtOrAbove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Close `percent` (1..=100) of the target position with reduce-only IOCs.
    Close { percent: u8 },
    /// Place a native stop on the target at `trigger` ticks. If the target's mark is already
    /// at or through it, close the whole position instead.
    Stop { trigger: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct CrossOrder {
    pub id: String,
    pub reference: AssetId,
    pub when: When,
    pub level_usd: f64,
    pub target: AssetId,
    /// The target position's side when the order was armed.
    pub side: PositionSide,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    SameMarket,
    LevelNotPositive,
    PercentOutOfRange,
    ZeroStop,
    DuplicateId,
}

/// What a mark or a position read did, in order. `Close` and `PlaceStop` each need a
/// transaction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// The reference mark crossed the level.
    Fired {
        slot: u64,
        mark_usd: f64,
        level_usd: f64,
        client_order_id: u128,
    },
    /// Send a reduce-only IOC for `base_lots` on the target.
    Close {
        slot: u64,
        base_lots: u64,
        client_order_id: u128,
    },
    /// Place the native stop on the target.
    PlaceStop {
        slot: u64,
        trigger: u64,
        client_order_id: u128,
    },
    /// The stop would fire at once (the target's mark is at or through it), so the engine
    /// closes the position instead.
    Breached { slot: u64, mark: u64, trigger: u64 },
    /// The action is done: the position is down to what it leaves, or the stop is placed.
    Done { slot: u64 },
    /// At firing there was nothing to act on: flat, or on the other side.
    Flat { slot: u64 },
}

/// Where a fired order is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    /// Fired; no position read yet.
    Fired,
    /// Closing until the position is at or under `leave` base lots. While a close is `sent`,
    /// reads are ignored and `fresh_from` is the slot of the read it was sized from; after it
    /// settles, reads from before `fresh_from` are ignored.
    Closing {
        leave: u64,
        sent: bool,
        fresh_from: u64,
    },
    /// The stop transaction is out.
    Placing {
        trigger: u64,
    },
    Done,
}

#[derive(Default)]
pub struct CrossMarket {
    book: Book,
    orders: BTreeMap<String, (CrossOrder, Option<(u128, Progress)>)>,
}

impl CrossMarket {
    pub fn arm(&mut self, order: CrossOrder) -> Result<(), ConfigError> {
        if order.reference == order.target {
            return Err(ConfigError::SameMarket);
        }
        if !(order.level_usd.is_finite() && order.level_usd > 0.0) {
            return Err(ConfigError::LevelNotPositive);
        }
        match order.action {
            Action::Close { percent } if percent == 0 || percent > 100 => {
                return Err(ConfigError::PercentOutOfRange);
            }
            Action::Stop { trigger: 0 } => return Err(ConfigError::ZeroStop),
            _ => {}
        }
        if self.orders.contains_key(&order.id) {
            return Err(ConfigError::DuplicateId);
        }
        // The book only uses the kind for direction: StopLoss fires at or below the level,
        // TakeProfit at or above.
        let kind = match order.when {
            When::AtOrBelow => Kind::StopLoss,
            When::AtOrAbove => Kind::TakeProfit,
        };
        self.book.insert(Order {
            order_id: order.id.clone(),
            account_id: String::new(),
            asset_id: order.reference,
            kind,
            level_usd: order.level_usd,
            expires_at_ms: 0,
            state: State::Open,
            firing_count: 0,
        });
        self.orders.insert(order.id.clone(), (order, None));
        Ok(())
    }

    pub fn order(&self, id: &str) -> Option<&CrossOrder> {
        self.orders.get(id).map(|(o, _)| o)
    }

    /// Ids of fired orders still waiting on a position read, in id order.
    pub fn pending(&self) -> Vec<String> {
        self.orders
            .iter()
            .filter(|(_, (_, p))| p.is_some_and(|(_, p)| p != Progress::Done))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Takes a mark of `asset_id` and returns `(order id, Fired)` for each order it fires,
    /// nearest level first.
    pub fn on_mark(&mut self, asset_id: AssetId, slot: u64, mark_usd: f64) -> Vec<(String, Step)> {
        self.book
            .on_price(asset_id, mark_usd, slot, 0)
            .into_iter()
            .map(|f| {
                let client_order_id = u128::from_le_bytes(
                    f.firing_id[..16]
                        .try_into()
                        .expect("a firing id is 32 bytes"),
                );
                let (_, progress) = self
                    .orders
                    .get_mut(&f.order_id)
                    .expect("the book holds only armed orders");
                *progress = Some((client_order_id, Progress::Fired));
                let step = Step::Fired {
                    slot,
                    mark_usd,
                    level_usd: f.level_usd,
                    client_order_id,
                };
                (f.order_id, step)
            })
            .collect()
    }

    /// Takes the target position (signed base lots) and its mark (ticks), read at `slot`,
    /// for a fired order. `None` if the order hasn't fired or is done, if a close or stop
    /// transaction is out (see [`CrossMarket::close_settled`] and
    /// [`CrossMarket::stop_placed`]), or if the read is older than the last settled close.
    pub fn on_position(
        &mut self,
        id: &str,
        slot: u64,
        base_lots: i64,
        target_mark: u64,
    ) -> Option<Vec<Step>> {
        let (order, progress) = self.orders.get_mut(id)?;
        let (client_order_id, at) = progress.as_mut()?;
        let client_order_id = *client_order_id;
        let open = match order.side {
            PositionSide::Long => base_lots.max(0).unsigned_abs(),
            PositionSide::Short => base_lots.min(0).unsigned_abs(),
        };
        let mut steps = Vec::new();
        if *at == Progress::Fired {
            if open == 0 {
                *at = Progress::Done;
                self.book.set_state(id, State::Filled);
                return Some(vec![Step::Flat { slot }]);
            }
            let leave = match order.action {
                Action::Close { percent } => open - close_size(open, percent),
                Action::Stop { trigger } => {
                    let through = match order.side {
                        PositionSide::Long => target_mark <= trigger,
                        PositionSide::Short => target_mark >= trigger,
                    };
                    if !through {
                        *at = Progress::Placing { trigger };
                        return Some(vec![Step::PlaceStop {
                            slot,
                            trigger,
                            client_order_id,
                        }]);
                    }
                    steps.push(Step::Breached {
                        slot,
                        mark: target_mark,
                        trigger,
                    });
                    0
                }
            };
            *at = Progress::Closing {
                leave,
                sent: false,
                fresh_from: 0,
            };
        }
        match *at {
            Progress::Closing { sent: true, .. } => return None,
            Progress::Closing { fresh_from, .. } if slot < fresh_from => return None,
            Progress::Closing { leave, .. } if open > leave => {
                *at = Progress::Closing {
                    leave,
                    sent: true,
                    fresh_from: slot,
                };
                steps.push(Step::Close {
                    slot,
                    base_lots: open - leave,
                    client_order_id,
                });
            }
            Progress::Closing { .. } => {
                *at = Progress::Done;
                self.book.set_state(id, State::Filled);
                steps.push(Step::Done { slot });
            }
            Progress::Fired | Progress::Placing { .. } | Progress::Done => return None,
        }
        Some(steps)
    }

    /// The close transaction for `id` finished at `slot`, filled or not. The next read at or
    /// after `slot`, and after the read the close was sized from, sizes any retry from what is
    /// left.
    pub fn close_settled(&mut self, id: &str, slot: u64) {
        if let Some((_, Some((_, at)))) = self.orders.get_mut(id)
            && let Progress::Closing {
                leave,
                sent: true,
                fresh_from: sized_at,
            } = *at
        {
            *at = Progress::Closing {
                leave,
                sent: false,
                fresh_from: slot.max(sized_at.saturating_add(1)),
            };
        }
    }

    /// The stop transaction for `id` landed (`true`) or failed (`false`, so the next
    /// position read places it again).
    pub fn stop_placed(&mut self, id: &str, slot: u64, landed: bool) -> Option<Step> {
        let (_, progress) = self.orders.get_mut(id)?;
        let (_, at) = progress.as_mut()?;
        let Progress::Placing { .. } = *at else {
            return None;
        };
        if landed {
            *at = Progress::Done;
            self.book.set_state(id, State::Filled);
            Some(Step::Done { slot })
        } else {
            *at = Progress::Fired;
            None
        }
    }
}

/// `percent` of `open` lots, rounded down, but at least one lot.
pub(crate) fn close_size(open: u64, percent: u8) -> u64 {
    let lots = u64::try_from(u128::from(open) * u128::from(percent) / 100).expect("fits");
    lots.max(1).min(open)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BTC: AssetId = 1;
    const SOL: AssetId = 2;

    fn close_sol_if_btc_below(level: f64, percent: u8) -> CrossOrder {
        CrossOrder {
            id: "btc-sol".into(),
            reference: BTC,
            when: When::AtOrBelow,
            level_usd: level,
            target: SOL,
            side: PositionSide::Long,
            action: Action::Close { percent },
        }
    }

    fn armed(order: CrossOrder) -> CrossMarket {
        let mut m = CrossMarket::default();
        m.arm(order).unwrap();
        m
    }

    fn fired_id(steps: &[(String, Step)]) -> u128 {
        match steps {
            [
                (
                    _,
                    Step::Fired {
                        client_order_id, ..
                    },
                ),
            ] => *client_order_id,
            other => panic!("expected one firing, got {other:?}"),
        }
    }

    #[test]
    fn it_fires_once_at_the_level_and_ignores_the_target_market() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 100));
        assert_eq!(m.on_mark(BTC, 10, 45_700.01), vec![]);
        // SOL's mark never fires a BTC-referenced order, whatever it is.
        assert_eq!(m.on_mark(SOL, 11, 1.0), vec![]);
        let fired = m.on_mark(BTC, 12, 45_700.0);
        assert_eq!(
            fired,
            vec![(
                "btc-sol".to_string(),
                Step::Fired {
                    slot: 12,
                    mark_usd: 45_700.0,
                    level_usd: 45_700.0,
                    client_order_id: fired_id(&fired),
                }
            )]
        );
        assert_eq!(m.on_mark(BTC, 13, 45_600.0), vec![]);
        assert_eq!(m.on_mark(BTC, 14, 45_700.0), vec![]);
    }

    #[test]
    fn the_client_order_id_is_the_first_16_bytes_of_the_firing_id() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 100));
        let id = fired_id(&m.on_mark(BTC, 12, 45_000.0));
        // Python: int.from_bytes(sha256(b"btc-sol" + (1).to_bytes(8, "little")).digest()[:16],
        // "little").
        assert_eq!(id, 223_535_896_513_229_444_500_998_065_776_825_528_818);
    }

    #[test]
    fn a_read_while_a_close_is_out_sends_nothing() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 50));
        m.on_mark(BTC, 12, 45_650.0);
        assert!(matches!(
            m.on_position("btc-sol", 13, 1_811, 5_580).unwrap()[..],
            [Step::Close { base_lots: 905, .. }]
        ));
        // The first IOC hasn't landed, so the position still reads 1,811. A second close of
        // 905 would fill too (Phoenix doesn't dedupe client order ids) and leave 1 lot.
        assert_eq!(m.on_position("btc-sol", 14, 1_811, 5_580), None);
        assert_eq!(m.on_position("btc-sol", 15, 1_811, 5_580), None);
    }

    #[test]
    fn a_read_older_than_the_settled_close_is_ignored() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 50));
        m.on_mark(BTC, 12, 45_650.0);
        m.on_position("btc-sol", 13, 1_811, 5_580);
        m.close_settled("btc-sol", 20);
        // A lagging RPC answers from before the close landed.
        assert_eq!(m.on_position("btc-sol", 19, 1_811, 5_580), None);
        assert_eq!(
            m.on_position("btc-sol", 20, 906, 5_580),
            Some(vec![Step::Done { slot: 20 }])
        );
    }

    #[test]
    fn settling_at_an_older_slot_does_not_let_the_pre_close_read_back_in() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 50));
        m.on_mark(BTC, 12, 45_650.0);
        m.on_position("btc-sol", 13, 1_811, 5_580);
        m.close_settled("btc-sol", 10);
        // Slot 13's read is the one the close was sized from: it can't show the close.
        assert_eq!(m.on_position("btc-sol", 13, 1_811, 5_580), None);
        assert_eq!(
            m.on_position("btc-sol", 14, 906, 5_580),
            Some(vec![Step::Done { slot: 14 }])
        );
    }

    #[test]
    fn a_close_that_didnt_fill_is_retried_after_it_settles() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 100));
        let id = fired_id(&m.on_mark(BTC, 12, 45_650.0));
        m.on_position("btc-sol", 13, 1_811, 5_580);
        m.close_settled("btc-sol", 14);
        assert_eq!(
            m.on_position("btc-sol", 14, 1_811, 5_580),
            Some(vec![Step::Close {
                slot: 14,
                base_lots: 1_811,
                client_order_id: id
            }])
        );
    }

    #[test]
    fn lots_added_after_the_firing_are_closed_down_to_the_same_leave() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 50));
        m.on_mark(BTC, 12, 45_650.0);
        m.on_position("btc-sol", 13, 1_000, 5_580);
        m.close_settled("btc-sol", 14);
        // Half of 1,000 leaves 500. The close filled, then the trader bought 300 more.
        assert!(matches!(
            m.on_position("btc-sol", 14, 800, 5_580).unwrap()[..],
            [Step::Close { base_lots: 300, .. }]
        ));
    }

    #[test]
    fn an_above_order_fires_at_or_above() {
        let mut m = armed(CrossOrder {
            when: When::AtOrAbove,
            ..close_sol_if_btc_below(46_100.0, 100)
        });
        assert_eq!(m.on_mark(BTC, 1, 46_099.99), vec![]);
        assert_eq!(m.on_mark(BTC, 2, 46_100.0).len(), 1);
    }

    #[test]
    fn a_full_close_sends_the_whole_position_then_is_done_when_flat() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 100));
        let id = fired_id(&m.on_mark(BTC, 12, 45_650.0));
        assert_eq!(m.pending(), vec!["btc-sol".to_string()]);
        assert_eq!(
            m.on_position("btc-sol", 13, 1_811, 5_580),
            Some(vec![Step::Close {
                slot: 13,
                base_lots: 1_811,
                client_order_id: id
            }])
        );
        m.close_settled("btc-sol", 20);
        assert_eq!(
            m.on_position("btc-sol", 20, 0, 5_580),
            Some(vec![Step::Done { slot: 20 }])
        );
        assert_eq!(m.pending(), Vec::<String>::new());
        assert_eq!(m.on_position("btc-sol", 21, 0, 5_580), None);
    }

    #[test]
    fn a_partial_close_leaves_its_share_and_a_retry_closes_only_the_rest() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 50));
        let id = fired_id(&m.on_mark(BTC, 12, 45_650.0));
        // Half of 1,811 is 905 (rounded down), leaving 906.
        assert_eq!(
            m.on_position("btc-sol", 13, 1_811, 5_580),
            Some(vec![Step::Close {
                slot: 13,
                base_lots: 905,
                client_order_id: id
            }])
        );
        // The IOC filled 600 of the 905: the retry asks for 305, not half of 1,211.
        m.close_settled("btc-sol", 14);
        assert_eq!(
            m.on_position("btc-sol", 14, 1_211, 5_580),
            Some(vec![Step::Close {
                slot: 14,
                base_lots: 305,
                client_order_id: id
            }])
        );
        m.close_settled("btc-sol", 15);
        assert_eq!(
            m.on_position("btc-sol", 15, 906, 5_580),
            Some(vec![Step::Done { slot: 15 }])
        );
    }

    #[test]
    fn a_duplicate_read_after_the_fill_sends_nothing_more() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 50));
        m.on_mark(BTC, 12, 45_650.0);
        m.on_position("btc-sol", 13, 1_000, 5_580);
        m.close_settled("btc-sol", 14);
        // Someone else closed more than our share before our read: we're done, not buying.
        assert_eq!(
            m.on_position("btc-sol", 14, 100, 5_580),
            Some(vec![Step::Done { slot: 14 }])
        );
    }

    #[test]
    fn a_flat_or_flipped_target_at_firing_is_left_alone() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 100));
        m.on_mark(BTC, 12, 45_650.0);
        // The long became a short before the firing was acted on: a long's close never buys.
        assert_eq!(
            m.on_position("btc-sol", 13, -400, 5_580),
            Some(vec![Step::Flat { slot: 13 }])
        );
        assert_eq!(m.on_position("btc-sol", 14, 400, 5_580), None);
    }

    #[test]
    fn a_short_target_closes_its_short_lots() {
        let mut m = armed(CrossOrder {
            side: PositionSide::Short,
            ..close_sol_if_btc_below(45_700.0, 100)
        });
        let id = fired_id(&m.on_mark(BTC, 12, 45_650.0));
        assert_eq!(
            m.on_position("btc-sol", 13, -4_646, 5_580),
            Some(vec![Step::Close {
                slot: 13,
                base_lots: 4_646,
                client_order_id: id
            }])
        );
    }

    #[test]
    fn a_one_percent_close_of_a_small_position_is_still_one_lot() {
        assert_eq!(close_size(50, 1), 1);
        assert_eq!(close_size(1_811, 1), 18);
        assert_eq!(close_size(1_811, 100), 1_811);
    }

    #[test]
    fn a_stop_action_places_the_stop_and_is_done_when_it_lands() {
        let mut m = armed(CrossOrder {
            action: Action::Stop { trigger: 5_560 },
            ..close_sol_if_btc_below(45_700.0, 100)
        });
        let id = fired_id(&m.on_mark(BTC, 12, 45_650.0));
        assert_eq!(
            m.on_position("btc-sol", 13, 1_811, 5_580),
            Some(vec![Step::PlaceStop {
                slot: 13,
                trigger: 5_560,
                client_order_id: id
            }])
        );
        // Out in flight: reads don't place it twice.
        assert_eq!(m.on_position("btc-sol", 14, 1_811, 5_580), None);
        // It failed: the next read places it again.
        assert_eq!(m.stop_placed("btc-sol", 15, false), None);
        assert_eq!(
            m.on_position("btc-sol", 16, 1_811, 5_581),
            Some(vec![Step::PlaceStop {
                slot: 16,
                trigger: 5_560,
                client_order_id: id
            }])
        );
        assert_eq!(
            m.stop_placed("btc-sol", 17, true),
            Some(Step::Done { slot: 17 })
        );
        assert_eq!(m.pending(), Vec::<String>::new());
    }

    #[test]
    fn a_stop_already_through_the_target_mark_closes_instead() {
        let mut m = armed(CrossOrder {
            action: Action::Stop { trigger: 5_560 },
            ..close_sol_if_btc_below(45_700.0, 100)
        });
        let id = fired_id(&m.on_mark(BTC, 12, 45_650.0));
        assert_eq!(
            m.on_position("btc-sol", 13, 1_811, 5_560),
            Some(vec![
                Step::Breached {
                    slot: 13,
                    mark: 5_560,
                    trigger: 5_560
                },
                Step::Close {
                    slot: 13,
                    base_lots: 1_811,
                    client_order_id: id
                }
            ])
        );
        // A short's stop is through when the mark is at or above it.
        let mut m = armed(CrossOrder {
            side: PositionSide::Short,
            action: Action::Stop { trigger: 5_600 },
            ..close_sol_if_btc_below(45_700.0, 100)
        });
        m.on_mark(BTC, 12, 45_650.0);
        assert!(matches!(
            m.on_position("btc-sol", 13, -10, 5_601).unwrap()[0],
            Step::Breached { .. }
        ));
    }

    #[test]
    fn bad_orders_are_refused() {
        let mut m = CrossMarket::default();
        let base = close_sol_if_btc_below(45_700.0, 100);
        assert_eq!(
            m.arm(CrossOrder {
                target: BTC,
                ..base.clone()
            }),
            Err(ConfigError::SameMarket)
        );
        for level in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                m.arm(CrossOrder {
                    level_usd: level,
                    ..base.clone()
                }),
                Err(ConfigError::LevelNotPositive)
            );
        }
        for percent in [0, 101] {
            assert_eq!(
                m.arm(close_sol_if_btc_below(45_700.0, percent)),
                Err(ConfigError::PercentOutOfRange)
            );
        }
        assert_eq!(
            m.arm(CrossOrder {
                action: Action::Stop { trigger: 0 },
                ..base.clone()
            }),
            Err(ConfigError::ZeroStop)
        );
        m.arm(base.clone()).unwrap();
        assert_eq!(m.arm(base), Err(ConfigError::DuplicateId));
    }

    #[test]
    fn a_read_before_firing_does_nothing() {
        let mut m = armed(close_sol_if_btc_below(45_700.0, 100));
        assert_eq!(m.on_position("btc-sol", 1, 1_811, 5_580), None);
        assert_eq!(m.on_position("unknown", 1, 1_811, 5_580), None);
    }
}
