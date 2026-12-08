//! Reads Phoenix's own margin and funding figures for a trader account from Hawkeye,
//! Phoenix's read-only view program. Each read is one `simulateTransaction` of a Hawkeye view
//! instruction; the figures come back as the simulation's return data. Nothing is signed or
//! sent.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use phoenix_rise::api::PhoenixMetadata;
use phoenix_rise::core::PhoenixTxBuilder;
use phoenix_rise::ix::HAWKEYE_PROGRAM_ID;
use phoenix_rise::ix::hawkeye::{
    HawkeyeReturnData, ViewFundingReturn, ViewMarginReturn, decode_hawkeye_return_data,
};
use serde::Serialize;
use serde_json::json;
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_instruction::Instruction;
use solana_message::Message;
use solana_pubkey::Pubkey;

use crate::rpc::SolanaRpc;

/// The fee payer Phoenix's own Hawkeye client simulates with. Signatures are not checked.
const FEE_PAYER: Pubkey = solana_pubkey::pubkey!("9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM");
const COMPUTE_UNIT_LIMIT: u32 = 1_400_000;

/// Phoenix quote lots are 10^-6 USDC.
pub const QUOTE_LOTS_PER_USDC: f64 = 1_000_000.0;

/// A trader account's margin as Phoenix computes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Margin {
    pub slot: u64,
    /// Collateral plus discounted unrealized PnL and unsettled funding, in quote lots.
    pub effective_collateral: i64,
    /// Phoenix liquidates the account when effective collateral falls below this.
    pub maintenance_margin: u64,
    pub initial_margin: u64,
    pub unrealized_pnl: i64,
    pub position_count: u16,
    /// Phoenix's `RiskTier`, 0 (safe) to 5 (high risk); 3 and above can be liquidated.
    pub risk_tier: u8,
    pub is_liquidatable: bool,
}

impl Margin {
    pub fn from_view(slot: u64, v: &ViewMarginReturn) -> Self {
        Self {
            slot,
            effective_collateral: v.effective_collateral_quote_lots,
            maintenance_margin: v.maintenance_margin_quote_lots,
            initial_margin: v.initial_margin_quote_lots,
            unrealized_pnl: v.unrealized_pnl_quote_lots,
            position_count: v.position_count,
            risk_tier: v.risk_tier,
            is_liquidatable: v.is_liquidatable != 0,
        }
    }
}

/// Funding on one market for a trader account, as Phoenix reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Funding {
    pub slot: u64,
    pub asset_id: u32,
    /// The market's current funding rate, in millionths of a basis point.
    pub current_rate_micro_bps: i64,
    /// Phoenix's projection of the rate over the next hour, in millionths of a basis point.
    pub projected_1h_rate_micro_bps: i64,
    /// Funding accrued on the position and not yet settled, in quote lots (`None`: no position).
    pub unsettled_quote_lots: Option<i64>,
}

impl Funding {
    pub fn from_view(slot: u64, v: &ViewFundingReturn) -> Self {
        Self {
            slot,
            asset_id: v.asset_id,
            current_rate_micro_bps: v.current_funding_rate_micro_bps,
            projected_1h_rate_micro_bps: v.projected_1h_funding_rate_micro_bps,
            unsettled_quote_lots: v.total_unsettled_funding_quote_lots(),
        }
    }
}

pub async fn margin(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    trader: Pubkey,
) -> anyhow::Result<Margin> {
    let mut ixs = PhoenixTxBuilder::new(metadata).build_hawkeye_view_margin_for_trader(trader)?;
    match view(rpc, ixs.remove(0)).await? {
        (slot, HawkeyeReturnData::Margin(v)) => Ok(Margin::from_view(slot, &v)),
        (_, other) => anyhow::bail!("expected a margin view, got {other:?}"),
    }
}

pub async fn funding(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    trader: Pubkey,
    asset_id: u32,
) -> anyhow::Result<Funding> {
    let mut ixs =
        PhoenixTxBuilder::new(metadata).build_hawkeye_view_funding_for_trader(trader, asset_id)?;
    match view(rpc, ixs.remove(0)).await? {
        (slot, HawkeyeReturnData::Funding(v)) => Ok(Funding::from_view(slot, &v)),
        (_, other) => anyhow::bail!("expected a funding view, got {other:?}"),
    }
}

