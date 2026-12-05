//! Cross-market orders over the recorded 10-minute session (2026-12-05 01:54-02:04 EAT): BTC
//! ranged 45,624-46,106 while SOL rose from 56.32 to 57.07 and fell back to 56.43.

use pao::core::{CrossFiring, run_cross};
use pao::cross::{Action, CrossMarket, CrossOrder, Step, When};
use pao::executor::metadata_from_json;
use pao::mark::MarkTick;
use pao::trailing::PositionSide;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn replay(orders: &[CrossOrder]) -> Vec<CrossFiring> {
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
    let file = std::fs::read(format!("{ROOT}/data/marks/sol-btc-600s.det")).unwrap();
    let replay = det::Replay::new(det::file::decode_log_file(&file).unwrap());
    replay.config().unwrap();
    let mut events = replay.events::<MarkTick>();
    replay
        .clone()
        .run(async { run_cross(&mut events, orders, asset_id, to_ticks).await })
        .unwrap()
}

fn ids() -> (u32, u32) {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let id = |s: &str| metadata.get_market(s).unwrap().asset_id;
    (id("BTC"), id("SOL"))
}

fn orders() -> Vec<CrossOrder> {
    let (btc, sol) = ids();
    vec![
        CrossOrder {
            id: "close-half-sol-long-if-btc-dips".into(),
            reference: btc,
            when: When::AtOrBelow,
            level_usd: 45_700.0,
            target: sol,
            side: PositionSide::Long,
            action: Action::Close { percent: 50 },
        },
        CrossOrder {
            id: "stop-sol-short-if-btc-rips".into(),
            reference: btc,
            when: When::AtOrAbove,
            level_usd: 46_050.0,
            target: sol,
            side: PositionSide::Short,
            action: Action::Stop { trigger: 5_700 },
        },
        CrossOrder {
            id: "never".into(),
            reference: btc,
            when: When::AtOrBelow,
            level_usd: 45_600.0,
            target: sol,
            side: PositionSide::Long,
            action: Action::Close { percent: 100 },
        },
    ]
}

fn render(f: &[CrossFiring]) -> Vec<String> {
    f.iter()
        .map(|f| match f.step {
            Step::Fired {
                slot,
                mark_usd,
                level_usd,
                ..
            } => format!(
                "{} fired at slot {slot}: BTC {mark_usd} vs {level_usd}, SOL {:?}",
                f.id, f.target_mark
            ),
            other => format!("{} {other:?}", f.id),
        })
        .collect()
}

/// Checked against `marks dump`: BTC first traded at or above 46,050 at slot 477549131
/// (46,061) and at or below 45,700 at slot 477551056 (45,696). Its low was 45,624, so the
/// 45,600 order never fires. SOL's last marks before those firings were 56.26 (slot 477549129) and 56.61
/// (slot 477551056).
#[test]
fn the_recorded_session_fires_each_crossed_order_once() {
    assert_eq!(
        render(&replay(&orders())),
        vec![
            "stop-sol-short-if-btc-rips fired at slot 477549131: BTC 46061 vs 46050, SOL Some(5626)",
            "close-half-sol-long-if-btc-dips fired at slot 477551056: BTC 45696 vs 45700, SOL Some(5661)",
        ]
    );
}

#[test]
fn a_firing_id_is_stable_across_replays() {
    let a = replay(&orders());
    let b = replay(&orders());
    assert_eq!(a, b);
    let Step::Fired {
        client_order_id, ..
    } = a[1].step
    else {
        panic!("{:?}", a[1]);
    };
    let id = triggers::firing_id("close-half-sol-long-if-btc-dips", 1);
    assert_eq!(
        client_order_id,
        u128::from_le_bytes(id[..16].try_into().unwrap())
    );
}

/// The firing drives the target: 50% of a 1,811-lot SOL long is 905, and a read after the
/// fill finishes it.
#[test]
fn the_dip_firing_closes_half_the_sol_long() {
    let mut market = CrossMarket::default();
    for o in orders() {
        market.arm(o).unwrap();
    }
    let (btc, _) = ids();
    let fired = market.on_mark(btc, 477_551_056, 45_696.0);
    assert_eq!(fired.len(), 1);
    let id = "close-half-sol-long-if-btc-dips";
    let Some(steps) = market.on_position(id, 477_551_057, 1_811, 5_686) else {
        panic!("no step");
    };
    assert!(matches!(steps[..], [Step::Close { base_lots: 905, .. }]));
    // A read before the IOC settles sends nothing; the one after finishes the order.
    assert_eq!(market.on_position(id, 477_551_058, 1_811, 5_686), None);
    market.close_settled(id, 477_551_060);
    assert_eq!(
        market.on_position(id, 477_551_060, 906, 5_686),
        Some(vec![Step::Done { slot: 477_551_060 }])
    );
}
