//! Read-only scouting of public Phoenix state.
//!
//! `scout exchange <dir>`: save `/v1/exchange` and the exchange snapshot as JSON fixtures.
//! `scout traders <SYMBOL> [max]`: find trader accounts whose position authority is a
//! delegate (not the owner wallet) and that hold a position in SYMBOL.
//! `scout stops <SYMBOL> [max]`: those traders' active native conditional orders.
//! `scout builders`: registered Flight builders, with the authority each `builder_state`
//! PDA is derived from.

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
            for t in traders(symbol, max).await? {
                println!("{t}");
            }
        }
        Some("stops") => {
            let symbol = args.get(1).map(String::as_str).unwrap_or("SOL");
            let max: usize = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(10);
            stops(symbol, max).await?;
        }
        Some("builders") => builders().await?,
        _ => anyhow::bail!(
            "usage: scout exchange [dir] | scout traders <SYMBOL> [max] | \
             scout stops <SYMBOL> [max] | scout builders"
        ),
    }
    Ok(())
}

/// Delegated traders with a position in `symbol`, as printable lines starting with the
/// trader account.
async fn traders(symbol: &str, max: usize) -> anyhow::Result<Vec<String>> {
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
    let mut found = Vec::new();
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
            found.push(format!(
                "{pubkey} authority {} position_authority {} pda {} sub {} {symbol} base_lots {base_lots}",
                bs58::encode(h.authority()).into_string(),
                bs58::encode(h.position_authority()).into_string(),
                h.trader_pda_index,
                h.trader_subaccount_index,
            ));
            if found.len() >= max {
                return Ok(found);
            }
        }
    }
    Ok(found)
}

/// Delegated traders with a `symbol` position and an active native conditional order on it.
async fn stops(symbol: &str, max: usize) -> anyhow::Result<()> {
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    let http = PhoenixHttpClient::new_public("https://perp-api.phoenix.trade")?;
    let asset_id = http.get_market(symbol).await?.asset_id;
    let rpc = SolanaRpc::from_env();
    let candidates = traders(symbol, 5_000).await?;
    eprintln!(
        "{} delegated traders with a {symbol} position",
        candidates.len()
    );
    let mut found = 0;
    for chunk in candidates.chunks(100) {
        let addrs: Vec<String> = chunk
            .iter()
            .map(|line| {
                let trader: solana_pubkey::Pubkey =
                    line.split(' ').next().unwrap().parse().unwrap();
                get_conditional_orders_address(&trader).unwrap().to_string()
            })
            .collect();
        let accounts = rpc
            .call(
                "getMultipleAccounts",
                json!([addrs, {"encoding": "base64"}]),
            )
            .await?;
        for (line, a) in chunk
            .iter()
            .zip(accounts["value"].as_array().into_iter().flatten())
        {
            let Some(data) = a["data"][0].as_str() else {
                continue;
            };
            let data = B64.decode(data)?;
            let Ok(orders) = ConditionalOrders::try_from_account_bytes(&data) else {
                continue;
            };
            let mut active = Vec::new();
            for (i, o) in orders.iter().enumerate() {
                let Ok(o) = o else { continue };
                if o.is_active() && o.asset_id() == asset_id {
                    active.push(format!(
                        "#{i} less {} greater {} pct {} max {}",
                        o.less_trigger_order().trigger_price().as_inner(),
                        o.greater_trigger_order().trigger_price().as_inner(),
                        o.percent(),
                        o.max_size().as_inner()
                    ));
                }
            }
            if !active.is_empty() {
                println!(
                    "{line} capacity {} {}",
                    orders.order_capacity(),
                    active.join("; ")
                );
                found += 1;
                if found >= max {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// Every `builder_state` account on Flight. The account doesn't name its authority at a
/// documented offset, so each 32-byte window is tried as the PDA seed.
async fn builders() -> anyhow::Result<()> {
    use phoenix_rise::ix::flight::{
        FLIGHT_PROGRAM_ID, flight_builder_state_account_discriminant,
        get_flight_builder_state_address,
    };
    use solana_pubkey::Pubkey;
    let rpc = SolanaRpc::from_env();
    let accounts = rpc
        .call(
            "getProgramAccounts",
            json!([FLIGHT_PROGRAM_ID.to_string(), {
                "encoding": "base64",
                "filters": [{"memcmp": {
                    "offset": 0,
                    "bytes": bs58::encode(flight_builder_state_account_discriminant()).into_string(),
                }}],
            }]),
        )
        .await?;
    let accounts = accounts.as_array().cloned().unwrap_or_default();
    println!("{} builder_state accounts", accounts.len());
    for a in &accounts {
        let address: Pubkey = a["pubkey"].as_str().unwrap_or_default().parse()?;
        let data = B64.decode(a["account"]["data"][0].as_str().unwrap_or_default())?;
        let key = |at: usize| Pubkey::new_from_array(data[at..at + 32].try_into().unwrap());
        let word = |at: usize| u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
        if data.len() != 216 {
            println!("{address} skipped: {} bytes", data.len());
            continue;
        }
        let (authority, trader) = (key(8), key(40));
        if get_flight_builder_state_address(&authority)? != address {
            println!("{address} skipped: not derived from the key at offset 8");
            continue;
        }
        let pda = (0..=255u8).find_map(|pda| {
            (0..=100u8).find_map(|sub| {
                (phoenix_rise::ix::prelude::get_trader_address(&authority, pda, sub) == trader)
                    .then_some((pda, sub))
            })
        });
        println!(
            "{address} authority {authority} trader {trader} {} word72 {} fee_bps {}",
            pda.map_or(
                "not a trader PDA of the authority".into(),
                |(p, s)| format!("pda {p} sub {s}")
            ),
            word(72),
            word(80),
        );
    }
    Ok(())
}
