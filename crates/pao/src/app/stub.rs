//! STUB data for routes whose library module hasn't landed yet. Every value here is marked
//! `stub: true` in the response and listed in `/api/health`'s `stubs`; replace each with the
//! real module as it merges, and delete this file when none are left.

use solana_pubkey::Pubkey;

use super::types::*;

pub const ROUTES: &[&str] = &["wallet_traders", "trader", "sample_traders", "fees"];

pub const OWNER: &str = "11111111111111111111111111111111";
const SAMPLE: &str = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";

pub fn trader(owner: Pubkey) -> TraderView {
    TraderView {
        trader: SAMPLE.into(),
        owner: owner.to_string(),
        pda_index: 0,
        subaccount: 0,
        position_authority: owner.to_string(),
        delegated_to_app: false,
        swap_disabled: false,
        collateral_usdc: Some(1_000.0),
        positions: vec![PositionView {
            symbol: "SOL".into(),
            side: Side::Long,
            base_lots: 1_000,
            size: 10.0,
            mark: Some(61.87),
            entry_price: None,
            unrealized_pnl_usdc: None,
        }],
        stops: vec![StopView {
            symbol: "SOL".into(),
            conditional_id: 0,
            trigger_price: 58.0,
            kind: "stop_loss".into(),
        }],
        stub: true,
    }
}

pub fn samples(symbol: &str) -> Vec<SampleTrader> {
    vec![SampleTrader {
        trader: SAMPLE.into(),
        symbol: symbol.to_ascii_uppercase(),
        side: Side::Long,
        size: 10.0,
        has_stop: true,
        stub: true,
    }]
}
