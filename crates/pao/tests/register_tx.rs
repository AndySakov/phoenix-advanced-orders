//! The registration transaction `pao register-page` asks a wallet to sign, and the check that
//! decides whether the page offers signing at all.

use pao::register::{Decoded, check, decode, fee_bps, instructions, invoked_programs, transaction};
use phoenix_rise::ix::flight::{RegisterBuilderParams, create_register_builder_ix};
use phoenix_rise::ix::prelude::get_trader_address;
use solana_instruction::{AccountMeta, Instruction};
use solana_message::{Hash, Message};
use solana_pubkey::{Pubkey, pubkey};

const WALLET: Pubkey = pubkey!("FzHyfGH8cRVD8kEosWeRaJftNX2W4cCT8iJwTQCWfbBJ");
const OTHER: Pubkey = pubkey!("E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ");
const PHOENIX: Pubkey = pubkey!("EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih");
const FLIGHT: Pubkey = pubkey!("F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W");
const SYSTEM: Pubkey = pubkey!("11111111111111111111111111111111");
/// WALLET's trader account at pda 0, sub 0, and its builder_state.
const TRADER: Pubkey = pubkey!("4GA2wLAfYMK8QVE3ryJjiTcDPhNbnpqpHWC7t7SQj45b");
const BUILDER_STATE: Pubkey = pubkey!("8wUmZi17MFNepfb9nDNFSjSnam12xWCpFPW92XQhmTq9");

