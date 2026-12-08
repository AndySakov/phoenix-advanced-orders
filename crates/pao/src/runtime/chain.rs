//! The runtime against mainnet: trader reads over RPC, transactions built by the executor and
//! simulated with signature checks off, and Phoenix's live mark feed. Nothing is sent.

use std::collections::BTreeMap;

use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
use phoenix_rise::api::{PhoenixMetadata, SharedExchangeCacheStore};
use phoenix_rise::events::MarketEvent;
use phoenix_rise::ix::prelude::get_conditional_orders_address;
use phoenix_rise::ix::types::Side;
use phoenix_rise::math::quantities::Ticks;
use solana_pubkey::Pubkey;
use tokio::sync::mpsc;

use super::{FillLots, HealthRead, MarkSource, Shadow, SimResult, TraderInfo, Tx};
use crate::executor::{
    Delegation, Executor, NativeStop, ReduceOnlyIoc, simulate_reading, unsigned_transaction,
};
use crate::mark::MarkTick;
use crate::rpc::SolanaRpc;
use crate::trailing::PositionSide;

/// A close is limited this far past the mark.
const CLOSE_SLIPPAGE: f64 = 0.01;
/// A native stop's IOC executes up to this far past its trigger.
const STOP_SLIPPAGE_BPS: u32 = 200;

pub struct ChainShadow {
    rpc: SolanaRpc,
    metadata: &'static PhoenixMetadata,
    executor: Executor<'static>,
    /// The builder's trader account (pda 0, sub 0): the only place a builder fee goes.
    builder_account: Pubkey,
}

impl ChainShadow {
    pub fn new(
        metadata: &'static PhoenixMetadata,
        store: SharedExchangeCacheStore,
        builder: Pubkey,
    ) -> Self {
        Self {
            rpc: SolanaRpc::from_env(),
            metadata,
            executor: Executor::new(metadata, store, builder),
            builder_account: phoenix_rise::ix::prelude::get_trader_address(&builder, 0, 0),
        }
    }

    fn symbol_of(&self, asset_id: u64) -> Option<String> {
        self.metadata
            .symbols()
            .find(|s| {
                self.metadata
                    .get_market(s)
                    .is_some_and(|m| u64::from(m.asset_id) == asset_id)
            })
            .cloned()
    }

