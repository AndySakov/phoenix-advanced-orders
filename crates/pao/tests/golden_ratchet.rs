//! The ratchet transaction's instructions, byte for byte: cancel the live native stop at
//! index 1 and place a trailing stop, Flight-wrapped, for `EZZecoTQ…` (a real SOL long with a
//! native stop at 52.20 on 2026-12-05). Discriminants are `sha256("global:<name>")[..8]`,
//! computed outside the SDK.

use pao::executor::{
    Delegation, Executor, NativeStop, metadata_from_json, placeholder_builder, render_instruction,
    store_from_json,
};
use pao::trailing::PositionSide;
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn pk(s: &str) -> Pubkey {
    s.parse().unwrap()
}

fn who() -> Delegation {
    Delegation {
        trader_account: pk("EZZecoTQipPxYw6Ub2dN2G74oa6pgkNAzYZK75isqhCq"),
        signer: pk("H1wegM169kg23qu8XJAHJfcX2NHwSBibKkBgsZw7tmnL"),
        subaccount_index: 0,
    }
}

fn ratchet() -> Vec<Instruction> {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let store =
        store_from_json(&std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap())
            .unwrap();
    let executor = Executor::new(&metadata, store, placeholder_builder());
    // 55.05 trailed 0.80% is 54.60; IOC 2% past it is 53.50.
    let stop = NativeStop::with_slippage(PositionSide::Long, 5460, 200);
    executor.ratchet(who(), &metadata, "SOL", 1, stop).unwrap()
}

#[test]
fn slippage_rounds_away_from_the_trigger() {
    assert_eq!(
        NativeStop::with_slippage(PositionSide::Long, 5460, 200).execution_ticks,
        5350
    );
    // 5563 * 1.02 = 5674.26, up to 5675.
    assert_eq!(
        NativeStop::with_slippage(PositionSide::Short, 5563, 200).execution_ticks,
        5675
    );
}

#[test]
fn slippage_past_the_range_clamps_instead_of_panicking() {
    assert_eq!(
        NativeStop::with_slippage(PositionSide::Long, 5000, 10_001).execution_ticks,
        0
    );
    assert_eq!(
        NativeStop::with_slippage(PositionSide::Short, u64::MAX, 200).execution_ticks,
        u64::MAX
    );
    assert_eq!(
        NativeStop::with_slippage(PositionSide::Short, 5000, u32::MAX).execution_ticks,
        2_147_488_648
    );
}

#[test]
fn the_ratchet_cancels_then_places_through_flight() {
    let ixs = ratchet();
    assert_eq!(ixs.len(), 2);
    let (cancel, place) = (&ixs[0], &ixs[1]);

    assert_eq!(
        cancel.program_id,
        pk("EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih")
    );
    // cancel_conditional_order, index 1, both legs disabled.
    assert_eq!(
        cancel.data,
        [0x52, 0x68, 0x19, 0x33, 0xf8, 0x36, 0x42, 0xb8, 1, 1, 1]
    );

    assert_eq!(
        place.program_id,
        pk("F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W")
    );
    assert_eq!(
        place.data[..8],
        [0x18, 0x9a, 0x38, 0x68, 0x6a, 0x08, 0x23, 0x07]
    );
    // The inner place_position_conditional_order follows the proxy discriminant.
    assert_eq!(
        place.data[8..16],
        [0x41, 0x6c, 0x53, 0x81, 0x4c, 0xc1, 0x5c, 0x8f]
    );
    let has = |needle: &[u8]| place.data.windows(needle.len()).any(|w| w == needle);
    assert!(has(&5460u64.to_le_bytes()), "trigger 54.60");
    assert!(has(&5350u64.to_le_bytes()), "execution 53.50");
    assert!(
        place
            .accounts
            .iter()
            .any(|a| a.pubkey == placeholder_builder())
    );

    // The position authority is the only signing key (the placement lists it twice: as
    // the trader wallet and as the rent payer).
    for ix in &ixs {
        let signers: std::collections::BTreeSet<Pubkey> = ix
            .accounts
            .iter()
            .filter(|a| a.is_signer)
            .map(|a| a.pubkey)
            .collect();
        assert_eq!(signers, [who().signer].into(), "{}", ix.program_id);
    }
}

#[test]
fn the_ratchet_matches_its_golden_bytes() {
    let rendered: String = ratchet()
        .iter()
        .map(render_instruction)
        .collect::<Vec<_>>()
        .join("\n");
    let path = format!("{ROOT}/data/golden/ratchet.txt");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(rendered, std::fs::read_to_string(&path).unwrap());
}
