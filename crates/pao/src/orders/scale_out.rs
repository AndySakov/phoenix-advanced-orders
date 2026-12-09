//! Scale-out: take profit in chunks at price levels, e.g. "sell 30% of my SOL long at 150,
//! 30% at 160 and the rest at 175". Each level fires once, on the position's own mark.
//!
//! Chunks are fixed at arming, in base lots, from the position then (the basis): level `k`
//! closes the cumulative percent up to `k` minus the cumulative percent before it, rounded
//! down, so levels adding up to 100 close exactly the basis and never a lot more.
//!
//! A firing adds its chunk to what the order owes. Position reads close what is owed with
//! reduce-only IOCs, never more than the position. One close is out at a time: reads are
//! ignored until the caller settles it ([`ScaleOut::close_settled`]), and so are reads older
//! than the slot it settled at. The first fresh read after a settle counts the fill as the
//! drop from the read the close was sized from, capped at what was sent, and only the rest
//! stays owed. So a retry after a partial fill closes only the remainder, lots the trader adds
//! are left alone, and a long's close never buys.

use std::collections::BTreeMap;

use triggers::{AssetId, Book, Kind, Order, State};

use crate::trailing::PositionSide;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub price_usd: f64,
    /// Percent (1..=100) of the basis this level closes.
    pub percent: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScaleOutOrder {
    pub id: String,
    pub asset: AssetId,
    /// The position's side when the order was armed: levels take profit above a long's mark
    /// and below a short's.
    pub side: PositionSide,
    /// The position's size in base lots when the order was armed.
    pub basis_lots: u64,
    pub levels: Vec<Level>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    NoLevels,
    PriceNotPositive,
    PercentOutOfRange,
    /// The levels add up to more than 100 percent.
    OverHundred,
    DuplicatePrice,
    FlatBasis,
    DuplicateId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Level `level` (index in nearest-first order) fired; its chunk is now owed.
    Fired {
        slot: u64,
        level: usize,
        mark_usd: f64,
        level_usd: f64,
        chunk_lots: u64,
        client_order_id: u128,
    },
    /// Send a reduce-only IOC for `base_lots`.
    Close {
        slot: u64,
        base_lots: u64,
        client_order_id: u128,
    },
    /// Everything owed so far is closed. With `levels_left == 0` the order is done.
    Taken { slot: u64, levels_left: usize },
    /// The position is flat or flipped while lots were owed: the order is done and its
    /// remaining levels are cancelled.
    Flat { slot: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sent {
    sized_open: u64,
    lots: u64,
    settled: bool,
}

#[derive(Clone, Debug)]
struct Run {
    order: ScaleOutOrder,
    /// Chunk per level, nearest-first, in base lots.
    chunks: Vec<u64>,
    fired: Vec<bool>,
    owed: u64,
    client_order_id: u128,
    sent: Option<Sent>,
    fresh_from: u64,
    /// A level fired or a close settled since the last `Taken`.
    report: bool,
    done: bool,
}

impl Run {
    fn levels_left(&self) -> usize {
        self.fired.iter().filter(|f| !**f).count()
    }
}

#[derive(Default)]
pub struct ScaleOut {
    book: Book,
    runs: BTreeMap<String, Run>,
}

fn level_id(id: &str, k: usize) -> String {
    format!("{id}#{k}")
}

impl ScaleOut {
    /// Arms `order`, sorting its levels nearest-first (ascending for a long, descending for
    /// a short). Returns the chunk per level in that order.
    pub fn arm(&mut self, mut order: ScaleOutOrder) -> Result<Vec<u64>, ConfigError> {
        if order.levels.is_empty() {
            return Err(ConfigError::NoLevels);
        }
        if order.basis_lots == 0 {
            return Err(ConfigError::FlatBasis);
        }
        if self.runs.contains_key(&order.id) {
            return Err(ConfigError::DuplicateId);
        }
        let mut total = 0u32;
        for l in &order.levels {
            if !(l.price_usd.is_finite() && l.price_usd > 0.0) {
                return Err(ConfigError::PriceNotPositive);
            }
            if l.percent == 0 || l.percent > 100 {
                return Err(ConfigError::PercentOutOfRange);
            }
            total += u32::from(l.percent);
        }
        if total > 100 {
            return Err(ConfigError::OverHundred);
        }
        order.levels.sort_by(|a, b| match order.side {
            PositionSide::Long => a.price_usd.total_cmp(&b.price_usd),
            PositionSide::Short => b.price_usd.total_cmp(&a.price_usd),
        });
        if order
            .levels
            .windows(2)
            .any(|w| w[0].price_usd == w[1].price_usd)
        {
            return Err(ConfigError::DuplicatePrice);
        }
        let basis = u128::from(order.basis_lots);
        let mut cumulative = 0u128;
        let chunks: Vec<u64> = order
            .levels
            .iter()
            .map(|l| {
                let before = basis * cumulative / 100;
                cumulative += u128::from(l.percent);
                u64::try_from(basis * cumulative / 100 - before).expect("at most the basis")
            })
            .collect();
        // The book only uses the kind for direction: TakeProfit fires at or above the level,
        // StopLoss at or below.
        let kind = match order.side {
            PositionSide::Long => Kind::TakeProfit,
            PositionSide::Short => Kind::StopLoss,
        };
        for (k, l) in order.levels.iter().enumerate() {
            self.book.insert(Order {
                order_id: level_id(&order.id, k),
                account_id: order.id.clone(),
                asset_id: order.asset,
                kind,
                level_usd: l.price_usd,
                expires_at_ms: 0,
                state: State::Open,
                firing_count: 0,
            });
        }
        let n = order.levels.len();
        self.runs.insert(
            order.id.clone(),
            Run {
                order,
                chunks: chunks.clone(),
                fired: vec![false; n],
                owed: 0,
                client_order_id: 0,
                sent: None,
                fresh_from: 0,
                report: false,
                done: false,
            },
        );
        Ok(chunks)
    }

    /// Which of `id`'s levels fired, nearest-first.
    pub fn fired(&self, id: &str) -> Vec<bool> {
        self.runs.get(id).map_or_else(Vec::new, |r| r.fired.clone())
    }

    /// Takes back the levels of `id` an earlier run saw fire: they never fire again.
    pub fn recall_fired(&mut self, id: &str, fired: &[bool]) {
        let Some(run) = self.runs.get_mut(id) else {
            return;
        };
        let mut gone = Vec::new();
        for (k, f) in fired.iter().enumerate().take(run.fired.len()) {
            if *f {
                run.fired[k] = true;
                gone.push(level_id(id, k));
            }
        }
        run.done = run.levels_left() == 0;
        for l in gone {
            self.book.set_state(&l, State::Filled);
        }
    }

    /// `id`'s chunk per level, nearest-first, as [`ScaleOut::shrink_to`] left them.
    pub fn chunks(&self, id: &str) -> Vec<u64> {
        self.runs
            .get(id)
            .map_or_else(Vec::new, |r| r.chunks.clone())
    }

    /// Takes back the chunks of `id` an earlier run had, if they are one per level.
    pub fn recall_chunks(&mut self, id: &str, chunks: &[u64]) {
        if let Some(run) = self.runs.get_mut(id)
            && run.chunks.len() == chunks.len()
        {
            run.chunks = chunks.to_vec();
        }
    }

    pub fn order(&self, id: &str) -> Option<&ScaleOutOrder> {
        self.runs.get(id).map(|r| &r.order)
    }

    /// The levels of `id` that haven't fired: (index nearest-first, price, chunk lots).
    pub fn unfired(&self, id: &str) -> Vec<(usize, f64, u64)> {
        self.runs.get(id).map_or_else(Vec::new, |r| {
            r.order
                .levels
                .iter()
                .zip(&r.chunks)
                .enumerate()
                .filter(|(k, _)| !r.fired[*k])
                .map(|(k, (l, c))| (k, l.price_usd, *c))
                .collect()
        })
    }

    /// Scales `id`'s unfired chunks down to `open` lots in all, keeping their proportions, when
    /// they add up to more: a level that fires after the position shrank closes its share of
    /// what is left, not of what was there. Only between firings (nothing owed, no close out).
    /// Returns whether the chunks changed.
    pub fn shrink_to(&mut self, id: &str, open: u64) -> bool {
        let Some(run) = self.runs.get_mut(id) else {
            return false;
        };
        if run.done || run.owed > 0 || run.sent.is_some() {
            return false;
        }
        let unfired: u128 = run
            .chunks
            .iter()
            .zip(&run.fired)
            .filter(|(_, f)| !**f)
            .map(|(c, _)| u128::from(*c))
            .sum();
        let open = u128::from(open);
        if unfired <= open {
            return false;
        }
        let mut cumulative = 0u128;
        for (c, _) in run.chunks.iter_mut().zip(&run.fired).filter(|(_, f)| !**f) {
            let before = open * cumulative / unfired;
            cumulative += u128::from(*c);
            *c = u64::try_from(open * cumulative / unfired - before).expect("at most open");
        }
        true
    }

    /// Ids of orders that owe lots or have a close out, in id order.
    pub fn pending(&self) -> Vec<String> {
        self.runs
            .iter()
            .filter(|(_, r)| !r.done && (r.owed > 0 || r.sent.is_some()))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Takes a mark of `asset_id` and returns `(order id, Fired)` for each level it fires,
    /// nearest level first.
    pub fn on_mark(&mut self, asset_id: AssetId, slot: u64, mark_usd: f64) -> Vec<(String, Step)> {
        let mut out = Vec::new();
        for f in self.book.on_price(asset_id, mark_usd, slot, 0) {
            let (id, k) = f
                .order_id
                .rsplit_once('#')
                .and_then(|(id, k)| Some((id.to_string(), k.parse::<usize>().ok()?)))
                .expect("the book holds only level ids");
            let run = self.runs.get_mut(&id).expect("armed");
            if run.done {
                continue;
            }
            let client_order_id = u128::from_le_bytes(
                f.firing_id[..16]
                    .try_into()
                    .expect("a firing id is 32 bytes"),
            );
            run.fired[k] = true;
            run.owed += run.chunks[k];
            run.client_order_id = client_order_id;
            run.report = true;
            out.push((
                id,
                Step::Fired {
                    slot,
                    level: k,
                    mark_usd,
                    level_usd: f.level_usd,
                    chunk_lots: run.chunks[k],
                    client_order_id,
                },
            ));
        }
        out
    }

    /// Takes the position (signed base lots) read at `slot`. `None` if nothing is owed, a
    /// close is out, the read is older than the last settled close, or the order is done.
    pub fn on_position(&mut self, id: &str, slot: u64, base_lots: i64) -> Option<Vec<Step>> {
        let run = self.runs.get_mut(id)?;
        if run.done || slot < run.fresh_from {
            return None;
        }
        let open = match run.order.side {
            PositionSide::Long => base_lots.max(0).unsigned_abs(),
            PositionSide::Short => base_lots.min(0).unsigned_abs(),
        };
        match run.sent {
            Some(Sent { settled: false, .. }) => return None,
            Some(Sent {
                sized_open, lots, ..
            }) => {
                let filled = sized_open.saturating_sub(open).min(lots);
                run.owed -= filled.min(run.owed);
                run.sent = None;
            }
            None => {}
        }
        if run.owed == 0 {
            if !std::mem::take(&mut run.report) {
                return None;
            }
            let levels_left = run.levels_left();
            if levels_left == 0 {
                self.finish(id);
            }
            return Some(vec![Step::Taken { slot, levels_left }]);
        }
        if open == 0 {
            self.finish(id);
            return Some(vec![Step::Flat { slot }]);
        }
        let lots = run.owed.min(open);
        run.sent = Some(Sent {
            sized_open: open,
            lots,
            settled: false,
        });
        run.fresh_from = slot;
        Some(vec![Step::Close {
            slot,
            base_lots: lots,
            client_order_id: run.client_order_id,
        }])
    }

    /// The close transaction for `id` finished at `slot`, filled or not. The next read at or
    /// after `slot`, and after the read the close was sized from, counts what filled.
    pub fn close_settled(&mut self, id: &str, slot: u64) {
        if let Some(run) = self.runs.get_mut(id)
            && let Some(sent) = run.sent.as_mut()
            && !sent.settled
        {
            sent.settled = true;
            run.report = true;
            run.fresh_from = slot.max(run.fresh_from.saturating_add(1));
        }
    }

    /// The level that just fired has a native take-profit leg that Phoenix's keeper fills.
    /// Its fill counts like a settled close sized from `open` lots: reads before `due` are
    /// ignored, and the first read at or after it counts the drop as filled (capped at what is
    /// owed), so the IOC backstop closes only what the keeper left.
    pub fn keeper_fills(&mut self, id: &str, open: u64, due: u64) {
        let Some(run) = self.runs.get_mut(id) else {
            return;
        };
        if run.done || run.owed == 0 {
            return;
        }
        run.sent = Some(match run.sent {
            Some(sent) => Sent {
                lots: run.owed,
                ..sent
            },
            None => Sent {
                sized_open: open,
                lots: run.owed,
                settled: true,
            },
        });
        run.fresh_from = run.fresh_from.max(due);
    }

    fn finish(&mut self, id: &str) {
        let Some(run) = self.runs.get_mut(id) else {
            return;
        };
        run.done = true;
        run.owed = 0;
        for k in 0..run.fired.len() {
            self.book.set_state(&level_id(id, k), State::Filled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOL: AssetId = 2;
    const BTC: AssetId = 1;

    fn ladder(side: PositionSide, basis_lots: u64, levels: &[(f64, u8)]) -> ScaleOutOrder {
        ScaleOutOrder {
            id: "sol-ladder".into(),
            asset: SOL,
            side,
            basis_lots,
            levels: levels
                .iter()
                .map(|&(price_usd, percent)| Level { price_usd, percent })
                .collect(),
        }
    }

    fn armed(order: ScaleOutOrder) -> ScaleOut {
        let mut s = ScaleOut::default();
        s.arm(order).unwrap();
        s
    }

    fn close_lots(steps: Option<Vec<Step>>) -> u64 {
        match steps.as_deref() {
            Some([Step::Close { base_lots, .. }]) => *base_lots,
            other => panic!("expected one close, got {other:?}"),
        }
    }

    #[test]
    fn shrinking_scales_the_unfired_chunks_to_the_position_between_firings_only() {
        let mut s = armed(ladder(
            PositionSide::Long,
            100,
            &[(150.0, 30), (160.0, 30), (175.0, 40)],
        ));
        assert!(
            !s.shrink_to("sol-ladder", 100),
            "not more than the position"
        );
        assert!(s.shrink_to("sol-ladder", 50));
        assert_eq!(
            s.unfired("sol-ladder")
                .iter()
                .map(|&(_, _, c)| c)
                .collect::<Vec<_>>(),
            vec![15, 15, 20]
        );
        s.on_mark(SOL, 10, 150.0);
        assert!(!s.shrink_to("sol-ladder", 10), "a level's lots are owed");
        assert_eq!(close_lots(s.on_position("sol-ladder", 11, 50)), 15);
        s.close_settled("sol-ladder", 12);
        s.on_position("sol-ladder", 12, 35);
        assert!(s.shrink_to("sol-ladder", 7));
        assert_eq!(
            s.unfired("sol-ladder")
                .iter()
                .map(|&(_, _, c)| c)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
    }

    #[test]
    fn chunks_are_cumulative_so_a_hundred_percent_closes_exactly_the_basis() {
        let mut s = ScaleOut::default();
        let chunks = s
            .arm(ladder(
                PositionSide::Long,
                10,
                &[(175.0, 34), (150.0, 33), (160.0, 33)],
            ))
            .unwrap();
        // Nearest first for a long: 150 (33%), 160 (33%), 175 (34%). Floors of 3.3, 6.6, 10.
        assert_eq!(chunks, vec![3, 3, 4]);
        assert_eq!(
            s.order("sol-ladder").unwrap().levels[0],
            Level {
                price_usd: 150.0,
                percent: 33
            }
        );
    }

    #[test]
    fn each_level_fires_once_nearest_first_and_only_on_its_own_market() {
        let mut s = armed(ladder(
            PositionSide::Long,
            1_000,
            &[(150.0, 30), (160.0, 30)],
        ));
        assert_eq!(s.on_mark(SOL, 1, 149.99), vec![]);
        assert_eq!(s.on_mark(BTC, 2, 1_000_000.0), vec![]);
        let fired = s.on_mark(SOL, 3, 150.0);
        assert!(matches!(
            fired[..],
            [(
                _,
                Step::Fired {
                    level: 0,
                    chunk_lots: 300,
                    ..
                }
            )]
        ));
        assert_eq!(s.on_mark(SOL, 4, 151.0), vec![]);
        assert_eq!(s.on_mark(SOL, 5, 149.0), vec![]);
        assert_eq!(s.on_mark(SOL, 6, 150.0), vec![]);
        // A gap through the second level fires it alone.
        let fired = s.on_mark(SOL, 7, 170.0);
        assert!(matches!(fired[..], [(_, Step::Fired { level: 1, .. })]));
        assert_eq!(s.on_mark(SOL, 8, 170.0), vec![]);
    }

    #[test]
    fn a_gap_through_two_levels_fires_both_and_closes_their_chunks_in_one_ioc() {
        let mut s = armed(ladder(
            PositionSide::Long,
            1_000,
            &[(150.0, 30), (160.0, 30)],
        ));
        let fired = s.on_mark(SOL, 3, 165.0);
        assert_eq!(fired.len(), 2);
        assert_eq!(close_lots(s.on_position("sol-ladder", 4, 1_000)), 600);
    }

    #[test]
    fn a_short_takes_profit_below_its_mark() {
        let mut s = armed(ladder(
            PositionSide::Short,
            500,
            &[(120.0, 50), (110.0, 50)],
        ));
        assert_eq!(s.on_mark(SOL, 1, 120.01), vec![]);
        assert!(matches!(
            s.on_mark(SOL, 2, 120.0)[..],
            [(
                _,
                Step::Fired {
                    level: 0,
                    level_usd: 120.0,
                    ..
                }
            )]
        ));
        assert_eq!(close_lots(s.on_position("sol-ladder", 3, -500)), 250);
    }

    #[test]
    fn a_read_before_any_level_fires_does_nothing() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 50)]));
        assert_eq!(s.on_position("sol-ladder", 1, 1_000), None);
        assert_eq!(s.on_position("unknown", 1, 1_000), None);
        assert_eq!(s.pending(), Vec::<String>::new());
    }

    #[test]
    fn a_read_while_a_close_is_out_sends_nothing() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 50)]));
        s.on_mark(SOL, 1, 150.0);
        assert_eq!(close_lots(s.on_position("sol-ladder", 2, 1_000)), 500);
        assert_eq!(s.on_position("sol-ladder", 3, 1_000), None);
        assert_eq!(s.pending(), vec!["sol-ladder".to_string()]);
    }

    #[test]
    fn a_read_older_than_the_settled_close_is_ignored() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 50)]));
        s.on_mark(SOL, 1, 150.0);
        s.on_position("sol-ladder", 2, 1_000);
        s.close_settled("sol-ladder", 10);
        assert_eq!(s.on_position("sol-ladder", 9, 1_000), None);
        assert_eq!(
            s.on_position("sol-ladder", 10, 500),
            Some(vec![Step::Taken {
                slot: 10,
                levels_left: 0
            }])
        );
        assert_eq!(s.on_position("sol-ladder", 11, 500), None);
        assert_eq!(s.pending(), Vec::<String>::new());
    }

    #[test]
    fn settling_at_an_older_slot_does_not_let_the_pre_close_read_back_in() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 50)]));
        s.on_mark(SOL, 1, 150.0);
        s.on_position("sol-ladder", 5, 1_000);
        s.close_settled("sol-ladder", 3);
        assert_eq!(s.on_position("sol-ladder", 5, 1_000), None);
        assert!(matches!(
            s.on_position("sol-ladder", 6, 500).as_deref(),
            Some([Step::Taken { .. }])
        ));
    }

    #[test]
    fn a_partial_fill_is_retried_for_the_remainder_only() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 50)]));
        s.on_mark(SOL, 1, 150.0);
        assert_eq!(close_lots(s.on_position("sol-ladder", 2, 1_000)), 500);
        // The IOC filled 320 of 500: the retry asks for 180, not half of 680.
        s.close_settled("sol-ladder", 3);
        assert_eq!(close_lots(s.on_position("sol-ladder", 3, 680)), 180);
        s.close_settled("sol-ladder", 4);
        assert_eq!(
            s.on_position("sol-ladder", 4, 500),
            Some(vec![Step::Taken {
                slot: 4,
                levels_left: 0
            }])
        );
    }

    #[test]
    fn a_close_that_did_not_fill_is_retried_whole() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 50)]));
        s.on_mark(SOL, 1, 150.0);
        s.on_position("sol-ladder", 2, 1_000);
        s.close_settled("sol-ladder", 3);
        assert_eq!(close_lots(s.on_position("sol-ladder", 3, 1_000)), 500);
    }

    #[test]
    fn lots_the_trader_adds_are_left_alone() {
        let mut s = armed(ladder(
            PositionSide::Long,
            1_000,
            &[(150.0, 50), (160.0, 50)],
        ));
        s.on_mark(SOL, 1, 150.0);
        s.on_position("sol-ladder", 2, 1_000);
        s.close_settled("sol-ladder", 3);
        // Our 500 filled, then the trader bought 300 more: 800. Nothing more to close now.
        assert_eq!(
            s.on_position("sol-ladder", 3, 500),
            Some(vec![Step::Taken {
                slot: 3,
                levels_left: 1
            }])
        );
        assert_eq!(s.on_position("sol-ladder", 4, 800), None);
        // The next level closes its own chunk of the basis, not half of 800.
        s.on_mark(SOL, 5, 160.0);
        assert_eq!(close_lots(s.on_position("sol-ladder", 6, 800)), 500);
    }

    #[test]
    fn a_position_smaller_than_the_chunk_is_closed_but_never_flipped() {
        let mut s = armed(ladder(PositionSide::Long, 1_000, &[(150.0, 80)]));
        s.on_mark(SOL, 1, 150.0);
        // The trader closed most of it by hand: 200 left, 800 owed. Close 200, not 800.
        assert_eq!(close_lots(s.on_position("sol-ladder", 2, 200)), 200);
        s.close_settled("sol-ladder", 3);
        assert_eq!(
            s.on_position("sol-ladder", 3, 0),
            Some(vec![Step::Flat { slot: 3 }])
        );
        assert_eq!(s.pending(), Vec::<String>::new());
    }

    #[test]
    fn a_flipped_position_is_left_alone_and_the_ladder_is_cancelled() {
        let mut s = armed(ladder(
            PositionSide::Long,
            1_000,
            &[(150.0, 50), (160.0, 50)],
        ));
        s.on_mark(SOL, 1, 150.0);
        assert_eq!(
            s.on_position("sol-ladder", 2, -400),
            Some(vec![Step::Flat { slot: 2 }])
        );
        assert_eq!(s.on_mark(SOL, 3, 160.0), vec![]);
        assert_eq!(s.on_position("sol-ladder", 4, 400), None);
    }

    #[test]
    fn a_level_whose_chunk_rounds_to_zero_reports_without_a_close() {
        let mut s = armed(ladder(PositionSide::Long, 3, &[(150.0, 10), (160.0, 90)]));
        s.on_mark(SOL, 1, 150.0);
        assert_eq!(
            s.on_position("sol-ladder", 2, 3),
            Some(vec![Step::Taken {
                slot: 2,
                levels_left: 1
            }])
        );
        s.on_mark(SOL, 3, 160.0);
        assert_eq!(close_lots(s.on_position("sol-ladder", 4, 3)), 3);
    }

    #[test]
    fn the_client_order_id_is_the_latest_firing() {
        let mut s = armed(ladder(
            PositionSide::Long,
            1_000,
            &[(150.0, 50), (160.0, 50)],
        ));
        let id = |f: &[(String, Step)]| match f {
            [
                (
                    _,
                    Step::Fired {
                        client_order_id, ..
                    },
                ),
            ] => *client_order_id,
            other => panic!("{other:?}"),
        };
        let first = id(&s.on_mark(SOL, 1, 150.0));
        let second = id(&s.on_mark(SOL, 2, 160.0));
        assert_ne!(first, second);
        assert!(matches!(
            s.on_position("sol-ladder", 3, 1_000).as_deref(),
            Some([Step::Close { client_order_id, base_lots: 1_000, .. }]) if *client_order_id == second
        ));
    }

    #[test]
    fn a_keeper_fill_of_the_native_leg_is_counted_and_the_backstop_closes_only_the_rest() {
        for (after, backstop) in [(500, None), (700, Some(200)), (1_000, Some(500))] {
            let mut s = armed(ladder(
                PositionSide::Long,
                1_000,
                &[(150.0, 50), (160.0, 50)],
            ));
            s.on_mark(SOL, 1, 150.0);
            s.keeper_fills("sol-ladder", 1_000, 21);
            assert_eq!(s.on_position("sol-ladder", 20, 1_000), None);
            let steps = s.on_position("sol-ladder", 21, after);
            match backstop {
                None => assert_eq!(
                    steps,
                    Some(vec![Step::Taken {
                        slot: 21,
                        levels_left: 1
                    }])
                ),
                Some(lots) => assert_eq!(close_lots(steps), lots),
            }
        }
    }

    #[test]
    fn a_keeper_fill_during_a_close_is_not_closed_twice() {
        let mut s = armed(ladder(
            PositionSide::Long,
            1_000,
            &[(150.0, 50), (160.0, 50)],
        ));
        s.on_mark(SOL, 1, 150.0);
        assert_eq!(close_lots(s.on_position("sol-ladder", 2, 1_000)), 500);
        // The second level fires while the first close is out; its keeper fills 500 too.
        s.on_mark(SOL, 3, 160.0);
        s.keeper_fills("sol-ladder", 1_000, 23);
        s.close_settled("sol-ladder", 4);
        assert_eq!(s.on_position("sol-ladder", 22, 500), None);
        assert_eq!(
            s.on_position("sol-ladder", 24, 0),
            Some(vec![Step::Taken {
                slot: 24,
                levels_left: 0
            }])
        );
    }

    #[test]
    fn bad_ladders_are_refused() {
        let mut s = ScaleOut::default();
        let long = |levels: &[(f64, u8)]| ladder(PositionSide::Long, 1_000, levels);
        assert_eq!(s.arm(long(&[])), Err(ConfigError::NoLevels));
        for p in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(s.arm(long(&[(p, 10)])), Err(ConfigError::PriceNotPositive));
        }
        for pct in [0, 101] {
            assert_eq!(
                s.arm(long(&[(150.0, pct)])),
                Err(ConfigError::PercentOutOfRange)
            );
        }
        assert_eq!(
            s.arm(long(&[(150.0, 60), (160.0, 41)])),
            Err(ConfigError::OverHundred)
        );
        assert_eq!(
            s.arm(long(&[(150.0, 10), (150.0, 10)])),
            Err(ConfigError::DuplicatePrice)
        );
        assert_eq!(
            s.arm(ladder(PositionSide::Long, 0, &[(150.0, 10)])),
            Err(ConfigError::FlatBasis)
        );
        s.arm(long(&[(150.0, 10)])).unwrap();
        assert_eq!(s.arm(long(&[(150.0, 10)])), Err(ConfigError::DuplicateId));
    }
}
