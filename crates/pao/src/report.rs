//! Reading simulation results: fills, builder fees, and native stops as they sit on chain.

use solana_pubkey::Pubkey;

use crate::executor::Simulation;

/// Active orders on `asset_id` with a stop leg for `side` (less-than for a long, greater-than
/// for a short), as (index, trigger ticks).
pub fn live_stops(
    orders: &phoenix_rise::accounts::conditional_orders::ConditionalOrders<'_>,
    asset_id: u32,
    side: crate::trailing::PositionSide,
) -> Vec<(u8, u64)> {
    orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            let o = o.ok()?;
            if o.asset_id() != asset_id {
                return None;
            }
            let leg = match side {
                crate::trailing::PositionSide::Long => o.less_trigger_order(),
                crate::trailing::PositionSide::Short => o.greater_trigger_order(),
            };
            leg.is_active()
                .then(|| (u8::try_from(i).ok(), leg.trigger_price().as_inner()))
                .and_then(|(i, p)| Some((i?, p)))
        })
        .collect()
}

/// Active take-profit-only orders on `asset_id` for a position on `side`, as (index, trigger
/// ticks, base lots; `None`: sized as a percent of the position).
pub fn live_take_profits(
    orders: &phoenix_rise::accounts::conditional_orders::ConditionalOrders<'_>,
    asset_id: u32,
    side: crate::trailing::PositionSide,
) -> Vec<(u8, u64, Option<u64>)> {
    orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            let o = o.ok()?;
            if o.asset_id() != asset_id || !o.is_active() {
                return None;
            }
            let (take_profit, stop) = match side {
                crate::trailing::PositionSide::Long => {
                    (o.greater_trigger_order(), o.less_trigger_order())
                }
                crate::trailing::PositionSide::Short => {
                    (o.less_trigger_order(), o.greater_trigger_order())
                }
            };
            if !take_profit.is_active() || stop.is_active() {
                return None;
            }
            let lots = (!o.flags().uses_percent()).then(|| o.fillable_size().as_inner());
            Some((
                u8::try_from(i).ok()?,
                take_profit.trigger_price().as_inner(),
                lots,
            ))
        })
        .collect()
}

/// Every active order, as (asset id, index, less-than trigger, greater-than trigger, base
/// lots), each leg `None` when inactive and the lots `None` when sized as a percent.
#[allow(clippy::type_complexity)]
pub fn live_orders(
    orders: &phoenix_rise::accounts::conditional_orders::ConditionalOrders<'_>,
) -> Vec<(u32, u8, Option<u64>, Option<u64>, Option<u64>)> {
    orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            let o = o.ok()?;
            if !o.is_active() {
                return None;
            }
            let leg = |l: phoenix_rise::accounts::conditional_orders::TriggerOrder| {
                l.is_active().then(|| l.trigger_price().as_inner())
            };
            Some((
                o.asset_id(),
                u8::try_from(i).ok()?,
                leg(o.less_trigger_order()),
                leg(o.greater_trigger_order()),
                (!o.flags().uses_percent()).then(|| o.fillable_size().as_inner()),
            ))
        })
        .collect()
}

/// Active orders on `asset_id`, as (index, less-than trigger, greater-than trigger), each leg
/// `None` when inactive.
pub fn live_legs(
    orders: &phoenix_rise::accounts::conditional_orders::ConditionalOrders<'_>,
    asset_id: u32,
) -> Vec<(u8, Option<u64>, Option<u64>)> {
    orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            let o = o.ok()?;
            if o.asset_id() != asset_id || !o.is_active() {
                return None;
            }
            let leg = |l: phoenix_rise::accounts::conditional_orders::TriggerOrder| {
                l.is_active().then(|| l.trigger_price().as_inner())
            };
            Some((
                u8::try_from(i).ok()?,
                leg(o.less_trigger_order()),
                leg(o.greater_trigger_order()),
            ))
        })
        .collect()
}

const PHOENIX: &str = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";

/// Whether `sim` failed on the network's side and may pass when tried again: a blockhash the
/// node doesn't know yet. Every other error comes from a program or the transaction.
pub fn sim_retry(sim: &Simulation) -> bool {
    sim.err.as_ref().and_then(|e| e.as_str()) == Some("BlockhashNotFound")
}

