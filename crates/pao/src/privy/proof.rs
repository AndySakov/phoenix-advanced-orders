//! `pao privy proof [trader]`: shows the policy holding on Privy itself. Creates (or reuses)
//! the policy and the trader's wallet, then asks Privy, bypassing the local check, to sign a
//! system transfer, a Phoenix withdraw and a Flight placement, all from that wallet. Only the
//! placement should come back signed; it is then simulated against mainnet with signature
//! checks on, so the RPC checks Privy's signature over the exact bytes. Nothing is sent.

use phoenix_rise::ix::constants::get_associated_token_address;
use phoenix_rise::ix::withdraw_funds::{WithdrawFundsParams, create_withdraw_funds_ix};
use serde_json::json;
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_instruction::{AccountMeta, Instruction};
use solana_message::{Hash, Message};
use solana_pubkey::Pubkey;

use super::{Privy, Signed};
use crate::executor::{Delegation, Executor, NativeStop};
use crate::register::SYSTEM;
use crate::rpc::SolanaRpc;

/// A Phoenix trader account (Temi's, pda 0 sub 0, from `pao register-page`). Public key only.
const DEFAULT_TRADER: &str = "27M9AcMzK8p6S5T5kJtyiPRDGaNT8pVxBjmbe3r4cYLD";

fn legacy(ixs: &[Instruction], payer: Pubkey, blockhash: Hash) -> Vec<u8> {
    let message = Message::new_with_blockhash(ixs, Some(&payer), &blockhash);
    let n = message.header.num_required_signatures;
    let mut tx = vec![n];
    tx.extend(std::iter::repeat_n(0u8, 64 * usize::from(n)));
    tx.extend(message.serialize());
    tx
}

pub async fn run(args: Vec<String>) -> anyhow::Result<()> {
    anyhow::ensure!(args.len() <= 1, "usage: pao privy proof [trader_account]");
    let trader: Pubkey = args
        .first()
        .map_or(DEFAULT_TRADER, String::as_str)
        .parse()?;
    let privy = Privy::from_env(std::path::Path::new("keys"))?.ok_or_else(|| {
        anyhow::anyhow!("PRIVY_APP_ID and PRIVY_APP_SECRET must be set (2password run --env ...)")
    })?;
    let rpc = SolanaRpc::from_env();
    let metadata =
        crate::executor::metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = crate::executor::store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;

    let w = privy.wallet_for(trader).await?;
    let wallet = w.address.parse::<Pubkey>()?;
    println!("Privy app {}", privy.client().app_id());
    println!("policy  {}", w.policy_id);
    println!(
        "wallet  {} ({}) for trader {trader}",
        w.address, w.wallet_id
    );
    let got = privy.client().get_wallet(&w.wallet_id).await?;
    println!(
        "Privy says the wallet carries policies {:?}\n",
        got.policy_ids
    );

    let latest = rpc
        .call("getLatestBlockhash", json!([{"commitment": "confirmed"}]))
        .await?;
    let blockhash = Hash::new_from_array(
        bs58::decode(latest["value"]["blockhash"].as_str().unwrap_or_default())
            .into_vec()?
            .try_into()
            .map_err(|_| anyhow::anyhow!("bad blockhash"))?,
    );
    let budget =
        ComputeBudgetInstruction::set_compute_unit_limit(crate::executor::COMPUTE_UNIT_LIMIT);

    let mut transfer = vec![2, 0, 0, 0];
    transfer.extend(1_000_000u64.to_le_bytes());
    let transfer = Instruction {
        program_id: SYSTEM,
        accounts: vec![
            AccountMeta::new(wallet, true),
            AccountMeta::new(trader, false),
        ],
        data: transfer,
    };

    let keys = metadata.keys();
    let mint: Pubkey = keys.canonical_mint.parse()?;
    let parse = |v: &[String]| -> anyhow::Result<Vec<Pubkey>> {
        v.iter().map(|k| Ok(k.parse()?)).collect()
    };
    let withdraw: Instruction = create_withdraw_funds_ix(
        WithdrawFundsParams::builder()
            .trader(wallet)
            .trader_account(trader)
            .perp_asset_map(keys.perp_asset_map.parse()?)
            .global_vault(keys.global_vault.parse()?)
            .trader_token_account(get_associated_token_address(&wallet, &mint)?)
            .global_trader_index(parse(&keys.global_trader_index)?)
            .active_trader_buffer(parse(&keys.active_trader_buffer)?)
            .withdraw_queue(keys.withdraw_queue.parse()?)
            .amount(1_000_000)
            .build()?,
    )?
    .into();

    let ex = Executor::new(&metadata, store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: trader,
        signer: wallet,
        subaccount_index: 0,
    };
    let stop = NativeStop::with_slippage(crate::trailing::PositionSide::Long, 50_000, 50);
    let place = ex.wrap(ex.place_stop(who, &metadata, "SOL", stop)?, who)?;
    anyhow::ensure!(
        place.program_id == crate::register::FLIGHT,
        "placement not Flight-wrapped"
    );

    let cancel = ex.cancel_stop(who, &metadata, "SOL", 1)?;
    let cases = [
        (
            "system transfer of 0.001 SOL",
            legacy(&[budget.clone(), transfer], wallet, blockhash),
            false,
        ),
        (
            "Phoenix withdraw_funds of 1 USDC",
            legacy(&[budget.clone(), withdraw], wallet, blockhash),
            false,
        ),
        (
            "Phoenix cancel_conditional_order",
            legacy(&[budget.clone(), cancel], wallet, blockhash),
            true,
        ),
        (
            "Flight proxy_instruction (native stop on SOL)",
            legacy(&[budget, place], wallet, blockhash),
            true,
        ),
    ];
    let mut ok = true;
    let mut allowed_signed = None;
    for (name, tx, want_signed) in cases {
        let local = super::check(&tx).map_or_else(
            |e| format!("local check refuses: {e}"),
            |()| "local check allows".into(),
        );
        let outcome = privy.client().sign_transaction(&w.wallet_id, &tx).await?;
        let line = match &outcome {
            Signed::Signed(_) => "Privy SIGNED".to_string(),
            Signed::Refused { status, message } => format!("Privy REFUSED ({status}): {message}"),
        };
        let as_expected = matches!(outcome, Signed::Signed(_)) == want_signed;
        ok &= as_expected;
        println!(
            "{name}\n  {local}\n  {line}  [{}]",
            if as_expected {
                "as expected"
            } else {
                "UNEXPECTED"
            }
        );
        if let Signed::Signed(bytes) = outcome
            && name.starts_with("Flight")
        {
            allowed_signed = Some(bytes);
        }
    }

    if let Some(signed) = allowed_signed {
        let r = rpc
            .call(
                "simulateTransaction",
                json!([base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &signed), {
                    "encoding": "base64",
                    "sigVerify": true,
                    "replaceRecentBlockhash": false,
                    "commitment": "confirmed",
                }]),
            )
            .await;
        println!("\nThe signed placement, simulated on mainnet with sigVerify on (never sent):");
        match r {
            Ok(v) => {
                println!(
                    "  signature accepted by the RPC; result err = {}",
                    v["value"]["err"]
                );
                for l in v["value"]["logs"].as_array().into_iter().flatten().take(12) {
                    println!("    {}", l.as_str().unwrap_or_default());
                }
            }
            Err(e) => {
                ok = false;
                println!("  {e}");
            }
        }
    }
    anyhow::ensure!(ok, "the policy did not behave as expected");
    Ok(())
}
