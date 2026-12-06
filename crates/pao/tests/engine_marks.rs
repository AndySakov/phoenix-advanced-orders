//! What `Engine` takes as a mark, with Phoenix's real tick sizes.

use pao::core::{Engine, EngineStep};
use pao::cross::{Action, CrossOrder, When};
use pao::executor::metadata_from_json;
use pao::mark::MarkTick;
use pao::trailing::PositionSide;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn tick(symbol: &str, slot: u64, mark_price: f64) -> MarkTick {
    MarkTick {
        symbol: symbol.into(),
        slot,
        slot_index: 0,
        mark_price,
    }
}

#[test]
fn a_sub_tick_frame_is_not_a_mark() {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let asset_id = |s: &str| metadata.get_market(s).map(|m| m.asset_id);
    let to_ticks = |s: &str, p: f64| {
        metadata
            .get_market_calculator(s)?
            .price_to_ticks(p)
            .ok()
            .map(|t| t.as_inner())
    };
    let order = CrossOrder {
        id: "btc-sol".into(),
        reference: asset_id("BTC").unwrap(),
        when: When::AtOrBelow,
        level_usd: 44_000.0,
        target: asset_id("SOL").unwrap(),
        side: PositionSide::Long,
        action: Action::Stop { trigger: 5500 },
    };
    let mut engine = Engine::new(&[], &[order], asset_id, to_ticks).unwrap();
    assert!(engine.on_tick(&tick("BTC", 1, 44_200.0)).is_empty());
    assert!(engine.on_tick(&tick("SOL", 2, 56.0)).is_empty());
    // SOL 0.004 is 0 ticks; BTC 0.004 is under any level.
    assert!(engine.on_tick(&tick("SOL", 3, 0.004)).is_empty());
    assert!(engine.on_tick(&tick("BTC", 4, 0.004)).is_empty());
    assert_eq!(engine.mark("SOL"), Some(5600));

    let fired = engine.on_tick(&tick("BTC", 5, 43_990.0));
    let [EngineStep::Cross(firing)] = &fired[..] else {
        panic!("{fired:?}");
    };
    assert_eq!(firing.target_mark, 5600);
}

#[test]
fn a_cross_order_that_fires_before_the_target_has_a_mark_waits_for_one() {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let asset_id = |s: &str| metadata.get_market(s).map(|m| m.asset_id);
    let to_ticks = |s: &str, p: f64| {
        metadata
            .get_market_calculator(s)?
            .price_to_ticks(p)
            .ok()
            .map(|t| t.as_inner())
    };
    let order = CrossOrder {
        id: "btc-sol".into(),
        reference: asset_id("BTC").unwrap(),
        when: When::AtOrBelow,
        level_usd: 45_700.0,
        target: asset_id("SOL").unwrap(),
        side: PositionSide::Long,
        action: Action::Close { percent: 100 },
    };
    let mut engine = Engine::new(&[], &[order], asset_id, to_ticks).unwrap();
    assert!(engine.on_tick(&tick("BTC", 1, 45_650.0)).is_empty());
    let later = engine.on_tick(&tick("SOL", 2, 56.0));
    let [EngineStep::Cross(firing)] = &later[..] else {
        panic!("{later:?}");
    };
    assert_eq!((firing.id.as_str(), firing.target_mark), ("btc-sol", 5600));
    assert!(engine.on_tick(&tick("SOL", 3, 56.1)).is_empty());
}

#[test]
fn a_trail_that_can_never_arm_is_refused_up_front() {
    use pao::core::TrailingSpec;
    use pao::trailing::{Trail, TrailConfig};
    let spec = |trail| TrailingSpec {
        id: "trail".into(),
        symbol: "SOL".into(),
        config: TrailConfig {
            side: PositionSide::Long,
            trail,
            min_step: 5,
            min_interval_slots: 25,
        },
        live_stop: None,
    };
    for trail in [Trail::Bps(0), Trail::Bps(10_000), Trail::Ticks(0)] {
        assert!(
            Engine::new(&[spec(trail)], &[], |_| None, |_, p| Some(p as u64)).is_err(),
            "{trail:?}"
        );
    }
    assert!(
        Engine::new(
            &[spec(Trail::Bps(20))],
            &[],
            |_| None,
            |_, p| Some(p as u64)
        )
        .is_ok()
    );
}