    async fn place(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let Tx::PlaceStop {
            symbol,
            side,
            trigger,
            replace,
        } = tx
        else {
            unreachable!("place takes a PlaceStop");
        };
        let d = delegation(who);
        let stop = NativeStop::with_slippage(*side, *trigger, STOP_SLIPPAGE_BPS);
        let ixs = match replace {
            Some(index) => self
                .executor
                .ratchet(d, self.metadata, symbol, *index, stop)?,
            None => vec![
                self.executor
                    .wrap(self.executor.place_stop(d, self.metadata, symbol, stop)?, d)?,
            ],
        };
        let co = get_conditional_orders_address(&who.trader)?;
        let sim =
            simulate_reading(&self.rpc, &unsigned_transaction(&ixs, who.fee_payer), &[co]).await?;
        let asset_id = self
            .metadata
            .get_market(symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
            .asset_id;
        let stop_after = match (&sim.err, sim.accounts.first()) {
            (None, Some(Some(after))) => crate::report::live_stops(
                &ConditionalOrders::try_from_account_bytes(after)?,
                asset_id,
                *side,
            )
            .into_iter()
            .find(|(_, t)| t == trigger)
            .map(|(_, t)| t),
            _ => None,
        };
        Ok(SimResult {
            ok: sim.err.is_none(),
            units: sim.units_consumed,
            error: sim.err.as_ref().map(|e| e.to_string()),
            fill: None,
            stop_after,
        })
    }

    async fn place_bracket(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let Tx::PlaceBracket {
            symbol,
            side,
            stop,
            take_profit,
            replace,
        } = tx
        else {
            unreachable!("place_bracket takes a PlaceBracket");
        };
        let d = delegation(who);
        let stop_leg = NativeStop::with_slippage(*side, *stop, STOP_SLIPPAGE_BPS);
        let tp_leg = NativeStop::with_slippage(*side, *take_profit, STOP_SLIPPAGE_BPS);
        let ixs = match replace {
            Some(index) => {
                self.executor
                    .ratchet_bracket(d, self.metadata, symbol, *index, stop_leg, tp_leg)?
            }
            None => vec![
                self.executor.wrap(
                    self.executor
                        .place_bracket(d, self.metadata, symbol, stop_leg, tp_leg)?,
                    d,
                )?,
            ],
        };
        let co = get_conditional_orders_address(&who.trader)?;
        let sim =
            simulate_reading(&self.rpc, &unsigned_transaction(&ixs, who.fee_payer), &[co]).await?;
        let asset_id = self
            .metadata
            .get_market(symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
            .asset_id;
        // The stop leg, if the simulation left an order holding both legs at our prices.
        let stop_after = match (&sim.err, sim.accounts.first()) {
            (None, Some(Some(after))) => crate::report::live_legs(
                &ConditionalOrders::try_from_account_bytes(after)?,
                asset_id,
            )
            .into_iter()
            .find(|(_, less, greater)| match side {
                PositionSide::Long => (*less, *greater) == (Some(*stop), Some(*take_profit)),
                PositionSide::Short => (*less, *greater) == (Some(*take_profit), Some(*stop)),
            })
            .map(|_| *stop),
            _ => None,
        };
        Ok(SimResult {
            ok: sim.err.is_none(),
            units: sim.units_consumed,
            error: sim.err.as_ref().map(|e| e.to_string()),
            fill: None,
            stop_after,
        })
    }

    async fn place_take_profits(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let Tx::PlaceTakeProfits { symbol, side, legs } = tx else {
            unreachable!("place_take_profits takes a PlaceTakeProfits");
        };
        let d = delegation(who);
        let ixs = legs
            .iter()
            .map(|&(trigger, base_lots)| {
                let execution =
                    NativeStop::with_slippage(*side, trigger, STOP_SLIPPAGE_BPS).execution_ticks;
                self.executor.wrap(
                    self.executor.place_take_profit(
                        d,
                        self.metadata,
                        symbol,
                        *side,
                        trigger,
                        execution,
                        base_lots,
                    )?,
                    d,
                )
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let co = get_conditional_orders_address(&who.trader)?;
        let sim =
            simulate_reading(&self.rpc, &unsigned_transaction(&ixs, who.fee_payer), &[co]).await?;
        Ok(SimResult {
            ok: sim.err.is_none(),
            units: sim.units_consumed,
            error: sim.err.as_ref().map(|e| e.to_string()),
            fill: None,
            stop_after: None,
        })
    }

    /// The Flight-wrapped reduce-only IOC for `tx` and its limit price.
    async fn close_ix(
        &self,
        who: &TraderInfo,
        tx: &Tx,
    ) -> anyhow::Result<(solana_instruction::Instruction, f64)> {
        let Tx::Close {
            symbol,
            side,
            base_lots,
            mark,
            client_order_id,
        } = tx
        else {
            unreachable!("close takes a Close");
        };
        let calc = self
            .metadata
            .get_market_calculator(symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
        let mark_price = calc.ticks_to_price(Ticks::new(*mark));
        let (order_side, limit_price) = match side {
            PositionSide::Long => (Side::Ask, mark_price * (1.0 - CLOSE_SLIPPAGE)),
            PositionSide::Short => (Side::Bid, mark_price * (1.0 + CLOSE_SLIPPAGE)),
        };
        let d = delegation(who);
        let order = ReduceOnlyIoc {
            symbol: symbol.clone(),
            side: order_side,
            base_lots: *base_lots,
            limit_price,
            client_order_id: *client_order_id,
        };
        let ix = self
            .executor
            .wrap(self.executor.reduce_only_ioc(d, &order).await?, d)?;
        Ok((ix, limit_price))
    }

    async fn close(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let Tx::Close { symbol, .. } = tx else {
            unreachable!("close takes a Close");
        };
        let (ix, limit_price) = self.close_ix(who, tx).await?;
        let sim = simulate_reading(
            &self.rpc,
            &unsigned_transaction(&[ix], who.fee_payer),
            &[who.trader],
        )
        .await?;
        if sim.err.is_some() {
            let asset_id = self.metadata.get_market(symbol).map_or(0, |m| m.asset_id);
            return Ok(SimResult {
                ok: false,
                units: sim.units_consumed,
                error: Some(explain(crate::report::fill_report(
                    &sim, who.trader, asset_id,
                )?)),
                fill: None,
                stop_after: None,
            });
        }
        let fill = fill_from_events(&sim.events, who.trader, self.builder_account);
        Ok(SimResult {
            ok: true,
            units: sim.units_consumed,
            error: (fill.base_lots == 0).then(|| {
                format!("no fill: reduce-only IOC limited at {limit_price:.4} found no liquidity")
            }),
            fill: Some(fill),
            stop_after: None,
        })
    }
}

/// What `trader` filled in a simulation's events. Only a collateral transfer from the
/// trader into the builder's trader account counts as the builder fee.
fn fill_from_events(events: &[MarketEvent], trader: Pubkey, builder_account: Pubkey) -> FillLots {
    let mut fill = FillLots::default();
    for e in events {
        match e {
            MarketEvent::TradeSummary(t) if t.trader == trader.to_bytes() => {
                fill.base_lots += t.base_lots_filled.as_inner();
                fill.quote_lots += t.quote_lots_filled.as_inner();
                fill.phoenix_fee += t.fee_in_quote_lots.as_inner();
            }
            MarketEvent::TraderCollateralTransferred(t)
                if t.src_trader == trader.to_bytes()
                    && t.dst_trader == builder_account.to_bytes() =>
            {
                fill.builder_fee += t.amount.as_inner();
            }
            _ => {}
        }
    }
    fill
}

/// Adds what a known failure means.
fn explain(error: String) -> String {
    if error.contains("CapabilityDenied") {
        format!(
            "{error}: Phoenix hasn't onboarded our Flight builder's trader account, so it can't take the builder fee a fill pays it, and Phoenix refuses the fill"
        )
    } else {
        error
    }
}

fn delegation(who: &TraderInfo) -> Delegation {
    Delegation {
        trader_account: who.trader,
        signer: who.signer,
        subaccount_index: who.subaccount_index,
    }
}

impl Shadow for ChainShadow {
    async fn trader(&self, trader: Pubkey) -> anyhow::Result<TraderInfo> {
        let t = crate::chain::trader(&self.rpc, trader).await?;
        let mut positions = BTreeMap::new();
        for (asset_id, lots) in &t.positions {
            if *lots != 0
                && let Some(symbol) = self.symbol_of(*asset_id)
            {
                positions.insert(symbol, *lots);
            }
        }
        let mut entries = BTreeMap::new();
        if let Some(data) = crate::chain::account_data(&self.rpc, trader).await? {
            for (asset_id, p) in
                phoenix_rise::accounts::trader::Trader::try_from_account_bytes(&data)?.positions()
            {
                let vq = p.to_position().virtual_quote_lot_position.as_inner();
                if let Some(symbol) = self.symbol_of(asset_id)
                    && vq != 0
                    && positions.contains_key(&symbol)
                {
                    entries.insert(symbol, vq);
                }
            }
        }
        let mut stops = BTreeMap::new();
        let co = get_conditional_orders_address(&trader)?;
        if let Some(data) = crate::chain::account_data(&self.rpc, co).await? {
            let orders = ConditionalOrders::try_from_account_bytes(&data)?;
            for (symbol, lots) in &positions {
                let side = if *lots > 0 {
                    PositionSide::Long
                } else {
                    PositionSide::Short
                };
                let asset_id = self.metadata.get_market(symbol).map_or(0, |m| m.asset_id);
                let live = crate::report::live_stops(&orders, asset_id, side);
                if !live.is_empty() {
                    stops.insert(symbol.clone(), live);
                }
            }
        }
        let mut entries = BTreeMap::new();
        if let Some(data) = crate::chain::account_data(&self.rpc, trader).await? {
            for p in crate::orders::guard::positions_from_account(&data)? {
                if let (Some(symbol), Some(vq)) = (self.symbol_of(p.asset_id), p.virtual_quote_lots)
                    && positions.contains_key(&symbol)
                {
                    entries.insert(symbol, vq);
                }
            }
        }
        Ok(TraderInfo {
            trader,
            signer: t.position_authority,
            fee_payer: t.authority,
            subaccount_index: t.subaccount_index,
            positions,
            stops,
            entries,
        })
    }

    async fn simulate(&self, who: &TraderInfo, tx: &Tx) -> SimResult {
        let r = match tx {
            Tx::PlaceStop { .. } => self.place(who, tx).await,
            Tx::PlaceBracket { .. } => self.place_bracket(who, tx).await,
            Tx::Close { .. } => self.close(who, tx).await,
            Tx::PlaceTakeProfits { .. } => self.place_take_profits(who, tx).await,
        };
        r.unwrap_or_else(|e| SimResult {
            ok: false,
            error: Some(format!("couldn't simulate: {e}")),
            ..SimResult::default()
        })
    }

    async fn health(&self, trader: Pubkey, symbols: &[String]) -> anyhow::Result<HealthRead> {
        let margin = crate::hawkeye::margin(&self.rpc, self.metadata, trader).await?;
        let mut funding_micro_bps = BTreeMap::new();
        for symbol in symbols {
            let Some(m) = self.metadata.get_market(symbol) else {
                continue;
            };
            let f = crate::hawkeye::funding(&self.rpc, self.metadata, trader, m.asset_id).await?;
            funding_micro_bps.insert(symbol.clone(), f.projected_1h_rate_micro_bps);
        }
        Ok(HealthRead {
            seq: 0,
            slot: margin.slot,
            at_ms: 0,
            effective_collateral: margin.effective_collateral,
            maintenance_margin: margin.maintenance_margin,
            funding_micro_bps,
            after_shadow_fill: false,
        })
    }

    async fn margin_after(&self, who: &TraderInfo, tx: &Tx) -> Option<(i64, u64)> {
        let (ix, _) = self.close_ix(who, tx).await.ok()?;
        let sim = crate::hawkeye::simulate_then_margin(
            &self.rpc,
            self.metadata,
            &[ix],
            who.fee_payer,
            who.trader,
        )
        .await
        .ok()?;
        sim.margin
            .map(|m| (m.effective_collateral, m.maintenance_margin))
    }
}

/// Phoenix's live mark feed, one subscription per call, kept for the runtime's life.
#[derive(Default)]
pub struct LiveMarks {
    feeds: Vec<crate::feed::LiveFeed>,
}

impl MarkSource for LiveMarks {
    fn subscribe(&mut self, symbols: &[String], out: mpsc::Sender<MarkTick>) -> anyhow::Result<()> {
        // A year: the feed lives as long as the runtime.
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(365 * 24 * 3600);
        let (feed, mut rx) = crate::feed::subscribe(symbols, until)?;
        self.feeds.push(feed);
        tokio::task::spawn_local(async move {
            while let Some(tick) = rx.recv().await {
                if out.send(tick).await.is_err() {
                    break;
                }
            }
        });
        Ok(())
    }

    async fn latest(&mut self, symbols: &[String]) -> BTreeMap<String, f64> {
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut out = BTreeMap::new();
        let Ok((_feed, mut rx)) = crate::feed::subscribe(symbols, until) else {
            return out;
        };
        while out.len() < symbols.len() {
            match rx.recv().await {
                Some(t) if t.mark_price > 0.0 => {
                    out.insert(t.symbol, t.mark_price);
                }
                Some(_) => {}
                None => break,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use phoenix_rise::events::market_events::TraderCollateralTransferredEvent;
    use phoenix_rise::math::quantities::{QuoteLots, SignedQuoteLots};

    use super::*;

    fn transfer(src: Pubkey, dst: Pubkey, amount: u64) -> MarketEvent {
        MarketEvent::TraderCollateralTransferred(TraderCollateralTransferredEvent {
            authority: src.to_bytes(),
            amount: QuoteLots::new(amount),
            src_trader: src.to_bytes(),
            src_trader_sequence_number: 0,
            src_trader_prev_sequence_number_slot: 0,
            src_trader_new_collateral_balance: SignedQuoteLots::new(0),
            dst_trader: dst.to_bytes(),
            dst_trader_sequence_number: 0,
            dst_trader_prev_sequence_number_slot: 0,
            dst_trader_new_collateral_balance: SignedQuoteLots::new(0),
        })
    }

    #[test]
    fn only_a_transfer_from_the_trader_to_our_builder_is_a_builder_fee() {
        let (trader, builder, other) = (
            Pubkey::new_from_array([1; 32]),
            Pubkey::new_from_array([2; 32]),
            Pubkey::new_from_array([3; 32]),
        );
        let events = [
            transfer(trader, builder, 37_212),
            transfer(trader, other, 1_000),
            transfer(other, builder, 500),
        ];
        assert_eq!(
            fill_from_events(&events, trader, builder).builder_fee,
            37_212
        );
    }
}
