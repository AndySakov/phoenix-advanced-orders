//! The app's JSON contract (docs/progress/app-server.md, and COMMON.md's API section). Request
//! types parse and validate at the boundary; handlers trust them.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Health {
    pub ok: bool,
    pub mode: &'static str,
    pub app_key: String,
    pub builder: String,
    pub builder_onboarded: bool,
    /// Routes that still answer with stub data, so the UI can say so.
    pub stubs: Vec<&'static str>,
    /// "privy": each trader delegates to its own Privy wallet; "local": to `app_key`.
    pub delegate_signer: &'static str,
    /// Trader accounts whose transactions are sent for real; empty in shadow mode.
    pub live_traders: Vec<String>,
    /// `RATCHET_LIVE_ALL=1`: every trader is live.
    pub live_all: bool,
    /// Saved state that didn't load (moved aside) or didn't save since the server started.
    pub persist_problems: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraderView {
    pub trader: String,
    pub owner: String,
    pub pda_index: u8,
    pub subaccount: u8,
    pub position_authority: String,
    pub delegated_to_app: bool,
    pub swap_disabled: bool,
    /// This trader's transactions are sent for real.
    pub live: bool,
    pub collateral_usdc: Option<f64>,
    pub positions: Vec<PositionView>,
    pub stops: Vec<StopView>,
    /// A live trader's trading wallet, which pays for its sends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_wallet: Option<FeeWalletView>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stub: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FeeWalletView {
    pub address: String,
    pub sol: f64,
    /// Under 0.01 SOL: time to top it up.
    pub low: bool,
    /// Holds enough for one more send at the highest priority fee Ratchet pays.
    pub can_send: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Long,
    Short,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PositionView {
    pub symbol: String,
    pub side: Side,
    pub base_lots: u64,
    pub size: f64,
    pub mark: Option<f64>,
    pub entry_price: Option<f64>,
    pub unrealized_pnl_usdc: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StopView {
    pub symbol: String,
    pub conditional_id: u8,
    pub trigger_price: f64,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SampleTrader {
    pub trader: String,
    pub symbol: String,
    pub side: Side,
    pub size: f64,
    pub has_stop: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stub: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct OwnerTrader {
    pub owner: String,
    pub trader: String,
}

// `Review` (delegate, revoke) is `crate::delegation::Review`.

pub use crate::runtime::{
    CrossAction, Direction, Event, Fill, NewOrder, OrderSpec, OrderState, OrderView,
};

/// The trails an order may arm with: from 0.1% (no live stop may sit nearer the mark) to 50%.
const TRAIL_RANGE: &str =
    "trail_bps must be 10..=5000: a live stop must sit at least 0.1% from the mark";

/// Refuses parameters no order of this kind can run with.
pub fn validate(spec: &OrderSpec) -> Result<(), String> {
    let pct = |p: f64| (p > 0.0 && p <= 100.0).then_some(());
    let positive = |x: f64| (x.is_finite() && x > 0.0).then_some(());
    let trail = |b: u32| {
        (u64::from(b) >= crate::live::MIN_TRIGGER_DISTANCE_BPS && b <= 5_000)
            .then_some(())
            .ok_or(TRAIL_RANGE)
    };
    match spec {
        OrderSpec::Trailing { trail_bps, .. } => trail(*trail_bps)?,
        OrderSpec::Cross {
            ref_symbol,
            level,
            action,
            ..
        } => {
            (!ref_symbol.trim().is_empty())
                .then_some(())
                .ok_or("ref_symbol is empty")?;
            positive(*level).ok_or("level must be a positive price")?;
            match action {
                CrossAction::Close { close_pct } => {
                    pct(*close_pct).ok_or("close_pct must be in (0, 100]")?
                }
                CrossAction::Stop { stop_price } => {
                    positive(*stop_price).ok_or("stop_price must be a positive price")?
                }
            }
        }
        OrderSpec::Bracket {
            trail_bps,
            take_profit_price,
        } => {
            trail(*trail_bps)?;
            positive(*take_profit_price).ok_or("take_profit_price must be a positive price")?
        }
        OrderSpec::TimeExit { close_pct, .. } => {
            pct(*close_pct).ok_or("close_pct must be in (0, 100]")?
        }
        OrderSpec::DrawdownGuard { max_loss_usdc } => {
            positive(*max_loss_usdc).ok_or("max_loss_usdc must be positive")?
        }
        OrderSpec::ScaleOut { levels } => scale_out_levels(levels)?,
        OrderSpec::LiquidationBuffer {
            min_margin_ratio,
            trim_pct,
        } => {
            (min_margin_ratio.is_finite() && *min_margin_ratio > 1.0 && *min_margin_ratio <= 100.0)
                .then_some(())
                .ok_or("min_margin_ratio must be over 1.0 (Phoenix liquidates under 1.0) and at most 100")?;
            pct(*trim_pct).ok_or("trim_pct must be in (0, 100]")?
        }
        OrderSpec::FundingGuard {
            max_funding_bps_per_hour,
            sustain_minutes,
            close_pct,
        } => {
            positive(*max_funding_bps_per_hour)
                .ok_or("max_funding_bps_per_hour must be positive")?;
            (sustain_minutes.is_finite()
                && *sustain_minutes >= 0.0
                && *sustain_minutes <= 10_080.0)
                .then_some(())
                .ok_or("sustain_minutes must be 0 to 10080 (a week)")?;
            pct(*close_pct).ok_or("close_pct must be in (0, 100]")?
        }
        OrderSpec::AutoProtect { trail_bps, symbols } => {
            trail(*trail_bps)?;
            if symbols.as_ref().is_some_and(Vec::is_empty) {
                return Err("symbols, if given, must name at least one market".into());
            }
        }
        OrderSpec::Breakeven { trigger_profit_pct } => {
            crate::orders::breakeven::pct_to_bps(*trigger_profit_pct).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// The most levels one ladder takes.
pub const MAX_SCALE_LEVELS: usize = 10;

/// Refuses a ladder the scale-out engine would refuse, by arming it on a stand-in position:
/// the checks don't depend on the position's size or side.
fn scale_out_levels(levels: &[crate::runtime::ScaleLevel]) -> Result<(), String> {
    use crate::orders::scale_out::{ConfigError, Level, ScaleOut, ScaleOutOrder};
    if levels.len() > MAX_SCALE_LEVELS {
        return Err(format!("at most {MAX_SCALE_LEVELS} levels"));
    }
    let armed = ScaleOut::default().arm(ScaleOutOrder {
        id: String::new(),
        asset: 0,
        side: crate::trailing::PositionSide::Long,
        basis_lots: 1,
        levels: levels
            .iter()
            .map(|l| Level {
                price_usd: l.price,
                percent: l.pct,
            })
            .collect(),
    });
    let Err(e) = armed else {
        return Ok(());
    };
    Err(match e {
        ConfigError::NoLevels => "levels must name at least one level",
        ConfigError::PriceNotPositive => "every level's price must be positive",
        ConfigError::PercentOutOfRange => "every level's pct must be 1..=100",
        ConfigError::OverHundred => "the levels' pct add up to more than 100",
        ConfigError::DuplicatePrice => "two levels have the same price",
        ConfigError::FlatBasis | ConfigError::DuplicateId => "the ladder can't be armed",
    }
    .into())
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct DemoRequest {
    pub trader: Option<String>,
    pub speed: Option<f64>,
}
