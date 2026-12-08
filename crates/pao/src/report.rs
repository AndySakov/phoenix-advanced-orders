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