fn blockhash() -> Hash {
    Hash::new_from_array([7; 32])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn signed_tx(ixs: &[Instruction], payer: Pubkey) -> Vec<u8> {
    let message = Message::new_with_blockhash(ixs, Some(&payer), &blockhash());
    let n = message.header.num_required_signatures;
    let mut tx = vec![n];
    tx.extend(std::iter::repeat_n(0u8, 64 * usize::from(n)));
    tx.extend(message.serialize());
    tx
}

#[test]
fn it_is_register_trader_then_register_builder_and_nothing_else() {
    let ixs = instructions(WALLET).unwrap();
    let [trader, builder] = &ixs[..] else {
        panic!("{} instructions", ixs.len());
    };
    assert_eq!(trader.program_id, PHOENIX);
    // register_trader: discriminant, max_positions 1 (u32), preference bits 0, pda 0, sub 0.
    assert_eq!(hex(&trader.data), "4bf3e0a70105332001000000000000000000");
    assert_eq!(builder.program_id, FLIGHT);
    // register_builder: discriminant, pda 0, sub 0, fee_bps 5 (u64).
    assert_eq!(hex(&builder.data), "6dc76d244fef68ad00000500000000000000");

    let d = decode(&transaction(WALLET, blockhash()).unwrap()).unwrap();
    assert_eq!(
        d,
        Decoded {
            signers: vec![WALLET],
            blockhash: blockhash(),
            instructions: vec![
                (PHOENIX, trader.data.clone()),
                (FLIGHT, builder.data.clone())
            ],
        }
    );
    let names: Vec<_> = check(&transaction(WALLET, blockhash()).unwrap(), WALLET)
        .unwrap()
        .lines
        .into_iter()
        .map(|l| format!("{} {}: {}", l.program, l.name, l.detail))
        .collect();
    assert_eq!(
        names,
        [
            "Phoenix register_trader: max_positions 1, trader_pda_index 0, subaccount_index 0",
            "Flight register_builder: fee_bps 5, trader_pda_index 0, subaccount_index 0",
        ]
    );
}

#[test]
fn the_fee_is_5_bps() {
    let ixs = instructions(WALLET).unwrap();
    assert_eq!(ixs[1].data[10..18], 5u64.to_le_bytes());
}

#[test]
fn the_connected_key_is_payer_trader_and_builder_authority() {
    let ixs = instructions(WALLET).unwrap();
    let keys = |ix: &Instruction| -> Vec<(Pubkey, bool, bool)> {
        ix.accounts
            .iter()
            .map(|a| (a.pubkey, a.is_signer, a.is_writable))
            .collect()
    };
    let trader = keys(&ixs[0]);
    assert_eq!(trader[3], (WALLET, true, true), "payer");
    assert_eq!(trader[4], (WALLET, false, false), "trader");
    assert_eq!(trader[5], (TRADER, false, true), "trader account");
    let builder = keys(&ixs[1]);
    assert_eq!(builder[2], (WALLET, true, true), "builder authority");
    assert_eq!(builder[3], (TRADER, false, true), "trader account");
    assert_eq!(builder[4], (BUILDER_STATE, false, true), "builder_state");
    for ix in &ixs {
        let signers: Vec<_> = ix
            .accounts
            .iter()
            .filter(|a| a.is_signer)
            .map(|a| a.pubkey)
            .collect();
        assert_eq!(signers, [WALLET]);
    }
    assert_eq!(get_trader_address(&WALLET, 0, 0), TRADER);

    let tx = transaction(WALLET, blockhash()).unwrap();
    assert_eq!(tx[0], 1, "one signature");
    assert_eq!(tx[1..65], [0; 64], "left for the wallet");
}

#[test]
fn the_check_refuses_anything_else() {
    let ours = instructions(WALLET).unwrap();
    let transfer = Instruction {
        program_id: SYSTEM,
        accounts: vec![
            AccountMeta::new(WALLET, true),
            AccountMeta::new(OTHER, false),
        ],
        data: [2u32.to_le_bytes().as_slice(), &1_000_000u64.to_le_bytes()].concat(),
    };
    let fee_6 = Instruction::from(
        create_register_builder_ix(
            RegisterBuilderParams::builder()
                .trader_authority(WALLET)
                .trader_account(TRADER)
                .fee_bps(6)
                .build()
                .unwrap(),
        )
        .unwrap(),
    );
    let more_positions = pao::register::register_trader(WALLET, WALLET, 128, 0).unwrap();
    let mut signed = transaction(WALLET, blockhash()).unwrap();
    signed[1] = 1;

    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "built for another wallet",
            transaction(OTHER, blockhash()).unwrap(),
            "signers are",
        ),
        (
            "a transfer appended",
            signed_tx(
                &[ours[0].clone(), ours[1].clone(), transfer.clone()],
                WALLET,
            ),
            "3 instructions",
        ),
        (
            "a transfer instead of register_trader",
            signed_tx(&[transfer, ours[1].clone()], WALLET),
            "not Phoenix then Flight",
        ),
        (
            "a compute-budget instruction first",
            pao::executor::unsigned_transaction(&ours, WALLET),
            "3 instructions",
        ),
        (
            "fee_bps 6",
            signed_tx(&[ours[0].clone(), fee_6], WALLET),
            "fee_bps is Some(6)",
        ),
        (
            "128 positions",
            signed_tx(&[more_positions, ours[1].clone()], WALLET),
            "not exactly",
        ),
        ("another fee payer", signed_tx(&ours, OTHER), "signers are"),
        ("a filled signature slot", signed, "not exactly"),
        (
            "a new trader account at pda 1",
            signed_tx(
                &[
                    pao::register::register_trader(WALLET, WALLET, 1, 1).unwrap(),
                    pao::register::register_builder(WALLET, 1).unwrap(),
                ],
                WALLET,
            ),
            "not exactly",
        ),
    ];
    for (label, tx, why) in cases {
        let err = check(&tx, WALLET).expect_err(label);
        assert!(err.contains(why), "{label}: {err}");
    }
}

#[test]
fn logs_name_every_invoked_program() {
    let logs: Vec<String> = [
        "Program EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih invoke [1]",
        "Program 11111111111111111111111111111111 invoke [2]",
        "Program 11111111111111111111111111111111 success",
        "Program log: Instruction: RegisterTrader",
        "Program F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W invoke [1]",
        "Program 11111111111111111111111111111111 invoke [2]",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(invoked_programs(&logs), [PHOENIX, SYSTEM, FLIGHT]);
}

#[test]
fn builder_state_fee_is_read_at_80() {
    let mut state = vec![0u8; 216];
    state[80..88].copy_from_slice(&5u64.to_le_bytes());
    assert_eq!(fee_bps(&state), Some(5));
    assert_eq!(fee_bps(&state[..215]), None);
}
