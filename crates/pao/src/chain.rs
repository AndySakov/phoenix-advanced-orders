//! Read-only chain lookups for shadow runs.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use phoenix_rise::accounts::trader::{Trader, TraderCapabilityKind};
use serde_json::json;
use solana_pubkey::Pubkey;

use crate::rpc::SolanaRpc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraderView {
    pub trader_account: Pubkey,
    pub authority: Pubkey,
    pub position_authority: Pubkey,
    pub pda_index: u8,
    pub subaccount_index: u8,
    /// Signed base lots by asset id.
    pub positions: Vec<(u64, i64)>,
    pub slot: u64,
}

pub async fn trader(rpc: &SolanaRpc, trader_account: Pubkey) -> anyhow::Result<TraderView> {
    let r = rpc
        .call(
            "getAccountInfo",
            json!([trader_account.to_string(), {"encoding": "base64", "commitment": "confirmed"}]),
        )
        .await?;
    let data = B64.decode(
        r["value"]["data"][0]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("no account {trader_account}"))?,
    )?;
    trader_view(
        trader_account,
        &data,
        r["context"]["slot"].as_u64().unwrap_or(0),
    )
}

/// [`trader`] from the account's bytes, read at `slot`.
pub fn trader_view(trader_account: Pubkey, data: &[u8], slot: u64) -> anyhow::Result<TraderView> {
    let t = Trader::try_from_account_bytes(data)?;
    let h = t.header();
    Ok(TraderView {
        trader_account,
        authority: Pubkey::new_from_array(*h.authority()),
        position_authority: Pubkey::new_from_array(*h.position_authority()),
        pda_index: h.trader_pda_index,
        subaccount_index: h.trader_subaccount_index,
        positions: positions(&t),
        slot,
    })
}

pub async fn lamports(rpc: &SolanaRpc, key: Pubkey) -> anyhow::Result<u64> {
    let r = rpc.call("getBalance", json!([key.to_string()])).await?;
    Ok(r["value"].as_u64().unwrap_or(0))
}

/// An account's data, or `None` if it doesn't exist.
pub async fn account_data(rpc: &SolanaRpc, key: Pubkey) -> anyhow::Result<Option<Vec<u8>>> {
    let r = rpc
        .call(
            "getAccountInfo",
            json!([key.to_string(), {"encoding": "base64", "commitment": "confirmed"}]),
        )
        .await?;
    r["value"]["data"][0]
        .as_str()
        .map(|d| B64.decode(d).map_err(Into::into))
        .transpose()
}

/// A trader account's signed base-lot position in `asset_id` (0 if none).
pub fn base_lots(trader_account_data: &[u8], asset_id: u64) -> anyhow::Result<i64> {
    let t = Trader::try_from_account_bytes(trader_account_data)?;
    Ok(positions(&t)
        .into_iter()
        .find(|(id, _)| *id == asset_id)
        .map_or(0, |(_, b)| b))
}

fn positions(t: &Trader<'_>) -> Vec<(u64, i64)> {
    t.positions()
        .map(|(id, p)| (id, p.to_position().base_lot_position.as_inner()))
        .collect()
}

/// Whether a trader account can take a deposit: Flight pays a market order's builder fee
/// into the builder's trader account, and Phoenix refuses it (`Trader(CapabilityDenied)`)
/// without `CAN_DEPOSIT`. `register_trader` leaves it off; Phoenix's onboarding sets it.
pub fn can_receive_fees(trader_account_data: &[u8]) -> anyhow::Result<bool> {
    Ok(Trader::try_from_account_bytes(trader_account_data)?
        .header
        .capability_flags()
        .allows(TraderCapabilityKind::DepositCollateral))
}

/// [`can_receive_fees`] for `builder`'s trader account at pda 0, sub 0 (`None`: no account).
pub async fn builder_can_receive_fees(
    rpc: &SolanaRpc,
    builder: Pubkey,
) -> anyhow::Result<Option<bool>> {
    let account = phoenix_rise::ix::prelude::get_trader_address(&builder, 0, 0);
    account_data(rpc, account)
        .await?
        .map(|d| can_receive_fees(&d))
        .transpose()
}
