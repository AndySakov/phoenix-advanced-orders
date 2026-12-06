//! The executor's instructions, byte for byte, for a real trader's position (fixtures saved
//! from Phoenix's public API on 2026-12-05). Discriminants are computed outside the SDK:
//! `sha256("global:<name>")[..8]`.

use pao::executor::{
    Delegation, Executor, ReduceOnlyIoc, metadata_from_json, our_builder, render_instruction,
    store_from_json,
};
use phoenix_rise::ix::types::Side;
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn pk(s: &str) -> Pubkey {
    s.parse().unwrap()
}

/// `M5dSGm…`, a cross-margin SOL long of 1,159 base lots whose position authority is
/// `4AfGJy…`, closed by a reduce-only IOC sell at 55.44.
fn who() -> Delegation {
    Delegation {
        trader_account: pk("M5dSGmLauQHWJvZ9h6jtB4PLt1ajZptNNEjvKPFfbaq"),
        signer: pk("4AfGJyRFPTFWcpYSfM8TRpNfU5Te8swY6wBXbLMoxd4z"),
        subaccount_index: 0,
    }
}

fn order() -> ReduceOnlyIoc {
    ReduceOnlyIoc {
        symbol: "SOL".into(),
        side: Side::Ask,
        base_lots: 1159,
        limit_price: 55.44,
        client_order_id: 1,
    }
}

async fn build() -> (Instruction, Instruction) {
    let metadata =
        metadata_from_json(&std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap())
            .unwrap();
    let store =
        store_from_json(&std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap())
            .unwrap();
    let executor = Executor::new(&metadata, store, our_builder());
    let ix = executor.reduce_only_ioc(who(), &order()).await.unwrap();
    let wrapped = executor.wrap(ix.clone(), who()).unwrap();
    (ix, wrapped)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn the_reduce_only_ioc_is_a_phoenix_market_order_signed_by_the_position_authority() {
    let (ix, _) = build().await;
    assert_eq!(
        ix.program_id,
        pk("EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih")
    );
    assert_eq!(
        ix.data[..8],
        [0x5a, 0x76, 0xc0, 0xfc, 0xc0, 0x63, 0x27, 0x91]
    );
    let signers: Vec<Pubkey> = ix
        .accounts
        .iter()
        .filter(|a| a.is_signer)
        .map(|a| a.pubkey)
        .collect();
    assert_eq!(signers, vec![who().signer]);
    assert!(
        ix.accounts
            .iter()
            .any(|a| a.pubkey == who().trader_account && a.is_writable)
    );
    assert!(contains(&ix.data, &1159u64.to_le_bytes()));
    assert!(contains(&ix.data, &1u128.to_le_bytes()));
}

#[tokio::test]
async fn flight_wraps_the_order_verbatim_with_the_position_authority_tail() {
    let (ix, wrapped) = build().await;
    assert_eq!(
        wrapped.program_id,
        pk("F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W")
    );
    assert_eq!(
        wrapped.data[..8],
        [0x18, 0x9a, 0x38, 0x68, 0x6a, 0x08, 0x23, 0x07]
    );
    assert!(
        wrapped.data.ends_with(&ix.data),
        "inner data is appended as is"
    );
    assert!(wrapped.accounts.iter().any(|a| a.pubkey == our_builder()));
    assert!(
        wrapped.accounts.len() > ix.accounts.len(),
        "{} wrapped accounts, {} inner",
        wrapped.accounts.len(),
        ix.accounts.len()
    );
    let signers: Vec<Pubkey> = wrapped
        .accounts
        .iter()
        .filter(|a| a.is_signer)
        .map(|a| a.pubkey)
        .collect();
    assert_eq!(signers, vec![who().signer]);
}

#[tokio::test]
async fn the_instructions_match_their_golden_bytes() {
    let (ix, wrapped) = build().await;
    let rendered = format!(
        "# unwrapped\n{}\n# flight\n{}",
        render_instruction(&ix),
        render_instruction(&wrapped)
    );
    let path = format!("{ROOT}/data/golden/reduce_only_ioc.txt");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(rendered, std::fs::read_to_string(&path).unwrap());
}

#[test]
fn the_stand_in_builder_is_the_registered_one_scouted_on_chain() {
    let stand_in = pao::executor::stand_in_builder();
    assert_eq!(
        phoenix_rise::ix::flight::get_flight_builder_state_address(&stand_in).unwrap(),
        "yqxoCAMbm2QtRdXYweAFheSumzN87ERNEKFQWY3K1BC"
            .parse()
            .unwrap()
    );
    assert_eq!(
        phoenix_rise::ix::prelude::get_trader_address(&stand_in, 0, 0),
        "8yg2JR7UxPgyjkLrT35pCAtvJ5HfwsBMVLUzbqdsAvoM"
            .parse()
            .unwrap()
    );
    assert_ne!(stand_in, our_builder());
}

#[test]
fn our_builder_is_the_one_temi_registered() {
    let ours = pao::executor::our_builder();
    assert_eq!(
        phoenix_rise::ix::flight::get_flight_builder_state_address(&ours).unwrap(),
        "GSJR4pT4rKJ59th8oLgLSpbXx5ww913pfg75nVHovnpD"
            .parse()
            .unwrap()
    );
    assert_eq!(
        phoenix_rise::ix::prelude::get_trader_address(&ours, 0, 0),
        "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap()
    );
}

#[test]
fn only_an_onboarded_builder_account_can_receive_fees() {
    use base64::Engine as _;
    let read = |name: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(
                std::fs::read_to_string(format!("{ROOT}/data/accounts/{name}.b64"))
                    .unwrap()
                    .trim(),
            )
            .unwrap()
    };
    // Registered directly with register_trader: flags 0x6, no CAN_DEPOSIT.
    assert!(!pao::chain::can_receive_fees(&read("builder-trader-27M9Ac-ours")).unwrap());
    // After Temi signed in to phoenix.trade: delegated to the app's key, still 0x6.
    assert!(
        !pao::chain::can_receive_fees(&read("builder-trader-27M9Ac-ours-after-app-signin"))
            .unwrap()
    );
    // Onboarded through Phoenix: flags 0x3e.
    assert!(pao::chain::can_receive_fees(&read("builder-trader-8yg2JR-stand-in")).unwrap());
}
