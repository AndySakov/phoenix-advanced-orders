//! `GET /api/trader/{trader}/health`: the trader account's margin and each position's funding,
//! as Phoenix computes them, read from Hawkeye by simulation.

use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use serde::Serialize;

use super::{ApiError, pubkey};
use crate::hawkeye::{self, QUOTE_LOTS_PER_USDC};
use crate::rpc::SolanaRpc;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HealthView {
    pub trader: String,
    pub slot: u64,
    pub effective_collateral_usdc: f64,
    pub maintenance_margin_usdc: f64,
    pub initial_margin_usdc: f64,
    /// Effective collateral over maintenance margin; Phoenix can liquidate under 1.0. `None`
    /// with no maintenance margin (no positions).
    pub margin_ratio: Option<f64>,
    pub risk_tier: u8,
    pub is_liquidatable: bool,
    pub positions: Vec<FundingView>,
    pub source: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FundingView {
    pub symbol: String,
    pub base_lots: i64,
    /// Phoenix's projected funding rate for the next hour, in bps; positive: longs pay.
    pub funding_bps_per_hour: f64,
    /// What this position pays per hour, in bps: positive is a cost, negative is earned.
    pub cost_bps_per_hour: f64,
    pub unsettled_funding_usdc: Option<f64>,
}

pub const SOURCE: &str =
    "Phoenix Hawkeye view_margin and view_funding, read by simulateTransaction";

fn upstream(e: anyhow::Error) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}"))
}

pub async fn trader_health(Path(trader): Path<String>) -> Result<Json<HealthView>, ApiError> {
    let trader = pubkey(&trader, "trader")?;
    let metadata = crate::executor::metadata_from_json(
        &std::fs::read("data/exchange/exchange.json").map_err(|e| upstream(e.into()))?,
    )
    .map_err(upstream)?;
    let rpc = SolanaRpc::from_env();
    let margin = hawkeye::margin(&rpc, &metadata, trader)
        .await
        .map_err(upstream)?;
    let account = crate::chain::trader(&rpc, trader).await.map_err(upstream)?;
    let mut positions = Vec::new();
    for &(asset_id, base_lots) in account.positions.iter().filter(|(_, b)| *b != 0) {
        let Ok(id) = u32::try_from(asset_id) else {
            continue;
        };
        let f = hawkeye::funding(&rpc, &metadata, trader, id)
            .await
            .map_err(upstream)?;
        let symbol = metadata
            .symbols()
            .find(|s| metadata.get_market(s).is_some_and(|m| m.asset_id == id))
            .cloned()
            .unwrap_or_else(|| asset_id.to_string());
        let read = crate::orders::funding_guard::Read {
            slot: f.slot,
            unix_ms: 0,
            rate_micro_bps_per_hour: f.projected_1h_rate_micro_bps,
            base_lots,
        };
        positions.push(FundingView {
            symbol,
            base_lots,
            funding_bps_per_hour: f.projected_1h_rate_micro_bps as f64 / 1e6,
            cost_bps_per_hour: read.cost_micro_bps_per_hour() as f64 / 1e6,
            unsettled_funding_usdc: f
                .unsettled_quote_lots
                .map(|q| q as f64 / QUOTE_LOTS_PER_USDC),
        });
    }
    let usdc = |q: f64| q / QUOTE_LOTS_PER_USDC;
    Ok(Json(HealthView {
        trader: trader.to_string(),
        slot: margin.slot,
        effective_collateral_usdc: usdc(margin.effective_collateral as f64),
        maintenance_margin_usdc: usdc(margin.maintenance_margin as f64),
        initial_margin_usdc: usdc(margin.initial_margin as f64),
        margin_ratio: (margin.maintenance_margin > 0)
            .then(|| margin.effective_collateral as f64 / margin.maintenance_margin as f64),
        risk_tier: margin.risk_tier,
        is_liquidatable: margin.is_liquidatable,
        positions,
        source: SOURCE,
    }))
}
