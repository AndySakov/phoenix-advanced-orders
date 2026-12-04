//! Phoenix event decoding, from `~/Code/rust/phoenix-spike/src/bin/events.rs`: Phoenix logs
//! events as self-CPI inner instructions, which `phoenix_rise_events::parse` decodes.

use phoenix_rise::events::{MarketEvent, PhoenixLogInstruction, parse};
use serde_json::Value;

pub const PHOENIX: &str = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";

/// The Phoenix events in `inner` (a transaction's or simulation's `innerInstructions`, JSON
/// encoding), given the transaction's account keys in message order (loaded addresses last).
pub fn phoenix_events(account_keys: &[String], inner: &Value) -> Vec<MarketEvent> {
    let mut datas: Vec<Vec<u8>> = Vec::new();
    for group in inner.as_array().into_iter().flatten() {
        for ix in group["instructions"].as_array().into_iter().flatten() {
            // `getTransaction` gives an index into the keys; `simulateTransaction` the id.
            let Some(pid) = ix["programId"].as_str().or_else(|| {
                ix["programIdIndex"]
                    .as_u64()
                    .and_then(|i| account_keys.get(i as usize))
                    .map(String::as_str)
            }) else {
                continue;
            };
            if pid == PHOENIX
                && let Some(d) = ix["data"]
                    .as_str()
                    .and_then(|d| bs58::decode(d).into_vec().ok())
            {
                datas.push(d);
            }
        }
    }
    parse(
        datas
            .iter()
            .filter_map(|d| PhoenixLogInstruction::from_instruction_data(d)),
    )
}

/// A fetched transaction's (`getTransaction`, JSON encoding) Phoenix events.
pub fn transaction_events(tx: &Value) -> Vec<MarketEvent> {
    let mut keys: Vec<String> = tx["transaction"]["message"]["accountKeys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    for part in ["writable", "readonly"] {
        keys.extend(
            tx["meta"]["loadedAddresses"][part]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|k| k.as_str().map(str::to_string)),
        );
    }
    phoenix_events(&keys, &tx["meta"]["innerInstructions"])
}
