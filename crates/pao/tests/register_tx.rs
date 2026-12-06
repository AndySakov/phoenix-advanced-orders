//! The registration transaction `pao register-page` asks a wallet to sign, and the check that
//! decides whether the page offers signing at all.

use pao::register::{
    Created, Decoded, Review, SimulationView, check, decode, fee_bps, instructions,
    invoked_programs, landed_warnings, pinned_builder_state, pinned_instructions,
    pinned_trader_account, pinned_transaction, refusals, transaction,
};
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

/// `transaction(WALLET, [7; 32])`, all 445 bytes: one empty signature, header 1/0/6, nine
/// keys, the blockhash, then register_trader and register_builder with their account indices.
const TX_HEX: &str = concat!(
    "010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "000000000000000000000000000000000001000609deb0eb3e429a49f61c86fa9daae3a3f61acbac39f1b50b9e3c494d",
    "2a07f0b87d3074fcac4b5b06da85b70871e94262e872cf9027140f61fcf8ffe2d153d5211675f691e79d57fd51cc1ceb",
    "93031f0b9160815c16138c9cd7d7de996f2cd71350000000000000000000000000000000000000000000000000000000",
    "00000000001daf2f5c33d26c9b55ff98f9377adc2fc612029fc9230d5925a8e1a45a4e47ca73b13759bc2f0893640c8d",
    "3ee07693e972488f70d8f66a66194a976b604ff3f6ce70d6fb568e43ebfc964a90156c3be9563b0817067cab694ebc83",
    "efddb37e86d032bff7048d3c1b0accbac603995c20d7ff7bcaf0e889aad03ba82898ab6353e85726c0b2b5bcfaf6668b",
    "7c1b8369fb01c9985fcc167f0b4299bf1d7d1ec2a5070707070707070707070707070707070707070707070707070707",
    "070707070702060706080400000103124bf3e0a701053320010000000000000000000706050600010203126dc76d244f",
    "ef68ad00000500000000000000",
);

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

#[test]
fn the_whole_transaction_is_pinned() {
    let tx = transaction(WALLET, blockhash()).unwrap();
    assert_eq!(hex(&tx), TX_HEX);
    assert_eq!(tx.len(), 445);
    // What `check` compares against is written out by hand, not built by phoenix-rise.
    assert_eq!(instructions(WALLET).unwrap(), pinned_instructions(WALLET));
    assert_eq!(pinned_transaction(WALLET, blockhash()), tx);
    assert_eq!(pinned_trader_account(WALLET), TRADER);
    assert_eq!(pinned_builder_state(WALLET), BUILDER_STATE);
}

#[test]
fn the_check_refuses_a_changed_account_list() {
    let mut ixs = instructions(WALLET).unwrap();
    ixs[1]
        .accounts
        .push(AccountMeta::new_readonly(OTHER, false));
    let err = check(&signed_tx(&ixs, WALLET), WALLET).unwrap_err();
    assert!(err.contains("not exactly"), "{err}");
    let mut ixs = instructions(WALLET).unwrap();
    ixs[0].accounts.swap(1, 2);
    let err = check(&signed_tx(&ixs, WALLET), WALLET).unwrap_err();
    assert!(err.contains("not exactly"), "{err}");
}

/// The review `5tzFki…` got from mainnet (data/shadow/register-page-check-fresh-wallet.txt).
fn offered() -> (Review, Vec<Pubkey>) {
    let created = |name: &str, bytes, lamports| Created {
        name: name.into(),
        address: String::new(),
        bytes,
        lamports,
        rent_exempt_minimum: Some(lamports),
    };
    let review = Review {
        authority: "5tzFkiKscXHK5ZXCGbXZxdw7gTjjD1mBwuoFbhUvuAi9".into(),
        trader_account: "GQg6bmcxLBaXENqkVBqSYVU7VLBfeFHWXxAZGfzrfnyS".into(),
        builder_state: "6ycH322SV8Nrn1yayQPosyNoG6cQDAMemeH4kqeJ2cnq".into(),
        blockhash: None,
        instructions: Vec::new(),
        creates: vec![
            created("trader account", 1520, 8_371_840),
            created("builder_state", 216, 1_747_520),
        ],
        balance_before: Some(66_364_542_729),
        balance_after: Some(66_354_418_369),
        lamports_out: Some(10_124_360),
        network_fee: Some(5000),
        builder_fee_bps: Some(5),
        simulation: Some(SimulationView {
            slot: 478_287_193,
            err: None,
            units_consumed: Some(33_046),
            logs: Vec::new(),
        }),
        refusals: Vec::new(),
        transaction: None,
    };
    (review, vec![PHOENIX, SYSTEM, FLIGHT])
}

