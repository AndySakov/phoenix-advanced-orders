//! `withdraw <trader_account> [usdc]`: check that a trader's position authority can't
//! withdraw, by simulation. Nothing is signed or sent.
//!
//! Three `WithdrawFunds` requests for `usdc` (default 1) from a real delegated trader:
//! signed by its position authority into the position authority's own token account, signed
//! by its position authority into the owner's token account, and the control, signed by the
//! owner wallet. A public funded wallet pays the fees and creates the token accounts, so
//! neither the owner nor the position authority signs anything but the withdraw itself.

use pao::chain;
use pao::executor::{metadata_from_json, simulate, unsigned_transaction};
use pao::rpc::SolanaRpc;
use phoenix_rise::ix::constants::get_associated_token_address;
use phoenix_rise::ix::create_ata::create_associated_token_account_idempotent_ix;
use phoenix_rise::ix::withdraw_funds::{WithdrawFundsParams, create_withdraw_funds_ix};
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;

/// An ordinary Phoenix trader's owner wallet holding about 15.7 SOL on 2026-12-05 (as in
/// `register`). Public key only: it pays fees and token-account rent in the simulation.
const FUNDED: Pubkey = solana_pubkey::pubkey!("FzHyfGH8cRVD8kEosWeRaJftNX2W4cCT8iJwTQCWfbBJ");

fn withdraw(
    metadata: &phoenix_rise::api::PhoenixMetadata,
    signer: Pubkey,
    trader_account: Pubkey,
    to_wallet: Pubkey,
    amount: u64,
) -> anyhow::Result<Vec<Instruction>> {
    let keys = metadata.keys();
    let mint: Pubkey = keys.canonical_mint.parse()?;
    let parse = |v: &[String]| -> anyhow::Result<Vec<Pubkey>> {
        v.iter().map(|k| Ok(k.parse()?)).collect()
    };
    let destination = get_associated_token_address(&to_wallet, &mint)?;
    let params = WithdrawFundsParams::builder()
        .trader(signer)
        .trader_account(trader_account)
        .perp_asset_map(keys.perp_asset_map.parse()?)
        .global_vault(keys.global_vault.parse()?)
        .trader_token_account(destination)
        .global_trader_index(parse(&keys.global_trader_index)?)
        .active_trader_buffer(parse(&keys.active_trader_buffer)?)
        .withdraw_queue(keys.withdraw_queue.parse()?)
        .amount(amount)
        .build()?;
    Ok(vec![
        create_associated_token_account_idempotent_ix(FUNDED, to_wallet, mint)?.into(),
        create_withdraw_funds_ix(params)?.into(),
    ])
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(
        (1..=2).contains(&args.len()),
        "usage: withdraw <trader_account> [usdc]"
    );
    let trader_account: Pubkey = args[0].parse()?;
    let usdc: f64 = args.get(1).map(|s| s.parse()).transpose()?.unwrap_or(1.0);
    // The canonical mint has 6 decimals: 1 USDC is 1,000,000 base units.
    let amount = (usdc * 1_000_000.0).round() as u64;
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let rpc = SolanaRpc::from_env();
    let t = chain::trader(&rpc, trader_account).await?;
    anyhow::ensure!(
        t.position_authority != t.authority,
        "{trader_account} has no delegated position authority"
    );
    println!("trader {trader_account} at slot {}", t.slot);
    println!("  owner wallet       {}", t.authority);
    println!("  position authority {}", t.position_authority);
    println!("  fee payer          {FUNDED} (public, funded; signs nothing else)");
    println!("withdraw {usdc} USDC ({amount} base units), simulated, never sent\n");

    let phoenix: Pubkey = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih".parse()?;
    for (label, signer, to) in [
        (
            "position authority signs, into its own token account",
            t.position_authority,
            t.position_authority,
        ),
        (
            "position authority signs, into the owner's token account",
            t.position_authority,
            t.authority,
        ),
        (
            "control: the owner signs, into the owner's token account",
            t.authority,
            t.authority,
        ),
    ] {
        let ixs = withdraw(&metadata, signer, trader_account, to, amount)?;
        let sim = simulate(&rpc, &unsigned_transaction(&ixs, FUNDED)).await?;
        let outcome = match &sim.err {
            None => format!("ok, {:?} CU", sim.units_consumed),
            Some(e) => {
                let name = e["InstructionError"][1]["Custom"]
                    .as_u64()
                    .and_then(|c| {
                        phoenix_rise::ix::diagnostics::decode_program_error(
                            &phoenix,
                            u32::try_from(c).ok()?,
                        )
                    })
                    .map_or(String::new(), |i| format!(" {}", i.name));
                format!(
                    "FAILED at instruction {}{name}: {e}",
                    e["InstructionError"][0]
                )
            }
        };
        println!("== {label}\n   sim at slot {}: {outcome}", sim.slot);
        for l in sim
            .logs
            .iter()
            .filter(|l| l.contains("Error") || l.contains("error") || l.contains("failed"))
            .take(3)
        {
            println!("   {l}");
        }
    }
    Ok(())
}
