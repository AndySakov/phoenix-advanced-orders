//! Trailing stops over a recorded 10-minute Phoenix session (2026-12-05 01:54-02:04 EAT):
//! SOL rose from 56.32 to 57.07 and fell back to 56.43; BTC ranged 45,624-46,106.

use pao::core::{TimelineEntry, TrailingSpec, run_trailing};
use pao::executor::metadata_from_json;
use pao::mark::MarkTick;
use pao::trailing::{PositionSide, Step, Trail, TrailConfig};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn specs() -> Vec<TrailingSpec> {
    vec![
        TrailingSpec {
            id: "sol-long".into(),
            symbol: "SOL".into(),
            config: TrailConfig {
                side: PositionSide::Long,
                trail: Trail::Bps(30),
                min_step: 2,
                min_interval_slots: 25,
            },
            live_stop: None,
        },
        TrailingSpec {
            id: "sol-long-wide".into(),
            symbol: "SOL".into(),
            config: TrailConfig {
                side: PositionSide::Long,
                trail: Trail::Bps(80),
                min_step: 5,
                min_interval_slots: 25,
            },
            live_stop: None,
        },
        TrailingSpec {
            id: "btc-short".into(),
            symbol: "BTC".into(),
            config: TrailConfig {
                side: PositionSide::Short,
                trail: Trail::Bps(30),
                min_step: 5,
                min_interval_slots: 25,
            },
            live_stop: None,
        },
    ]
}

fn replay_timeline() -> Vec<TimelineEntry> {
    replay_specs(&specs())
}

fn replay_specs(specs: &[TrailingSpec]) -> Vec<TimelineEntry> {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let to_ticks = |symbol: &str, price: f64| {
        metadata
            .get_market_calculator(symbol)?
            .price_to_ticks(price)
            .ok()
            .map(|t| t.as_inner())
    };
    let file = std::fs::read(format!("{ROOT}/data/marks/sol-btc-600s.det")).unwrap();
    let replay = det::Replay::new(det::file::decode_log_file(&file).unwrap());
    replay.config().unwrap();
    let mut events = replay.events::<MarkTick>();
    replay
        .clone()
        .run(async { run_trailing(&mut events, specs, to_ticks).await })
        .unwrap()
}

fn render(t: &[TimelineEntry]) -> Vec<String> {
    t.iter()
        .filter(|e| !matches!(e.step, Step::NewHigh { .. }))
        .map(|e| format!("{} {:?}", e.id, e.step))
        .collect()
}