/// The market's mark price in ticks, as Hawkeye reports it for the trader's position.
pub async fn mark_ticks(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    trader: Pubkey,
    asset_id: u32,
) -> anyhow::Result<(u64, u64)> {
    let mut ixs = PhoenixTxBuilder::new(metadata)
        .build_hawkeye_view_margin_for_asset_for_trader(trader, asset_id)?;
    match view(rpc, ixs.remove(0)).await? {
        (slot, HawkeyeReturnData::Asset(v)) => Ok((slot, v.mark_price_ticks)),
        (_, other) => anyhow::bail!("expected an asset view, got {other:?}"),
    }
}

/// A simulation of some instructions followed by a Hawkeye `view_margin` of `trader`: the
/// margin is Phoenix's own, as the instructions left the account.
pub struct AfterSim {
    pub slot: u64,
    pub err: Option<serde_json::Value>,
    pub units_consumed: Option<u64>,
    pub logs: Vec<String>,
    pub events: Vec<phoenix_rise::events::MarketEvent>,
    /// `None` if the simulation failed before the view ran.
    pub margin: Option<Margin>,
}

pub async fn simulate_then_margin(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    ixs: &[Instruction],
    fee_payer: Pubkey,
    trader: Pubkey,
) -> anyhow::Result<AfterSim> {
    let mut all = vec![ComputeBudgetInstruction::set_compute_unit_limit(
        COMPUTE_UNIT_LIMIT,
    )];
    all.extend_from_slice(ixs);
    all.extend(PhoenixTxBuilder::new(metadata).build_hawkeye_view_margin_for_trader(trader)?);
    let message = Message::new(&all, Some(&fee_payer));
    let keys: Vec<String> = message.account_keys.iter().map(Pubkey::to_string).collect();
    let r = simulate_message(rpc, &message, true).await?;
    let v = &r["value"];
    let slot = r["context"]["slot"].as_u64().unwrap_or(0);
    let err = (!v["err"].is_null()).then(|| v["err"].clone());
    let margin = match (&err, decode_return(v)) {
        (None, Ok(HawkeyeReturnData::Margin(m))) => Some(Margin::from_view(slot, &m)),
        _ => None,
    };
    Ok(AfterSim {
        slot,
        err,
        units_consumed: v["unitsConsumed"].as_u64(),
        logs: v["logs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_string))
            .collect(),
        events: crate::events::phoenix_events(&keys, &v["innerInstructions"]),
        margin,
    })
}

async fn simulate_message(
    rpc: &SolanaRpc,
    message: &Message,
    inner: bool,
) -> anyhow::Result<serde_json::Value> {
    let signers = message.header.num_required_signatures;
    anyhow::ensure!(signers < 0x80, "one-byte shortvec");
    let mut tx = vec![signers];
    tx.extend(std::iter::repeat_n(0u8, 64 * usize::from(signers)));
    tx.extend(message.serialize());
    rpc.call(
        "simulateTransaction",
        json!([B64.encode(&tx), {
            "encoding": "base64",
            "sigVerify": false,
            "replaceRecentBlockhash": true,
            "commitment": "confirmed",
            "innerInstructions": inner,
        }]),
    )
    .await
}

fn decode_return(v: &serde_json::Value) -> anyhow::Result<HawkeyeReturnData> {
    let ret = &v["returnData"];
    anyhow::ensure!(
        ret["programId"].as_str() == Some(&HAWKEYE_PROGRAM_ID.to_string()),
        "Hawkeye view returned no data"
    );
    let bytes = B64.decode(
        ret["data"][0]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("return data is not base64"))?,
    )?;
    Ok(decode_hawkeye_return_data(&bytes)?)
}

async fn view(rpc: &SolanaRpc, ix: Instruction) -> anyhow::Result<(u64, HawkeyeReturnData)> {
    let message = Message::new(
        &[
            ComputeBudgetInstruction::set_compute_unit_limit(COMPUTE_UNIT_LIMIT),
            ix,
        ],
        Some(&FEE_PAYER),
    );
    let r = simulate_message(rpc, &message, false).await?;
    let v = &r["value"];
    anyhow::ensure!(v["err"].is_null(), "Hawkeye view failed: {}", v["err"]);
    Ok((
        r["context"]["slot"].as_u64().unwrap_or(0),
        decode_return(v)?,
    ))
}
