//! The bracket's two-leg placement, built for a real trader from saved fixtures.

use pao::executor::{
    Delegation, Executor, NativeStop, metadata_from_json, our_builder, store_from_json,
};
use pao::trailing::PositionSide;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn who() -> Delegation {
    Delegation {
        trader_account: "M5dSGmLauQHWJvZ9h6jtB4PLt1ajZptNNEjvKPFfbaq"
            .parse()
            .unwrap(),
        signer: "4AfGJyRFPTFWcpYSfM8TRpNfU5Te8swY6wBXbLMoxd4z"
            .parse()
            .unwrap(),
        subaccount_index: 0,
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn a_long_bracket_carries_both_triggers_and_refuses_a_take_profit_under_the_stop() {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let store =
        store_from_json(&std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap())
            .unwrap();
    let executor = Executor::new(&metadata, store, our_builder());
    let stop = NativeStop::with_slippage(PositionSide::Long, 5_862, 200);
    let tp = NativeStop::with_slippage(PositionSide::Long, 6_150, 200);
    let ix = executor
        .place_bracket(who(), &metadata, "SOL", stop, tp)
        .unwrap();
    assert!(contains(&ix.data, &5_862u64.to_le_bytes()));
    assert!(contains(&ix.data, &6_150u64.to_le_bytes()));
    let err = executor
        .place_bracket(who(), &metadata, "SOL", tp, stop)
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "the take-profit 5862 isn't beyond the stop 6150"
    );
}
