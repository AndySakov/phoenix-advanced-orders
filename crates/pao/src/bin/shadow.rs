//! `shadow close <trader_account> <SYMBOL> <mark|live> [percent]`: build the reduce-only IOC that
//! closes `percent` (default 100) of a real trader's position, and simulate it against
//! mainnet four ways: unwrapped and Flight-wrapped, signed by the trader's real position
//! authority and by our local delegate (which the trader never delegated to).

use std::path::Path;

use pao::chain;
use pao::executor::{
    Delegation, Executor, ReduceOnlyIoc, metadata_from_json, placeholder_builder, simulate,
    store_from_json, unsigned_transaction,
};
use pao::rpc::SolanaRpc;
use phoenix_rise::ix::types::Side;
use solana_pubkey::Pubkey;

const SLIPPAGE: f64 = 0.01;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(
        args.first().map(String::as_str) == Some("close") && args.len() >= 4,
        "usage: shadow close <trader_account> <SYMBOL> <mark|live> [percent]"
    );
    let trader_account: Pubkey = args[1].parse()?;
    let symbol = args[2].clone();
    let mark: f64 = if args[3] == "live" {
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let (_feed, mut rx) = pao::feed::subscribe(std::slice::from_ref(&symbol), until)?;
        let tick = rx
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("no live mark in 10s"))?;
        println!("live mark {} at slot {}", tick.mark_price, tick.slot);
        tick.mark_price
    } else {
        args[3].parse()?
    };
    let percent: u64 = args.get(4).map(|s| s.parse()).transpose()?.unwrap_or(100);

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = u64::from(
        metadata
            .get_market(&symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
            .asset_id,
    );
    let executor = Executor::new(&metadata, store);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == asset_id)
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let (side, limit_price) = if base > 0 {
        (Side::Ask, mark * (1.0 - SLIPPAGE))
    } else {
        (Side::Bid, mark * (1.0 + SLIPPAGE))
    };
    let order = ReduceOnlyIoc {
        symbol: symbol.clone(),
        side,
        base_lots: (base.unsigned_abs() * percent / 100).max(1),
        limit_price,
        client_order_id: 1,
    };
    println!("trader {trader_account} at slot {}", t.slot);
    println!("  owner {}", t.authority);
    println!("  position authority {}", t.position_authority);
    println!(
        "  subaccount {} {symbol} base lots {base}",
        t.subaccount_index
    );
    println!("order {order:?}");
    println!("builder (placeholder) {}", placeholder_builder());

    let ours = pao::delegate::delegate_pubkey(Path::new("keys"))?;
    let pa_lamports = chain::lamports(&rpc, t.position_authority).await?;
    // Production uses a separate app fee payer. In simulation the payer only has to exist
    // with lamports, so use the position authority if it has any, else the owner wallet.
    let fee_payer = if pa_lamports > 0 {
        t.position_authority
    } else {
        t.authority
    };
    println!("fee payer {fee_payer} (position authority holds {pa_lamports} lamports)");

    let builder_state =
        phoenix_rise::ix::flight::get_flight_builder_state_address(&placeholder_builder())?;
    let exists = rpc
        .call(
            "getAccountInfo",
            serde_json::json!([builder_state.to_string(), {"encoding": "base64"}]),
        )
        .await?["value"]
        .is_object();
    println!("placeholder builder_state {builder_state} exists on chain: {exists}");

    // Owner-signed wrap: no position-authority tail, so a Flight failure here is the builder.
    {
        let who = Delegation {
            trader_account,
            signer: t.authority,
            subaccount_index: t.subaccount_index,
        };
        let ix = executor.reduce_only_ioc(who, &order).await?;
        let wrapped = executor.wrap_owner_signed(ix, who)?;
        let sim = simulate(&rpc, &unsigned_transaction(&[wrapped], t.authority)).await?;
        println!(
            "\n== owner wallet, flight without the position-authority tail: err {}",
            sim.err.as_ref().map_or("none".into(), |e| e.to_string())
        );
    }

    for (label, signer) in [
        ("real position authority", t.position_authority),
        ("our local delegate", ours),
    ] {
        let who = Delegation {
            trader_account,
            signer,
            subaccount_index: t.subaccount_index,
        };
        let ix = executor.reduce_only_ioc(who, &order).await?;
        let wrapped = executor.wrap(ix.clone(), who)?;
        for (kind, ix) in [("unwrapped", ix), ("flight", wrapped)] {
            let tx = unsigned_transaction(&[ix], fee_payer);
            let sim = simulate(&rpc, &tx).await?;
            println!(
                "\n== {label}, {kind}: {} bytes, slot {}, units {:?}, err {}",
                tx.len(),
                sim.slot,
                sim.units_consumed,
                sim.err.as_ref().map_or("none".into(), |e| e.to_string())
            );
            for l in sim
                .logs
                .iter()
                .filter(|l| l.contains("failed") || l.contains("Phoenix"))
            {
                println!("  {l}");
            }
            for e in &sim.events {
                if let phoenix_rise::events::MarketEvent::TradeSummary(t) = e {
                    println!(
                        "  trade: {:?} {} base lots for {} quote lots, fee {} quote lots, position after {}",
                        t.side,
                        t.base_lots_filled.as_inner(),
                        t.quote_lots_filled.as_inner(),
                        t.fee_in_quote_lots.as_inner(),
                        t.base_lot_position.as_inner()
                    );
                }
            }
            println!("  {} Phoenix events", sim.events.len());
        }
    }
    Ok(())
}
