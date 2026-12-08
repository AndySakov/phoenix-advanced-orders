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
    pub collateral_usdc: Option<f64>,
    pub positions: Vec<PositionView>,
    pub stops: Vec<StopView>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stub: bool,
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

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Review {
    pub tx_base64: Option<String>,
    pub instructions: Vec<ReviewInstruction>,
    pub checks: Vec<Check>,
    pub simulation: ReviewSimulation,
    pub lamports_out: Option<u64>,
    pub signable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stub: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReviewInstruction {
    pub program: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReviewSimulation {
    pub ok: bool,
    pub error: Option<String>,
    pub units: Option<u64>,
    pub logs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Below,
    Above,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CrossAction {
    ClosePct { close_pct: f64 },
    StopPrice { stop_price: f64 },
}

/// An order's kind and parameters, as `{ "kind": ..., "params": {...} }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "params", rename_all = "snake_case")]
pub enum OrderSpec {
    Trailing {
        trail_bps: u32,
        #[serde(default = "five")]
        min_step_ticks: u64,
        #[serde(default = "twenty_five")]
        min_interval_slots: u64,
        #[serde(default = "twenty")]
        backstop_slots: u64,
    },
    Cross {
        ref_symbol: String,
        direction: Direction,
        level: f64,
        action: CrossAction,
    },
    Bracket {
        trail_bps: u32,
        take_profit_price: f64,
    },
    TimeExit {
        at_unix_ms: u64,
        #[serde(default = "hundred")]
        close_pct: f64,
    },
    DrawdownGuard {
        max_loss_usdc: f64,
    },
    LiquidationBuffer {
        min_margin_ratio: f64,
        trim_pct: f64,
    },
    FundingGuard {
        max_funding_bps_per_hour: f64,
        sustain_minutes: f64,
        close_pct: f64,
    },
}

fn five() -> u64 {
    5
}
fn twenty_five() -> u64 {
    25
}
fn twenty() -> u64 {
    20
}
fn hundred() -> f64 {
    100.0
}

impl OrderSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Trailing { .. } => "trailing",
            Self::Cross { .. } => "cross",
            Self::Bracket { .. } => "bracket",
            Self::TimeExit { .. } => "time_exit",
            Self::DrawdownGuard { .. } => "drawdown_guard",
            Self::LiquidationBuffer { .. } => "liquidation_buffer",
            Self::FundingGuard { .. } => "funding_guard",
        }
    }

    /// Refuses parameters no order of this kind can run with.
    pub fn validate(&self) -> Result<(), String> {
        let pct = |p: f64| (p > 0.0 && p <= 100.0).then_some(());
        let positive = |x: f64| (x.is_finite() && x > 0.0).then_some(());
        let bps = |b: u32| (1..=5_000).contains(&b).then_some(());
        match self {
            Self::Trailing { trail_bps, .. } => {
                bps(*trail_bps).ok_or("trail_bps must be 1..=5000")?
            }
            Self::Cross {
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
                    CrossAction::ClosePct { close_pct } => {
                        pct(*close_pct).ok_or("close_pct must be in (0, 100]")?
                    }
                    CrossAction::StopPrice { stop_price } => {
                        positive(*stop_price).ok_or("stop_price must be a positive price")?
                    }
                }
            }
            Self::Bracket {
                trail_bps,
                take_profit_price,
            } => {
                bps(*trail_bps).ok_or("trail_bps must be 1..=5000")?;
                positive(*take_profit_price).ok_or("take_profit_price must be a positive price")?
            }
            Self::TimeExit { close_pct, .. } => {
                pct(*close_pct).ok_or("close_pct must be in (0, 100]")?
            }
            Self::DrawdownGuard { max_loss_usdc } => {
                positive(*max_loss_usdc).ok_or("max_loss_usdc must be positive")?
            }
            Self::LiquidationBuffer {
                min_margin_ratio,
                trim_pct,
            } => {
                (min_margin_ratio.is_finite() && *min_margin_ratio > 1.0 && *min_margin_ratio <= 100.0)
                    .then_some(())
                    .ok_or("min_margin_ratio must be over 1.0 (Phoenix liquidates under 1.0) and at most 100")?;
                pct(*trim_pct).ok_or("trim_pct must be in (0, 100]")?
            }
            Self::FundingGuard {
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
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct NewOrder {
    pub trader: String,
    pub symbol: String,
    #[serde(flatten)]
    pub spec: OrderSpec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OrderState {
    Armed,
    Fired,
    Done,
    Cancelled,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrderView {
    pub order_id: String,
    pub trader: String,
    pub symbol: String,
    #[serde(flatten)]
    pub spec: OrderSpec,
    pub state: OrderState,
    pub detail: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fill {
    pub lots: u64,
    pub avg_price: f64,
    pub quote_usdc: f64,
    pub phoenix_fee_usdc: f64,
    pub builder_fee_usdc: f64,
}

/// One server-sent event.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Mark {
        symbol: String,
        price: f64,
        slot: u64,
        ts: u64,
    },
    Step {
        order_id: String,
        kind: String,
        step: String,
        slot: u64,
        detail: String,
    },
    Sim {
        order_id: String,
        ok: bool,
        units: Option<u64>,
        error: Option<String>,
        fill: Option<Fill>,
        stop_after: Option<f64>,
    },
    Order {
        order: OrderView,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fees {
    pub builder: String,
    pub onboarded: bool,
    pub simulated_builder_fees_usdc: f64,
    pub fills: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct DemoRequest {
    pub trader: Option<String>,
    pub speed: Option<f64>,
}
