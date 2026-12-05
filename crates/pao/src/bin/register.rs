//! `register`: simulate registering our local key as a Flight builder at 5 bps, without
//! sending anything. Each case is one `simulateTransaction` against mainnet with signature
//! checks off, so keys we don't hold can be named as signers.

use std::path::Path;

use pao::executor::{simulate_reading, unsigned_transaction};
use pao::rpc::SolanaRpc;
use phoenix_rise::ix::flight::{
    RegisterBuilderParams, create_register_builder_ix, get_flight_builder_state_address,
};
use phoenix_rise::ix::prelude::{
    RegisterTraderParams, create_register_trader_ix, get_trader_address,
};
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;

const FEE_BPS: u64 = 5;
/// An ordinary Phoenix trader's owner wallet holding about 15.7 SOL on 2026-12-05. Public
/// key only: it stands in for a funded payer so a case can get past fees and rent.
const FUNDED: Pubkey = solana_pubkey::pubkey!("FzHyfGH8cRVD8kEosWeRaJftNX2W4cCT8iJwTQCWfbBJ");

fn register_trader(
    payer: Pubkey,
    authority: Pubkey,
    max_positions: u64,
) -> anyhow::Result<Instruction> {
    register_trader_at(payer, authority, max_positions, 0)
}

fn register_trader_at(
    payer: Pubkey,
    authority: Pubkey,
    max_positions: u64,
    pda: u8,
) -> anyhow::Result<Instruction> {
    let params = RegisterTraderParams::builder()
        .payer(payer)
        .trader(authority)
        .trader_account(get_trader_address(&authority, pda, 0))
        .max_positions(max_positions)
        .trader_pda_index(pda)
        .subaccount_index(0)
        .build()?;
    Ok(create_register_trader_ix(params)?.into())
}

fn register_builder(authority: Pubkey) -> anyhow::Result<Instruction> {
    register_builder_at(authority, 0)
}

fn register_builder_at(authority: Pubkey, pda: u8) -> anyhow::Result<Instruction> {
    let params = RegisterBuilderParams::builder()
        .trader_authority(authority)
        .trader_account(get_trader_address(&authority, pda, 0))
        .trader_pda_index(pda)
        .fee_bps(FEE_BPS)
        .build()?;
    Ok(create_register_builder_ix(params)?.into())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let rpc = SolanaRpc::from_env();
    let ours = pao::delegate::delegate_pubkey(Path::new("keys"))?;
    let rent = |bytes: u64| {
        let rpc = &rpc;
        async move {
            anyhow::Ok(
                rpc.call(
                    "getMinimumBalanceForRentExemption",
                    serde_json::json!([bytes]),
                )
                .await?
                .as_u64()
                .unwrap_or_default(),
            )
        }
    };
    println!(
        "our key {ours}: {} lamports",
        pao::chain::lamports(&rpc, ours).await?
    );
    println!(
        "  trader account (pda 0, sub 0) {}: exists {}",
        get_trader_address(&ours, 0, 0),
        pao::chain::account_data(&rpc, get_trader_address(&ours, 0, 0))
            .await?
            .is_some()
    );
    println!(
        "  builder_state {}: exists {}",
        get_flight_builder_state_address(&ours)?,
        pao::chain::account_data(&rpc, get_flight_builder_state_address(&ours)?)
            .await?
            .is_some()
    );
    println!(
        "funded stand-in payer {FUNDED}: {} lamports; its trader (0, 0) exists {}, builder_state exists {}",
        pao::chain::lamports(&rpc, FUNDED).await?,
        pao::chain::account_data(&rpc, get_trader_address(&FUNDED, 0, 0))
            .await?
            .is_some(),
        pao::chain::account_data(&rpc, get_flight_builder_state_address(&FUNDED)?)
            .await?
            .is_some(),
    );
    println!(
        "rent-exempt minimum: builder_state (216 bytes) {}",
        rent(216).await?
    );

    println!(
        "funded wallet's trader at pda 1 {} exists {}",
        get_trader_address(&FUNDED, 1, 0),
        pao::chain::account_data(&rpc, get_trader_address(&FUNDED, 1, 0))
            .await?
            .is_some()
    );
    let cases: Vec<(&str, Pubkey, Vec<Instruction>, Pubkey, u8)> = vec![
        (
            "1. register_builder for our key, our key pays",
            ours,
            vec![register_builder(ours)?],
            ours,
            0,
        ),
        (
            "2. register_builder for our key, funded stand-in pays the fee only",
            FUNDED,
            vec![register_builder(ours)?],
            ours,
            0,
        ),
        (
            "3. register_trader (funded stand-in pays its rent) + register_builder for our key",
            FUNDED,
            vec![register_trader(FUNDED, ours, 128)?, register_builder(ours)?],
            ours,
            0,
        ),
        (
            "4. register_trader only (128 positions), for our key, funded stand-in pays",
            FUNDED,
            vec![register_trader(FUNDED, ours, 128)?],
            ours,
            0,
        ),
        (
            "4b. register_trader only (1 position), for our key, funded stand-in pays",
            FUNDED,
            vec![register_trader(FUNDED, ours, 1)?],
            ours,
            0,
        ),
        (
            "4c. our key pays everything: register_trader (1 position) + register_builder",
            ours,
            vec![register_trader(ours, ours, 1)?, register_builder(ours)?],
            ours,
            0,
        ),
        (
            "5. control: register_builder for the funded wallet itself (has lamports and a trader account)",
            FUNDED,
            vec![register_builder(FUNDED)?],
            FUNDED,
            0,
        ),
        (
            "6. control: the funded wallet registers a fresh 1-position trader (pda 1) and a builder on it, in one transaction",
            FUNDED,
            vec![
                register_trader_at(FUNDED, FUNDED, 1, 1)?,
                register_builder_at(FUNDED, 1)?,
            ],
            FUNDED,
            1,
        ),
    ];
    for (label, fee_payer, ixs, authority, pda) in cases {
        let trader = get_trader_address(&authority, pda, 0);
        let state = get_flight_builder_state_address(&authority)?;
        let read = [authority, trader, state];
        let tx = unsigned_transaction(&ixs, fee_payer);
        let sim = simulate_reading(&rpc, &tx, &read).await?;
        println!(
            "\n== {label}\n   slot {}, units {:?}, err {}",
            sim.slot,
            sim.units_consumed,
            sim.err.as_ref().map_or("none".into(), |e| e.to_string())
        );
        for l in &sim.logs {
            if l.contains("failed")
                || l.contains("Error")
                || l.contains("error")
                || l.contains("Instruction:")
                || l.contains("Phoenix")
                || l.contains("Flight")
                || l.contains("insufficient")
                || l.contains("Transfer:")
            {
                println!("   {l}");
            }
        }
        if sim.err.is_none() {
            for ((name, key), (data, lamports)) in ["authority", "trader account", "builder_state"]
                .iter()
                .zip(read)
                .zip(sim.accounts.iter().zip(&sim.lamports))
            {
                let len = data.as_ref().map(Vec::len);
                let mut line =
                    format!("   after: {name} {key}: {lamports:?} lamports, {len:?} bytes");
                if *name == "builder_state"
                    && let Some(d) = data.as_ref().filter(|d| d.len() == 216)
                {
                    line += &format!(
                        ", fee_bps {}",
                        u64::from_le_bytes(d[80..88].try_into().expect("8 bytes"))
                    );
                }
                println!("{line}");
            }
        }
    }
    Ok(())
}
