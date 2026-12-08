//! Brackets over the recorded 10-minute Phoenix session (2026-12-05 01:54-02:04 EAT): SOL
//! rose from 56.32 to 57.07 and fell back to 56.43.

use pao::executor::metadata_from_json;
use pao::mark::MarkTick;
use pao::orders::bracket::{Bracket, BracketConfig, Step};
use pao::trailing::{PositionSide, Trail, TrailConfig};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Every SOL step of a long bracket (trail `trail_bps`, take-profit `tp` ticks) over the
/// recording, new highs left out, with the position read flat 30 slots after a leg fires.
fn replay(trail_bps: u32, tp: u64) -> Vec<String> {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let calc = metadata.get_market_calculator("SOL").unwrap();
    let file = std::fs::read(format!("{ROOT}/data/marks/sol-btc-600s.det")).unwrap();
    let replay = det::Replay::new(det::file::decode_log_file(&file).unwrap());
    replay.config().unwrap();
    let mut events = replay.events::<MarkTick>();
    let config = BracketConfig {
        trail: TrailConfig {
            side: PositionSide::Long,
            trail: Trail::Bps(trail_bps),
            min_step: 5,
            min_interval_slots: 25,
        },
        take_profit: tp,
    };
    replay.clone().run(async move {
        use det::EventSource;
        let mut out = Vec::new();
        let mut bracket: Option<Bracket> = None;
        let mut last = (0, 0);
        let mut fired_at = None;
        while let Some(tick) = events.next().await {
            if tick.symbol != "SOL" || (tick.slot, tick.slot_index) <= last {
                continue;
            }
            last = (tick.slot, tick.slot_index);
            let mark = calc.price_to_ticks(tick.mark_price).unwrap().as_inner();
            let steps = match bracket.as_mut() {
                None => {
                    let (b, step) = Bracket::arm(config, tick.slot, mark, None, 20).unwrap();
                    bracket = Some(b);
                    vec![step]
                }
                Some(b) => {
                    let mut steps = b.on_mark(tick.slot, mark);
                    if fired_at.is_none() && b.exiting() {
                        fired_at = Some(tick.slot);
                    }
                    if let Some(at) = fired_at
                        && tick.slot >= at + 30
                    {
                        steps.extend(b.on_position(tick.slot, 0));
                    }
                    steps
                }
            };
            out.extend(
                steps
                    .into_iter()
                    .filter(|s| !matches!(s, Step::NewHigh { .. }))
                    .map(|s| format!("{s:?}")),
            );
        }
        out
    })
}

#[test]
fn a_tight_trail_stops_out_above_its_arming_mark_before_the_take_profit() {
    // 0.80% trail, take-profit 57.00: five ratchets lift the stop from 55.86 to 56.36, and
    // the pullback crosses it before SOL reaches 57.00.
    assert_eq!(
        replay(80, 5700),
        [
            "Armed { slot: 477548661, mark: 5632, stop: 5586, take_profit: 5700 }",
            "RateLimited { slot: 477548665, wanted: 5592 }",
            "Ratcheted { slot: 477548686, from: 5586, to: 5595, take_profit: 5700 }",
            "RateLimited { slot: 477548692, wanted: 5601 }",
            "Ratcheted { slot: 477548711, from: 5595, to: 5612, take_profit: 5700 }",
            "Ratcheted { slot: 477549440, from: 5612, to: 5618, take_profit: 5700 }",
            "RateLimited { slot: 477549452, wanted: 5625 }",
            "Ratcheted { slot: 477549465, from: 5618, to: 5626, take_profit: 5700 }",
            "RateLimited { slot: 477549475, wanted: 5632 }",
            "Ratcheted { slot: 477549490, from: 5626, to: 5636, take_profit: 5700 }",
            "StopCrossed { slot: 477549686, mark: 5636, stop: 5636 }",
            "CancelLegs { slot: 477549716 }",
            "Closed { slot: 477549716 }",
        ]
    );
}

#[test]
fn a_wide_trail_rides_up_to_the_take_profit() {
    // 2% trail, take-profit 57.00: seven ratchets, then SOL prints 57.00 at slot 477550792.
    assert_eq!(
        replay(200, 5700),
        [
            "Armed { slot: 477548661, mark: 5632, stop: 5519, take_profit: 5700 }",
            "RateLimited { slot: 477548665, wanted: 5525 }",
            "Ratcheted { slot: 477548686, from: 5519, to: 5528, take_profit: 5700 }",
            "RateLimited { slot: 477548692, wanted: 5534 }",
            "Ratcheted { slot: 477548711, from: 5528, to: 5544, take_profit: 5700 }",
            "Ratcheted { slot: 477549440, from: 5544, to: 5550, take_profit: 5700 }",
            "RateLimited { slot: 477549452, wanted: 5557 }",
            "Ratcheted { slot: 477549465, from: 5550, to: 5558, take_profit: 5700 }",
            "RateLimited { slot: 477549475, wanted: 5564 }",
            "Ratcheted { slot: 477549490, from: 5558, to: 5568, take_profit: 5700 }",
            "Ratcheted { slot: 477550740, from: 5568, to: 5577, take_profit: 5700 }",
            "RateLimited { slot: 477550760, wanted: 5583 }",
            "Ratcheted { slot: 477550765, from: 5577, to: 5583, take_profit: 5700 }",
            "TakeProfitReached { slot: 477550792, mark: 5700, take_profit: 5700 }",
            "CancelLegs { slot: 477550822 }",
            "Closed { slot: 477550822 }",
        ]
    );
}
