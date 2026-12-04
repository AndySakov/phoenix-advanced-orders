//! Read-only scouting of public Phoenix state.
//!
//! `scout exchange <dir>`: save `/v1/exchange` and the exchange snapshot as JSON fixtures.
//! `scout traders <SYMBOL> [max]`: find trader accounts whose position authority is a
//! delegate (not the owner wallet) and that hold a position in SYMBOL.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use pao::rpc::SolanaRpc;
use phoenix_rise::accounts::trader::{Trader, TraderHeader};
use phoenix_rise::api::PhoenixHttpClient;
use serde_json::json;

const PHOENIX: &str = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";
const TRADER_DISCRIMINANT: [u8; 8] = [0x29, 0x61, 0x49, 0x69, 0x6e, 0xd6, 0x70, 0x09];

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("exchange") => {
            let dir = args.get(1).map(String::as_str).unwrap_or("data/exchange");
            std::fs::create_dir_all(dir)?;
            let http = PhoenixHttpClient::new_public("https://perp-api.phoenix.trade")?;
            let exchange = http.get_exchange().await?;
            std::fs::write(
                format!("{dir}/exchange.json"),
                serde_json::to_vec_pretty(&exchange)?,
            )?;
            let snapshot = http.get_exchange_snapshot().await?;
            std::fs::write(
                format!("{dir}/snapshot.json"),
                serde_json::to_vec_pretty(&snapshot)?,
            )?;
            eprintln!("saved {} markets to {dir}", exchange.markets.len());
        }
        Some("traders") => {
            let symbol = args.get(1).map(String::as_str).unwrap_or("SOL");
            let max: usize = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(20);
            traders(symbol, max).await?;
        }
        _ => anyhow::bail!("usage: scout exchange [dir] | scout traders <SYMBOL> [max]"),
    }
    Ok(())
}

async fn traders(symbol: &str, max: usize) -> anyhow::Result<()> {
    let http = PhoenixHttpClient::new_public("https://perp-api.phoenix.trade")?;
    let market = http.get_market(symbol).await?;
    let asset_id = u64::from(market.asset_id);
    let rpc = SolanaRpc::from_env();
    let header_len = std::mem::size_of::<TraderHeader>();
    let headers = rpc
        .call(
            "getProgramAccounts",
            json!([PHOENIX, {
                "encoding": "base64",
                "dataSlice": {"offset": 0, "length": header_len},
                "filters": [{"memcmp": {"offset": 0, "bytes": bs58::encode(TRADER_DISCRIMINANT).into_string()}}],
            }]),
        )
        .await?;
    let headers = headers.as_array().cloned().unwrap_or_default();
    let mut delegated = Vec::new();
    for a in &headers {
        let data = B64.decode(a["account"]["data"][0].as_str().unwrap_or(""))?;
        let Ok(h) = TraderHeader::try_read_from_account_bytes(&data) else {
            continue;
        };
        let pa = *h.position_authority();
        if pa != [0; 32] && pa != *h.authority() {
            delegated.push(a["pubkey"].as_str().unwrap_or("").to_string());
        }
    }
    eprintln!(
        "{} trader accounts, {} with a delegated position authority",
        headers.len(),
        delegated.len()
    );
    let mut found = 0;
    for chunk in delegated.chunks(100) {
        let accounts = rpc
            .call(
                "getMultipleAccounts",
                json!([chunk, {"encoding": "base64"}]),
            )
            .await?;
        for (pubkey, a) in chunk
            .iter()
            .zip(accounts["value"].as_array().into_iter().flatten())
        {
            let data = B64.decode(a["data"][0].as_str().unwrap_or(""))?;
            let Ok(trader) = Trader::try_from_account_bytes(&data) else {
                continue;
            };
            let positions: BTreeMap<u64, i64> = trader
                .positions()
                .map(|(id, p)| (id, p.to_position().base_lot_position.as_inner()))
                .collect();
            let Some(base_lots) = positions.get(&asset_id).copied().filter(|b| *b != 0) else {
                continue;
            };
            let h = trader.header();
            println!(
                "{pubkey} authority {} position_authority {} pda {} sub {} {symbol} base_lots {base_lots}",
                bs58::encode(h.authority()).into_string(),
                bs58::encode(h.position_authority()).into_string(),
                h.trader_pda_index,
                h.trader_subaccount_index,
            );
            found += 1;
            if found >= max {
                return Ok(());
            }
        }
    }
    Ok(())
}