/// Why a failed simulation failed, in words that blame Phoenix only when its program's log
/// shows the failure; a transaction-level error (the fee payer, the blockhash) is Ratchet's
/// side of the transaction.
pub fn sim_error(sim: &Simulation) -> String {
    let Some(err) = &sim.err else {
        return String::new();
    };
    let failed = sim
        .logs
        .iter()
        .rfind(|l| l.starts_with("Program ") && l.contains(" failed"));
    match failed {
        Some(l) if l.contains(PHOENIX) => {
            let name = err["InstructionError"][1]["Custom"]
                .as_u64()
                .and_then(|c| {
                    phoenix_rise::ix::diagnostics::decode_program_error(
                        &PHOENIX.parse().ok()?,
                        u32::try_from(c).ok()?,
                    )
                })
                .map(|i| i.name.to_string());
            let said = l.split(" failed: ").nth(1).unwrap_or("it failed");
            format!("Phoenix rejected it: {}", name.as_deref().unwrap_or(said))
        }
        Some(l) => {
            let program = l.split_whitespace().nth(1).unwrap_or("a program");
            let said = l.split(" failed: ").nth(1).unwrap_or("it failed");
            format!("program {program} failed it, not Phoenix: {said}")
        }
        None => match err.as_str() {
            Some("AccountNotFound") => "Ratchet's fee payer account has no SOL on chain".into(),
            Some("InsufficientFundsForFee") => {
                "Ratchet's fee payer doesn't have enough SOL for the network fee".into()
            }
            Some("InvalidAccountForFee") => "Ratchet's fee payer can't pay network fees".into(),
            Some("BlockhashNotFound") => "the network didn't recognise the recent blockhash".into(),
            _ => format!("the network refused the transaction: {err}"),
        },
    }
}

/// Each of our trader's fills in `sim`, and the position the simulation left.
pub fn fill_report(
    sim: &Simulation,
    trader_account: Pubkey,
    asset_id: u32,
) -> anyhow::Result<String> {
    if let Some(e) = &sim.err {
        let name = e["InstructionError"][1]["Custom"]
            .as_u64()
            .and_then(|c| {
                let phoenix: Pubkey = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih"
                    .parse()
                    .ok()?;
                phoenix_rise::ix::diagnostics::decode_program_error(
                    &phoenix,
                    u32::try_from(c).ok()?,
                )
            })
            .map_or(String::new(), |i| format!(" {}", i.name));
        let detail = sim
            .logs
            .iter()
            .find(|l| l.contains("Reduce-only") || l.contains("reduce only"))
            .map_or(String::new(), |l| format!(" ({l})"));
        return Ok(format!(
            "FAILED at instruction {}{name}{detail}",
            e["InstructionError"][0]
        ));
    }
    let fills: Vec<String> = sim
        .events
        .iter()
        .filter_map(|e| match e {
            phoenix_rise::events::MarketEvent::TradeSummary(t)
                if t.trader == trader_account.to_bytes() =>
            {
                Some(format!(
                    "filled {} lots for {} quote lots",
                    t.base_lots_filled.as_inner(),
                    t.quote_lots_filled.as_inner()
                ))
            }
            _ => None,
        })
        .collect();
    let after = match sim.accounts.first() {
        Some(Some(data)) => crate::chain::base_lots(data, u64::from(asset_id))?.to_string(),
        _ => "unknown".into(),
    };
    let fee = builder_fee(&sim.events).map_or(String::new(), |f| format!(", {f}"));
    Ok(format!(
        "ok, {:?} CU, {} fill(s): [{}], position after {after}{fee}",
        sim.units_consumed,
        fills.len(),
        fills.join("; ")
    ))
}

/// Flight's builder fee: the collateral transfer from the trader to the builder's account.
pub fn builder_fee(events: &[phoenix_rise::events::MarketEvent]) -> Option<String> {
    events.iter().find_map(|e| match e {
        phoenix_rise::events::MarketEvent::TraderCollateralTransferred(t) => Some(format!(
            "builder fee {} quote lots from {} to {}",
            t.amount.as_inner(),
            Pubkey::new_from_array(t.src_trader),
            Pubkey::new_from_array(t.dst_trader),
        )),
        _ => None,
    })
}

#[cfg(test)]
mod sim_error_tests {
    use super::*;
    use serde_json::json;

    fn sim(err: serde_json::Value, logs: &[&str]) -> Simulation {
        Simulation {
            slot: 0,
            accounts: vec![],
            lamports: vec![],
            events: vec![],
            err: Some(err),
            units_consumed: None,
            logs: logs.iter().map(|l| l.to_string()).collect(),
        }
    }

    #[test]
    fn a_fee_payer_problem_is_not_blamed_on_phoenix() {
        let s = sim(json!("AccountNotFound"), &[]);
        assert_eq!(
            sim_error(&s),
            "Ratchet's fee payer account has no SOL on chain"
        );
        let s = sim(json!("InsufficientFundsForFee"), &[]);
        assert_eq!(
            sim_error(&s),
            "Ratchet's fee payer doesn't have enough SOL for the network fee"
        );
    }

    #[test]
    fn phoenix_is_blamed_only_when_its_program_log_failed() {
        let s = sim(
            json!({"InstructionError": [1, {"Custom": 999_999}]}),
            &[
                "Program ComputeBudget111111111111111111111111111111 success",
                &format!("Program {PHOENIX} failed: custom program error: 0xf423f"),
            ],
        );
        assert_eq!(
            sim_error(&s),
            "Phoenix rejected it: custom program error: 0xf423f"
        );
        let s = sim(
            json!({"InstructionError": [0, "InsufficientFunds"]}),
            &["Program 11111111111111111111111111111111 failed: insufficient lamports"],
        );
        assert_eq!(
            sim_error(&s),
            "program 11111111111111111111111111111111 failed it, not Phoenix: insufficient lamports"
        );
    }
}
