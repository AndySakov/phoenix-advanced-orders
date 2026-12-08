//! Drawdown guard: an account-level stop. It watches every position on one trader account and
//! the marks of their markets, and when the account's unrealized loss reaches `max_loss` it
//! closes every position with reduce-only IOCs.
//!
//! Unrealized PnL per position is Phoenix's own formula, `base_lots * mark + virtual_quote_lots`
//! in quote lots (`phoenix_rise::math::trader_position::calculate_unrealized_pnl`), where the
//! trader account's `virtual_quote_lot_position` carries the entry cost. A position read
//! without it (a source that doesn't carry it) is priced from the arming snapshot: the mark
//! the guard holds for that market when the position is first read, or the first mark after
//! if it holds none. The snapshot stays while the market has a position, so lots added or
//! flipped later are priced from it too. [`GuardView`] says which basis each position used.
//! Funding isn't counted.
//!
//! After the guard trips, each position is closed from a fresh read, one close in flight per
//! position: reads are ignored for a position while its close is out, and after the caller
//! settles it ([`DrawdownGuard::close_settled`]) reads older than the settle slot, or not
//! newer than the read the close was sized from, are ignored too. Phoenix doesn't dedupe by
//! `client_order_id`, so this is what stops a retry from closing twice. The guard is done
//! when a read shows the trader flat with nothing in flight.

use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::trailing::PositionSide;

/// Phoenix quote lots are 10^-6 USDC on every market.
pub const QUOTE_LOTS_PER_USDC: f64 = 1_000_000.0;

/// One position as read from the trader account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub asset_id: u64,
    /// Signed: positive long, negative short.
    pub base_lots: i64,
    /// Phoenix's `virtual_quote_lot_position`: minus the quote paid for a long, plus the quote
    /// received for a short. `None` if the source doesn't carry it.
    pub virtual_quote_lots: Option<i64>,
}

