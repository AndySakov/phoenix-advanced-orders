//! A recorded Phoenix mark stream replays through the core to a fixed summary.

use pao::recording::{MarkConfig, replay};

#[test]
fn the_recorded_sol_btc_session_replays_to_its_summary() {
    let file = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/marks/sol-btc-60s.det"
    ))
    .unwrap();
    let (config, summary) = replay(&file).unwrap();
    assert_eq!(
        config,
        MarkConfig {
            symbols: vec!["SOL".into(), "BTC".into()],
            seconds: 60,
        }
    );
    assert_eq!(
        summary,
        "BTC: 1172 ticks, 258 updates, slots 477547729..477548010, first 45906 last 46105 low 45567 high 46126\n\
         SOL: 1173 ticks, 258 updates, slots 477547729..477548010, first 55.8 last 56.07 low 55.52 high 56.33\n"
    );
}

#[test]
#[should_panic(expected = "replay diverged")]
fn a_core_that_stops_early_diverges() {
    let file = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/marks/sol-btc-60s.det"
    ))
    .unwrap();
    let r = det::Replay::new(det::file::decode_log_file(&file).unwrap());
    r.config().unwrap();
    let mut events = r.events::<pao::mark::MarkTick>();
    r.clone()
        .run(async { pao::core::summarise_marks(&mut events, Some(10)).await });
}