/// Checked by hand against `marks dump`: SOL's high before the 0.30% stop crossed was 56.58
/// (slot 477548704), floor(5658 * 0.997) = 5641, and the mark at slot 477548724 was 56.41.
/// BTC's low was 45,734 (slot 477548893), ceil(45734 * 1.003) = 45,872, and the mark at slot
/// 477548959 was 45,879.
#[test]
fn the_recorded_session_replays_to_a_fixed_timeline() {
    let timeline = replay_timeline();
    assert_eq!(
        render(&timeline),
        vec![
            "sol-long Armed { slot: 477548661, mark: 5632, stop: 5615 }",
            "sol-long-wide Armed { slot: 477548661, mark: 5632, stop: 5586 }",
            "btc-short Armed { slot: 477548661, mark: 45887, stop: 46025 }",
            "sol-long RateLimited { slot: 477548665, wanted: 5621 }",
            "sol-long-wide RateLimited { slot: 477548665, wanted: 5592 }",
            "btc-short RateLimited { slot: 477548680, wanted: 45987 }",
            "btc-short Ratcheted { slot: 477548686, from: 46025, to: 45978 }",
            "sol-long Ratcheted { slot: 477548686, from: 5615, to: 5624 }",
            "sol-long-wide Ratcheted { slot: 477548686, from: 5586, to: 5595 }",
            "sol-long RateLimited { slot: 477548692, wanted: 5630 }",
            "sol-long-wide RateLimited { slot: 477548692, wanted: 5601 }",
            "sol-long Ratcheted { slot: 477548711, from: 5624, to: 5641 }",
            "sol-long-wide Ratcheted { slot: 477548711, from: 5595, to: 5612 }",
            "sol-long Crossed { slot: 477548724, mark: 5641, stop: 5641 }",
            "btc-short Ratcheted { slot: 477548861, from: 45978, to: 45957 }",
            "btc-short Ratcheted { slot: 477548890, from: 45957, to: 45915 }",
            "btc-short RateLimited { slot: 477548892, wanted: 45887 }",
            "btc-short Ratcheted { slot: 477548915, from: 45915, to: 45872 }",
            "btc-short Crossed { slot: 477548959, mark: 45879, stop: 45872 }",
            "sol-long-wide Ratcheted { slot: 477549440, from: 5612, to: 5618 }",
            "sol-long-wide RateLimited { slot: 477549452, wanted: 5625 }",
            "sol-long-wide Ratcheted { slot: 477549465, from: 5618, to: 5626 }",
            "sol-long-wide RateLimited { slot: 477549475, wanted: 5632 }",
            "sol-long-wide Ratcheted { slot: 477549490, from: 5626, to: 5636 }",
            "sol-long-wide Crossed { slot: 477549686, mark: 5636, stop: 5636 }"
        ]
    );
}

#[test]
fn the_wide_trail_locks_in_a_stop_above_its_arming_mark() {
    let timeline = replay_timeline();
    let wide: Vec<&Step> = timeline
        .iter()
        .filter(|e| e.id == "sol-long-wide")
        .map(|e| &e.step)
        .collect();
    let Step::Armed { mark, .. } = wide[0] else {
        panic!("first step is {:?}", wide[0]);
    };
    let Some(Step::Crossed { stop, .. }) = wide.last() else {
        panic!("never crossed");
    };
    assert_eq!((*mark, *stop), (5632, 5636));
    let ratchets = wide
        .iter()
        .filter(|s| matches!(s, Step::Ratcheted { .. }))
        .count();
    assert_eq!(ratchets, 5);
}

/// A 0.30% trail at the first mark (56.32) would stop at 56.15; the trader's own stop at
/// 56.20 is tighter, so it stays, and the trail only ever moves up from it. At slot 477548665
/// it wants 56.21, under the 2-tick minimum step past 56.20, so nothing happens there.
#[test]
fn a_trail_over_a_tighter_live_stop_never_places_below_it() {
    let mut spec = specs().remove(0);
    spec.live_stop = Some(5620);
    let timeline = replay_specs(&[spec]);
    assert_eq!(
        render(&timeline)[..3],
        [
            "sol-long KeptLive { slot: 477548661, mark: 5632, stop: 5620 }",
            "sol-long RateLimited { slot: 477548666, wanted: 5624 }",
            "sol-long Ratcheted { slot: 477548686, from: 5620, to: 5624 }",
        ]
    );
    assert!(!timeline.iter().any(|e| matches!(
        e.step,
        Step::Armed { .. } | Step::Ratcheted { to: ..5620, .. }
    )));
}

#[test]
fn marks_convert_to_ticks_exactly() {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let ticks = |symbol: &str, price: f64| {
        metadata
            .get_market_calculator(symbol)
            .unwrap()
            .price_to_ticks(price)
            .unwrap()
            .as_inner()
    };
    // 56.07 * 100 is 5606.999… in f64; the SDK rounds through Decimal.
    assert_eq!(ticks("SOL", 56.07), 5607);
    assert_eq!(ticks("SOL", 57.07), 5707);
    assert_eq!(ticks("BTC", 45906.0), 45906);
    // A sub-tick price is 0 ticks, not an error: `TrailingStop` has to ignore it.
    assert_eq!(ticks("SOL", 0.004), 0);
}
