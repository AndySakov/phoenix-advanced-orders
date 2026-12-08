//! `pao health`: a trader account's margin health and funding as Phoenix computes them, read
//! from Hawkeye by simulation. Nothing is signed or sent.
//!
//! ```text
//! pao health <trader_account>
//! ```

use pao::chain;
use pao::executor::metadata_from_json;
use pao::hawkeye::{self, QUOTE_LOTS_PER_USDC};
use pao::rpc::SolanaRpc;
use serde_json::json;
use solana_pubkey::Pubkey;

const USAGE: &str = "usage: pao health <trader_account>";

pub async fn run(args: Vec<String>) -> anyhow::Result<()> {
    let [trader] = &args[..] else {
        anyhow::bail!("{USAGE}");
    };
    let trader: Pubkey = trader.parse()?;
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let rpc = SolanaRpc::from_env();
    let margin = hawkeye::margin(&rpc, &metadata, trader).await?;
    let t = chain::trader(&rpc, trader).await?;
    let mut funding = Vec::new();
    for (asset_id, base_lots) in &t.positions {
        let f = hawkeye::funding(&rpc, &metadata, trader, u32::try_from(*asset_id)?).await?;
        let symbol = metadata
            .symbols()
            .find(|s| {
                metadata
                    .get_market(s)
                    .is_some_and(|m| u64::from(m.asset_id) == *asset_id)
            })
            .map_or_else(|| asset_id.to_string(), Clone::clone);
        funding.push(json!({
            "symbol": symbol,
            "base_lots": base_lots,
            "projected_funding_bps_per_hour": f.projected_1h_rate_micro_bps as f64 / 1e6,
            "funding": f,
        }));
    }
    let usdc = |q: i128| q as f64 / QUOTE_LOTS_PER_USDC;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "trader": trader.to_string(),
            "margin": margin,
            "effective_collateral_usdc": usdc(margin.effective_collateral.into()),
            "maintenance_margin_usdc": usdc(margin.maintenance_margin.into()),
            "margin_ratio": (margin.maintenance_margin > 0)
                .then(|| margin.effective_collateral as f64 / margin.maintenance_margin as f64),
            "positions": funding,
        }))?
    );
    Ok(())
}