#[test]
fn a_clean_simulation_is_offered() {
    let (review, invoked) = offered();
    assert_eq!(refusals(&review, &invoked), Vec::<String>::new());
}

#[test]
fn each_simulation_problem_is_refused() {
    type Change = fn(&mut Review, &mut Vec<Pubkey>);
    let cases: [(&str, Change, &[&str]); 7] = [
        (
            "simulation failed",
            |r, _| {
                r.simulation.as_mut().unwrap().err = Some(serde_json::json!("InvalidAccountForFee"))
            },
            &["simulation failed: \"InvalidAccountForFee\""],
        ),
        (
            "another program",
            |_, i| i.push(OTHER),
            &[
                "the simulation invoked another program, E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ",
            ],
        ),
        (
            "builder_state not created",
            |r, _| {
                r.creates.pop();
                r.lamports_out = Some(8_376_840);
            },
            &["expected the trader account and builder_state to be created, got 1"],
        ),
        (
            "fee_bps 6",
            |r, _| r.builder_fee_bps = Some(6),
            &["builder_state after the simulation has fee_bps Some(6), not 5"],
        ),
        (
            "more than rent in a new account",
            |r, _| {
                r.creates[1].lamports += 1_000_000;
                r.lamports_out = Some(11_124_360);
            },
            &[
                "the builder_state would hold 2747520 lamports, not its rent-exempt minimum Some(1747520)",
            ],
        ),
        (
            "lamports out beyond rent and fee",
            |r, _| r.lamports_out = Some(10_124_361),
            &[
                "lamports leaving the wallet (Some(10124361)) aren't the new accounts' rent (10119360) plus the network fee (Some(5000))",
            ],
        ),
        (
            "no fee quoted",
            |r, _| r.network_fee = None,
            &[
                "lamports leaving the wallet (Some(10124360)) aren't the new accounts' rent (10119360) plus the network fee (None)",
            ],
        ),
    ];
    for (label, change, want) in cases {
        let (mut review, mut invoked) = offered();
        change(&mut review, &mut invoked);
        assert_eq!(refusals(&review, &invoked), want, "{label}");
    }
}

#[test]
fn what_the_wallet_added_is_flagged() {
    let ids = |ks: &[&str]| ks.iter().map(|k| (*k).to_string()).collect::<Vec<_>>();
    let ours = ids(&[&PHOENIX.to_string(), &FLIGHT.to_string()]);
    assert_eq!(
        landed_warnings(&ours, Some(10_124_360), Some(10_124_360)),
        Vec::<String>::new()
    );
    let added = ids(&[
        "ComputeBudget111111111111111111111111111111",
        "L2TExMFKdjpN9kozasaurPirfHy9P8sbXoAN1qA3S95",
        &PHOENIX.to_string(),
        &FLIGHT.to_string(),
        "11111111111111111111111111111111",
    ]);
    assert_eq!(
        landed_warnings(&added, Some(10_134_360), Some(10_124_360)),
        [
            "the wallet added a ComputeBudget instruction (a priority fee)",
            "the wallet added a Lighthouse instruction (Phantom's transaction guard)",
            "the landed transaction also called 11111111111111111111111111111111",
            "10134360 lamports left the wallet, 10000 more than the 10124360 reviewed",
        ]
    );
}