/// Where a position's PnL is measured from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The entry cost in the trader account (`virtual_quote_lot_position`).
    Entry,
    /// The mark held when the position was first read (or the first mark after).
    ArmingSnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    ZeroMaxLoss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The account's unrealized PnL reached `-max_loss`.
    Tripped {
        slot: u64,
        pnl_quote_lots: i64,
        max_loss_quote_lots: u64,
    },
    /// Send a reduce-only IOC closing `base_lots` of the position in `asset_id`.
    Close {
        slot: u64,
        asset_id: u64,
        side: PositionSide,
        base_lots: u64,
        client_order_id: u128,
    },
    /// A read shows every position closed and no close in flight.
    Done { slot: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Watching,
    Closing,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Flight {
    sent: bool,
    /// While `sent`, the slot of the read the close was sized from; after it settles, the
    /// first slot a read may have to count.
    fresh_from: u64,
}

pub struct DrawdownGuard {
    id: String,
    max_loss: u64,
    force_snapshot: bool,
    phase: Phase,
    /// The last read, flat positions dropped.
    positions: BTreeMap<u64, Position>,
    read_slot: Option<u64>,
    /// Quote lots per base lot, by asset id.
    marks: BTreeMap<u64, u64>,
    /// Arming-snapshot price (quote lots per base lot) for positions priced without entry.
    snapshot: BTreeMap<u64, u64>,
    flights: BTreeMap<u64, Flight>,
    tripped: Option<(u64, i64)>,
}

impl DrawdownGuard {
    /// `max_loss_quote_lots` is the unrealized loss, in quote lots, at which the guard closes
    /// everything. `force_snapshot` prices every position from the arming snapshot even when
    /// the read carries an entry cost.
    pub fn new(
        id: impl Into<String>,
        max_loss_quote_lots: u64,
        force_snapshot: bool,
    ) -> Result<Self, ConfigError> {
        if max_loss_quote_lots == 0 {
            return Err(ConfigError::ZeroMaxLoss);
        }
        Ok(Self {
            id: id.into(),
            max_loss: max_loss_quote_lots,
            force_snapshot,
            phase: Phase::Watching,
            positions: BTreeMap::new(),
            read_slot: None,
            marks: BTreeMap::new(),
            snapshot: BTreeMap::new(),
            flights: BTreeMap::new(),
            tripped: None,
        })
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The client order id of every close of `asset_id`: the first 16 bytes of
    /// `sha256(id || asset_id as u64 LE)`, little-endian.
    pub fn client_order_id(&self, asset_id: u64) -> u128 {
        let mut h = Sha256::new();
        h.update(self.id.as_bytes());
        h.update(asset_id.to_le_bytes());
        u128::from_le_bytes(h.finalize()[..16].try_into().expect("32-byte digest"))
    }

    /// Takes a mark of `asset_id` in quote lots per base lot (`ticks * tick_size`). A zero
    /// mark is ignored. Returns `Tripped` if this mark takes the loss to `max_loss`.
    pub fn on_mark(&mut self, asset_id: u64, slot: u64, mark: u64) -> Option<Step> {
        if mark == 0 {
            return None;
        }
        self.marks.insert(asset_id, mark);
        self.take_snapshots();
        self.check(slot)
    }

    /// Takes every position on the trader, read at `slot`. Before the guard trips this
    /// updates what it watches (and can trip it); after, it sizes closes. A read older than
    /// the last one is ignored.
    pub fn on_positions(&mut self, slot: u64, read: &[Position]) -> Vec<Step> {
        if self.read_slot.is_some_and(|s| slot < s) || self.phase == Phase::Done {
            return Vec::new();
        }
        self.read_slot = Some(slot);
        self.positions = read
            .iter()
            .filter(|p| p.base_lots != 0)
            .map(|p| (p.asset_id, *p))
            .collect();
        self.snapshot.retain(|a, _| self.positions.contains_key(a));
        self.take_snapshots();
        let mut steps = Vec::new();
        if self.phase == Phase::Watching {
            match self.check(slot) {
                Some(s) => steps.push(s),
                None => return steps,
            }
        }
        for p in self.positions.values() {
            let flight = self.flights.entry(p.asset_id).or_insert(Flight {
                sent: false,
                fresh_from: 0,
            });
            if flight.sent || slot < flight.fresh_from {
                continue;
            }
            *flight = Flight {
                sent: true,
                fresh_from: slot,
            };
            steps.push(Step::Close {
                slot,
                asset_id: p.asset_id,
                side: if p.base_lots > 0 {
                    PositionSide::Long
                } else {
                    PositionSide::Short
                },
                base_lots: p.base_lots.unsigned_abs(),
                client_order_id: self.client_order_id(p.asset_id),
            });
        }
        if self.positions.is_empty() && !self.flights.values().any(|f| f.sent) {
            self.phase = Phase::Done;
            steps.push(Step::Done { slot });
        }
        steps
    }

    /// The close of `asset_id` finished at `slot`, filled or not. The next read at or after
    /// `slot`, and after the read the close was sized from, sizes any retry.
    pub fn close_settled(&mut self, asset_id: u64, slot: u64) {
        if let Some(f) = self.flights.get_mut(&asset_id)
            && f.sent
        {
            *f = Flight {
                sent: false,
                fresh_from: slot.max(f.fresh_from.saturating_add(1)),
            };
        }
    }

    /// Unrealized PnL in quote lots, or `None` until there is a read and a mark for every
    /// open position.
    pub fn pnl(&self) -> Option<i64> {
        self.positions
            .values()
            .map(|p| self.position_pnl(p).map(|(pnl, _)| i128::from(pnl)))
            .sum::<Option<i128>>()
            .map(clamp)
    }

    fn basis(&self, p: &Position) -> Basis {
        match p.virtual_quote_lots {
            Some(_) if !self.force_snapshot => Basis::Entry,
            _ => Basis::ArmingSnapshot,
        }
    }

    fn position_pnl(&self, p: &Position) -> Option<(i64, Basis)> {
        let mark = i128::from(*self.marks.get(&p.asset_id)?);
        let base = i128::from(p.base_lots);
        let basis = self.basis(p);
        let pnl = match (basis, p.virtual_quote_lots) {
            (Basis::Entry, Some(vq)) => base * mark + i128::from(vq),
            _ => base * (mark - i128::from(*self.snapshot.get(&p.asset_id)?)),
        };
        Some((clamp(pnl), basis))
    }

    fn take_snapshots(&mut self) {
        for p in self.positions.values() {
            if self.basis(p) == Basis::ArmingSnapshot
                && let Some(mark) = self.marks.get(&p.asset_id)
            {
                self.snapshot.entry(p.asset_id).or_insert(*mark);
            }
        }
    }

    fn check(&mut self, slot: u64) -> Option<Step> {
        if self.phase != Phase::Watching || self.positions.is_empty() {
            return None;
        }
        let pnl = self.pnl()?;
        if i128::from(pnl) > -i128::from(self.max_loss) {
            return None;
        }
        self.phase = Phase::Closing;
        self.tripped = Some((slot, pnl));
        Some(Step::Tripped {
            slot,
            pnl_quote_lots: pnl,
            max_loss_quote_lots: self.max_loss,
        })
    }

    /// What the guard is doing, for the UI: `symbol` names an asset id.
    pub fn view(&self, symbol: impl Fn(u64) -> String) -> GuardView {
        let usdc = |q: i64| q as f64 / QUOTE_LOTS_PER_USDC;
        let positions: Vec<PositionView> = self
            .positions
            .values()
            .map(|p| PositionView {
                symbol: symbol(p.asset_id),
                base_lots: p.base_lots,
                basis: self.basis(p),
                pnl_usdc: self.position_pnl(p).map(|(q, _)| usdc(q)),
                closing: self.flights.get(&p.asset_id).is_some_and(|f| f.sent),
            })
            .collect();
        let max_loss_usdc = self.max_loss as f64 / QUOTE_LOTS_PER_USDC;
        let pnl_usdc = self.pnl().map(usdc);
        let uses = |b: Basis| positions.iter().any(|p| p.basis == b);
        let basis = match (uses(Basis::Entry), uses(Basis::ArmingSnapshot)) {
            (true, true) => {
                "entry prices in the trader account where it has them, the mark when armed for the rest"
            }
            (false, true) => "the mark when armed (no entry price used)",
            _ => "entry prices in the trader account",
        };
        let detail = match (self.phase, pnl_usdc, self.tripped) {
            (Phase::Done, _, _) => "every position is closed".to_string(),
            (Phase::Closing, _, Some((slot, pnl))) => format!(
                "tripped at slot {slot}: unrealized PnL {:.2} USDC reached -{max_loss_usdc:.2}; closing {} position(s) reduce-only",
                usdc(pnl),
                positions.len()
            ),
            (_, _, _) if self.read_slot.is_none() => "waiting for a position read".to_string(),
            (_, _, _) if positions.is_empty() => {
                format!("no open positions; trips at -{max_loss_usdc:.2} USDC")
            }
            (_, None, _) => "waiting for a mark on every open position".to_string(),
            (_, Some(pnl), _) => format!(
                "unrealized PnL {pnl:.2} USDC from {basis}, funding not counted; trips at -{max_loss_usdc:.2}"
            ),
        };
        GuardView {
            phase: self.phase,
            max_loss_usdc,
            pnl_usdc,
            tripped_slot: self.tripped.map(|(s, _)| s),
            positions,
            detail,
        }
    }
}

fn clamp(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GuardView {
    pub phase: Phase,
    pub max_loss_usdc: f64,
    pub pnl_usdc: Option<f64>,
    pub tripped_slot: Option<u64>,
    pub positions: Vec<PositionView>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PositionView {
    pub symbol: String,
    pub base_lots: i64,
    pub basis: Basis,
    pub pnl_usdc: Option<f64>,
    pub closing: bool,
}

/// Every position in a trader account's data, with its entry cost.
pub fn positions_from_account(trader_account_data: &[u8]) -> anyhow::Result<Vec<Position>> {
    let t = phoenix_rise::accounts::trader::Trader::try_from_account_bytes(trader_account_data)?;
    Ok(t.positions()
        .map(|(asset_id, p)| {
            let p = p.to_position();
            Position {
                asset_id,
                base_lots: p.base_lot_position.as_inner(),
                virtual_quote_lots: Some(p.virtual_quote_lot_position.as_inner()),
            }
        })
        .collect())
}

/// A USDC amount as quote lots, rounded to the nearest; `None` unless finite and positive.
pub fn usdc_to_quote_lots(usdc: f64) -> Option<u64> {
    let q = (usdc * QUOTE_LOTS_PER_USDC).round();
    (usdc.is_finite() && q >= 1.0 && q < u64::MAX as f64).then_some(q as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOL: u64 = 2;
    const BTC: u64 = 1;

    /// A 1,000-lot SOL long bought for 56,000,000 quote lots (56 USDC), so its entry is
    /// 56,000 quote lots per base lot.
    fn sol_long() -> Position {
        Position {
            asset_id: SOL,
            base_lots: 1_000,
            virtual_quote_lots: Some(-56_000_000),
        }
    }

    /// A 10-lot BTC short sold for 4,600,000 quote lots.
    fn btc_short() -> Position {
        Position {
            asset_id: BTC,
            base_lots: -10,
            virtual_quote_lots: Some(4_600_000),
        }
    }

    fn guard(max_loss: u64) -> DrawdownGuard {
        DrawdownGuard::new("g", max_loss, false).unwrap()
    }

    #[test]
    fn pnl_is_phoenix_formula_from_entry_summed_over_positions() {
        let mut g = guard(10_000_000);
        g.on_positions(10, &[sol_long(), btc_short()]);
        assert_eq!(g.pnl(), None);
        g.on_mark(SOL, 11, 55_500);
        // BTC has no mark yet: no total.
        assert_eq!(g.pnl(), None);
        g.on_mark(BTC, 12, 470_000);
        // SOL: 1,000 * 55,500 - 56,000,000 = -500,000. BTC: -10 * 470,000 + 4,600,000 = -100,000.
        assert_eq!(g.pnl(), Some(-600_000));
    }

    #[test]
    fn the_formula_and_account_fields_match_phoenix_api_for_a_real_trader() {
        // Phoenix's /v1/view/trader/jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j on 2026-12-08:
        // SOL positionSize 26326 lots, virtualQuotePosition -29429208500, positionValue
        // 15558666000 (a mark of 591,000 quote lots per base lot), unrealizedPnl -13870542500.
        // The mark is taken from the API, so this checks the formula and the account fields,
        // not our price-to-quote-lots conversion.
        let mut g = guard(u64::MAX);
        g.on_positions(
            1,
            &[Position {
                asset_id: SOL,
                base_lots: 26_326,
                virtual_quote_lots: Some(-29_429_208_500),
            }],
        );
        g.on_mark(SOL, 2, 591_000);
        assert_eq!(g.pnl(), Some(-13_870_542_500));
    }

    #[test]
    fn it_trips_once_when_the_loss_reaches_max_loss() {
        let mut g = guard(500_000);
        g.on_positions(10, &[sol_long()]);
        assert_eq!(g.on_mark(SOL, 11, 55_501), None);
        assert_eq!(
            g.on_mark(SOL, 12, 55_500),
            Some(Step::Tripped {
                slot: 12,
                pnl_quote_lots: -500_000,
                max_loss_quote_lots: 500_000
            })
        );
        assert_eq!(g.phase(), Phase::Closing);
        assert_eq!(g.on_mark(SOL, 13, 50_000), None);
    }

    #[test]
    fn after_tripping_each_position_is_closed_from_the_next_read() {
        let mut g = guard(500_000);
        g.on_positions(10, &[sol_long(), btc_short()]);
        g.on_mark(BTC, 11, 460_000);
        g.on_mark(SOL, 12, 55_000);
        assert_eq!(
            g.on_positions(13, &[sol_long(), btc_short()]),
            vec![
                Step::Close {
                    slot: 13,
                    asset_id: BTC,
                    side: PositionSide::Short,
                    base_lots: 10,
                    client_order_id: g.client_order_id(BTC)
                },
                Step::Close {
                    slot: 13,
                    asset_id: SOL,
                    side: PositionSide::Long,
                    base_lots: 1_000,
                    client_order_id: g.client_order_id(SOL)
                },
            ]
        );
    }

    #[test]
    fn a_read_that_trips_the_guard_closes_in_the_same_call() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        let steps = g.on_positions(10, &[sol_long()]);
        assert_eq!(steps.len(), 2);
        assert!(matches!(
            steps[0],
            Step::Tripped {
                pnl_quote_lots: -1_000_000,
                ..
            }
        ));
        assert!(matches!(
            steps[1],
            Step::Close {
                base_lots: 1_000,
                ..
            }
        ));
    }

    #[test]
    fn a_read_while_a_close_is_out_sends_nothing_for_that_position() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        g.on_positions(10, &[sol_long()]);
        // The IOC hasn't landed: a second close of 1,000 would fill too.
        assert_eq!(g.on_positions(11, &[sol_long()]), vec![]);
        assert_eq!(g.on_positions(12, &[sol_long()]), vec![]);
    }

    #[test]
    fn one_position_in_flight_does_not_hold_back_another() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        g.on_mark(BTC, 9, 460_000);
        g.on_positions(10, &[sol_long(), btc_short()]);
        g.close_settled(BTC, 11);
        // SOL's close is still out; BTC's didn't fill and is retried from this read.
        assert_eq!(
            g.on_positions(11, &[sol_long(), btc_short()]),
            vec![Step::Close {
                slot: 11,
                asset_id: BTC,
                side: PositionSide::Short,
                base_lots: 10,
                client_order_id: g.client_order_id(BTC)
            }]
        );
    }

    #[test]
    fn a_retry_is_sized_from_a_read_at_or_after_the_settle_slot() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        g.on_positions(10, &[sol_long()]);
        g.close_settled(SOL, 20);
        // A lagging RPC answers from before the close landed: ignored for SOL.
        assert_eq!(g.on_positions(19, &[sol_long()]), vec![]);
        let partial = Position {
            base_lots: 400,
            ..sol_long()
        };
        assert_eq!(
            g.on_positions(20, &[partial]),
            vec![Step::Close {
                slot: 20,
                asset_id: SOL,
                side: PositionSide::Long,
                base_lots: 400,
                client_order_id: g.client_order_id(SOL)
            }]
        );
    }

    #[test]
    fn settling_at_an_older_slot_does_not_let_the_sizing_read_back_in() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        g.on_positions(13, &[sol_long()]);
        g.close_settled(SOL, 10);
        assert_eq!(g.on_positions(13, &[sol_long()]), vec![]);
        assert_eq!(g.on_positions(14, &[]), vec![Step::Done { slot: 14 }]);
    }

    #[test]
    fn it_is_done_only_when_flat_with_nothing_in_flight() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        g.on_positions(10, &[sol_long()]);
        // Flat, but the close hasn't settled.
        assert_eq!(g.on_positions(11, &[]), vec![]);
        g.close_settled(SOL, 12);
        assert_eq!(g.on_positions(12, &[]), vec![Step::Done { slot: 12 }]);
        assert_eq!(g.phase(), Phase::Done);
        assert_eq!(g.on_positions(13, &[sol_long()]), vec![]);
    }

    #[test]
    fn a_position_that_flipped_after_tripping_is_closed_on_its_new_side() {
        let mut g = guard(500_000);
        g.on_mark(SOL, 9, 55_000);
        g.on_positions(10, &[sol_long()]);
        g.close_settled(SOL, 11);
        let short = Position {
            base_lots: -300,
            virtual_quote_lots: Some(16_500_000),
            ..sol_long()
        };
        assert!(matches!(
            g.on_positions(11, &[short])[..],
            [Step::Close {
                side: PositionSide::Short,
                base_lots: 300,
                ..
            }]
        ));
    }

    #[test]
    fn a_position_without_entry_is_priced_from_the_first_mark_after_its_read() {
        let mut g = guard(1_000_000);
        let no_entry = Position {
            virtual_quote_lots: None,
            ..sol_long()
        };
        g.on_positions(10, &[no_entry]);
        g.on_mark(SOL, 11, 57_000);
        assert_eq!(g.pnl(), Some(0));
        g.on_mark(SOL, 12, 56_500);
        assert_eq!(g.pnl(), Some(-500_000));
        assert_eq!(
            g.view(|_| "SOL".into()).positions[0].basis,
            Basis::ArmingSnapshot
        );
        assert!(matches!(
            g.on_mark(SOL, 13, 56_000),
            Some(Step::Tripped {
                pnl_quote_lots: -1_000_000,
                ..
            })
        ));
    }

    #[test]
    fn force_snapshot_ignores_the_entry_cost() {
        let mut g = DrawdownGuard::new("g", 1_000_000, true).unwrap();
        g.on_mark(SOL, 9, 50_000);
        // From entry this long is 6 USDC down; from the snapshot it is flat.
        assert_eq!(g.on_positions(10, &[sol_long()]), vec![]);
        assert_eq!(g.pnl(), Some(0));
    }

    #[test]
    fn a_stale_read_and_a_zero_mark_are_ignored() {
        let mut g = guard(500_000);
        g.on_positions(10, &[sol_long()]);
        g.on_mark(SOL, 11, 56_000);
        assert_eq!(g.on_positions(9, &[]), vec![]);
        assert_eq!(g.pnl(), Some(0));
        assert_eq!(g.on_mark(SOL, 12, 0), None);
        assert_eq!(g.pnl(), Some(0));
    }

    #[test]
    fn no_positions_never_trips() {
        let mut g = guard(1);
        g.on_positions(10, &[]);
        g.on_mark(SOL, 11, 1);
        assert_eq!(g.phase(), Phase::Watching);
        assert_eq!(
            g.view(|_| String::new()).detail,
            "no open positions; trips at -0.00 USDC"
        );
    }

    #[test]
    fn the_view_says_which_basis_and_how_far_from_tripping() {
        let mut g = guard(5_000_000);
        g.on_positions(10, &[sol_long()]);
        g.on_mark(SOL, 11, 55_500);
        let v = g.view(|_| "SOL".into());
        assert_eq!(v.pnl_usdc, Some(-0.5));
        assert_eq!(
            v.detail,
            "unrealized PnL -0.50 USDC from entry prices in the trader account, funding not counted; trips at -5.00"
        );
        g.on_mark(SOL, 12, 51_000);
        assert_eq!(
            g.view(|_| "SOL".into()).detail,
            "tripped at slot 12: unrealized PnL -5.00 USDC reached -5.00; closing 1 position(s) reduce-only"
        );
    }

    #[test]
    fn the_client_order_id_is_the_first_16_bytes_of_sha256_of_id_and_asset() {
        // Python: int.from_bytes(sha256(b"g" + (2).to_bytes(8, "little")).digest()[:16],
        // "little").
        assert_eq!(
            guard(1).client_order_id(SOL),
            19_944_691_120_127_530_798_202_383_495_388_869_295
        );
    }

    #[test]
    fn bad_config_and_amounts_are_refused() {
        assert!(matches!(
            DrawdownGuard::new("g", 0, false),
            Err(ConfigError::ZeroMaxLoss)
        ));
        assert_eq!(usdc_to_quote_lots(50.0), Some(50_000_000));
        assert_eq!(usdc_to_quote_lots(0.0000004), None);
        assert_eq!(usdc_to_quote_lots(-1.0), None);
        assert_eq!(usdc_to_quote_lots(f64::NAN), None);
    }
}
