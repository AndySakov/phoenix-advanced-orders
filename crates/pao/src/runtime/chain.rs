//! The runtime against mainnet: trader reads over RPC, transactions built by the executor and
//! simulated with signature checks off, and Phoenix's live mark feed. Nothing is sent, except
//! for live traders (`RATCHET_LIVE_TRADERS`), through [`crate::live::execute`].

use std::collections::BTreeMap;
use std::sync::Arc;

use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
use phoenix_rise::accounts::perp_asset_map::PerpAssetMap;
use phoenix_rise::api::{PhoenixMetadata, SharedExchangeCacheStore};
use phoenix_rise::events::MarketEvent;
use phoenix_rise::ix::prelude::get_conditional_orders_address;
use phoenix_rise::ix::types::Side;
use phoenix_rise::math::quantities::{BaseLots, QuoteLots, Ticks};
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;
use tokio::sync::mpsc;

use super::{FillLots, HealthRead, Landing, MarkSource, Shadow, SimResult, TraderInfo, Tx};
use crate::executor::{
    Delegation, Executor, NativeStop, ReduceOnlyIoc, simulate_exact, simulate_reading,
    unsigned_transaction,
};
use crate::landing::Landed;
use crate::live::{Attempt, Build, Gate, LiveConfig, LiveSim, Outcome, Ticket, Wire};
use crate::mark::MarkTick;
use crate::privy::Privy;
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
    live: Option<Live>,
}

/// Live mode's gate and signer.
struct Live {
    config: LiveConfig,
    gate: Arc<tokio::sync::Mutex<Gate>>,
    wire: ChainWire,
    /// Where spawned landings report back; the receiver goes to the live world.
    done: mpsc::UnboundedSender<Landing>,
    landings: std::cell::RefCell<Option<mpsc::UnboundedReceiver<Landing>>>,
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
            live: None,
        }
    }

    /// Reads and simulates through `rpc` instead of the `RPC` environment variable's.
    pub fn with_rpc(mut self, rpc: SolanaRpc) -> Self {
        self.rpc = rpc;
        self
    }

    /// Sends for real for `live`'s traders; everyone else stays in shadow mode. Each send's
    /// signature goes to `store` before it goes to the RPC, and leaves once it settles.
    pub fn with_live(
        mut self,
        live: Option<(LiveConfig, Arc<Privy>)>,
        store: Option<Arc<crate::persist::Store>>,
    ) -> Self {
        self.live = live.map(|(config, privy)| {
            let (done, landings) = mpsc::unbounded_channel();
            Live {
                config: config.clone(),
                gate: Arc::new(tokio::sync::Mutex::new(match store {
                    Some(store) => Gate::new(config).with_store(store, crate::live::unix_ms()),
                    None => Gate::new(config),
                })),
                wire: ChainWire {
                    rpc: Arc::new(SolanaRpc::new(self.rpc.url())),
                    privy,
                    metadata: self.metadata,
                    builder_account: self.builder_account,
                },
                done,
                landings: std::cell::RefCell::new(Some(landings)),
            }
        });
        self
    }

    /// The instructions for `tx`, without the compute limit. `pao live check` builds with it.
    pub async fn instructions(
        &self,
        who: &TraderInfo,
        tx: &Tx,
    ) -> anyhow::Result<Vec<Instruction>> {
        let d = delegation(who);
        let mut ixs = match tx {
            Tx::Close { .. } | Tx::Cancel { .. } => Vec::new(),
            _ if who.conditional_orders => Vec::new(),
            _ => vec![self.executor.create_conditional_orders(d)?],
        };
        ixs.extend(match tx {
            Tx::PlaceStop {
                symbol,
                side,
                trigger,
                replace,
            } => {
                let stop = sized(
                    NativeStop::with_slippage(*side, *trigger, STOP_SLIPPAGE_BPS),
                    who,
                    symbol,
                );
                match replace {
                    Some(index) => self
                        .executor
                        .ratchet(d, self.metadata, symbol, *index, stop)?,
                    None => vec![
                        self.executor
                            .wrap(self.executor.place_stop(d, self.metadata, symbol, stop)?, d)?,
                    ],
                }
            }
            Tx::PlaceBracket {
                symbol,
                side,
                stop,
                take_profit,
                replace,
            } => {
                let stop_leg = sized(
                    NativeStop::with_slippage(*side, *stop, STOP_SLIPPAGE_BPS),
                    who,
                    symbol,
                );
                let tp_leg = NativeStop::with_slippage(*side, *take_profit, STOP_SLIPPAGE_BPS);
                match replace {
                    Some(index) => self.executor.ratchet_bracket(
                        d,
                        self.metadata,
                        symbol,
                        *index,
                        stop_leg,
                        tp_leg,
                    )?,
                    None => {
                        vec![self.executor.wrap(
                            self.executor.place_bracket(
                                d,
                                self.metadata,
                                symbol,
                                stop_leg,
                                tp_leg,
                            )?,
                            d,
                        )?]
                    }
                }
            }
            Tx::PlaceTakeProfits {
                symbol,
                side,
                legs,
                cancel,
            } => cancel
                .iter()
                .map(|&index| self.executor.cancel_stop(d, self.metadata, symbol, index))
                .chain(legs.iter().map(|&(trigger, base_lots)| {
                    let execution = NativeStop::with_slippage(*side, trigger, STOP_SLIPPAGE_BPS)
                        .execution_ticks;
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
                }))
                .collect::<anyhow::Result<Vec<_>>>()?,
            Tx::Close { .. } => self.close_ixs(who, tx).await?.0,
            Tx::Cancel { symbol, orders, .. } => orders
                .iter()
                .map(|o| self.executor.cancel_stop(d, self.metadata, symbol, o.index))
                .collect::<anyhow::Result<Vec<_>>>()?,
        });
        Ok(ixs)
    }

    /// The most `tx`'s fills could be worth in USDC, with `held` base lots in the position: a
    /// close at its limit, a stop or take-profit at its worst execution price.
    pub fn notional_bound(&self, tx: &Tx, held: u64) -> anyhow::Result<f64> {
        let calc = self
            .metadata
            .get_market_calculator(tx.symbol())
            .ok_or_else(|| anyhow::anyhow!("unknown {}", tx.symbol()))?;
        let units = |lots: u64| calc.base_lots_to_units(BaseLots::new(lots));
        let price = |ticks: u64| calc.ticks_to_price(Ticks::new(ticks));
        let stop = 1.0 + f64::from(STOP_SLIPPAGE_BPS) / 10_000.0;
        Ok(match tx {
            Tx::Close {
                base_lots, mark, ..
            } => units(*base_lots) * price(*mark) * (1.0 + CLOSE_SLIPPAGE),
            Tx::PlaceStop { trigger, .. } => units(held) * price(*trigger) * stop,
            Tx::PlaceBracket {
                stop: s,
                take_profit,
                ..
            } => units(held) * price((*s).max(*take_profit)) * stop,
            Tx::PlaceTakeProfits { legs, .. } => {
                legs.iter().map(|&(t, l)| units(l) * price(t)).sum::<f64>() * stop
            }
            Tx::Cancel { .. } => 0.0,
        })
    }

    /// Simulates `tx`, or says why it couldn't: an RPC that couldn't be reached is
    /// [`crate::rpc::transient`].
    async fn try_simulate(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        match tx {
            Tx::PlaceStop { .. } => self.place(who, tx).await,
            Tx::PlaceBracket { .. } => self.place_bracket(who, tx).await,
            Tx::Close { .. } => self.close(who, tx).await,
            Tx::PlaceTakeProfits { .. } | Tx::Cancel { .. } => {
                self.place_take_profits(who, &still_resting(tx, who)?).await
            }
        }
    }

    /// The shadow simulation before a live send. `Err`: why the RPC couldn't be reached, a
    /// network failure the order may try again after, not a refusal.
    async fn live_shadow(&self, who: &TraderInfo, tx: &Tx) -> Result<SimResult, String> {
        match self.try_simulate(who, tx).await {
            Ok(shadow) => Ok(shadow),
            Err(e) if crate::rpc::transient(&e) => Err(format!(
                "the shadow simulation couldn't reach the RPC: {e:#}"
            )),
            Err(e) => Ok(couldnt_simulate(&e)),
        }
    }

    /// Sends `tx` for real after its shadow simulation passed; refuses if it didn't.
    /// For a live trader whose shadow simulation passed: checks and reserves the send here,
    /// then lands it in a task of its own, which reports on [`Shadow::landings`]. Returns the
    /// refusal, or a result marked `sending`.
    async fn send_live(
        &self,
        live: &Live,
        who: &TraderInfo,
        tx: &Tx,
        shadow: SimResult,
        order: Option<crate::persist::SavedOrder>,
    ) -> SimResult {
        if !shadow.ok {
            let why = match &shadow.error {
                Some(e) => format!("the shadow simulation failed: {e}"),
                None => "the shadow simulation failed".into(),
            };
            return refused_sim(shadow, Outcome::refused(why));
        }
        let (ticket, ixs, signer) = match self.prepare_live(live, who, tx).await {
            Ok(Ok((ticket, ixs, signer))) => (ticket.for_order(order), ixs, signer),
            Ok(Err(o)) => return refused_sim(shadow, o),
            Err(e) if crate::rpc::transient(&e) => {
                return refused_sim(shadow, Outcome::unreached(format!("{e:#}")));
            }
            Err(e) => return refused_sim(shadow, Outcome::refused(format!("{e:#}"))),
        };
        let (gate, wire, done) = (live.gate.clone(), live.wire.clone(), live.done.clone());
        let trader = who.trader;
        let landed_sim = shadow.clone();
        tokio::task::spawn_local(async move {
            let landed = crate::live::land(&wire, ticket, &ixs, signer).await;
            gate.lock().await.settle(trader, &landed);
            let out = crate::live::outcome(landed);
            let sim = if out.landed() {
                SimResult {
                    live: Some(out),
                    ..landed_sim
                }
            } else {
                refused_sim(landed_sim, out)
            };
            let _ = done.send(Landing { trader, sim });
        });
        SimResult {
            ok: true,
            units: shadow.units,
            live: Some(Outcome {
                signature: None,
                status: Some(SENDING.into()),
                refused: None,
                error: None,
                retry: false,
            }),
            ..SimResult::default()
        }
    }

    #[allow(clippy::type_complexity)]
    async fn prepare_live(
        &self,
        live: &Live,
        who: &TraderInfo,
        tx: &Tx,
    ) -> anyhow::Result<Result<(Ticket, Vec<Instruction>, Pubkey), Outcome>> {
        let wallet = live
            .wire
            .privy
            .known(who.trader)
            .await
            .ok_or_else(|| anyhow::anyhow!("no Privy wallet for {}", who.trader))?
            .pubkey()?;
        anyhow::ensure!(
            who.signer == wallet,
            "the position authority {} isn't the trader's Privy wallet {wallet}",
            who.signer
        );
        let before = who.positions.get(tx.symbol()).copied().unwrap_or(0);
        let ixs = self.instructions(who, tx).await?;
        let notional_bound_usdc = self.notional_bound(tx, before.unsigned_abs())?;
        let asset_id = self
            .metadata
            .get_market(tx.symbol())
            .ok_or_else(|| anyhow::anyhow!("unknown {}", tx.symbol()))?
            .asset_id;
        let attempt = Attempt {
            trader: who.trader,
            signer: wallet,
            tx,
            ixs,
            before,
            asset_id,
            notional_bound_usdc,
        };
        let mut gate = live.gate.lock().await;
        Ok(crate::live::prepare(&mut gate, &live.wire, &attempt)
            .await
            .map(|ticket| (ticket, attempt.ixs.clone(), wallet)))
    }

    /// The trader as [`Shadow::trader`] reads it, from its account's bytes and its
    /// conditional-orders account's (`None`: no such account).
    pub fn trader_info(
        &self,
        trader: Pubkey,
        data: &[u8],
        co_data: Option<&[u8]>,
    ) -> anyhow::Result<TraderInfo> {
        let t = crate::chain::trader_view(trader, data, 0)?;
        let mut positions = BTreeMap::new();
        for (asset_id, lots) in &t.positions {
            if *lots != 0
                && let Some(symbol) = self.symbol_of(*asset_id)
            {
                positions.insert(symbol, *lots);
            }
        }
        let mut stops = BTreeMap::new();
        let mut take_profits = BTreeMap::new();
        let mut resting: super::RestingOrders = BTreeMap::new();
        if let Some(data) = co_data {
            let orders = ConditionalOrders::try_from_account_bytes(data)?;
            for (asset_id, index, less, greater, lots) in crate::report::live_orders(&orders) {
                if let Some(symbol) = self.symbol_of(u64::from(asset_id)) {
                    resting.entry(symbol).or_default().push(super::Resting {
                        index,
                        less,
                        greater,
                        lots,
                    });
                }
            }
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
                let tps = crate::report::live_take_profits(&orders, asset_id, side);
                if !tps.is_empty() {
                    take_profits.insert(symbol.clone(), tps);
                }
            }
        }
        let mut entries = BTreeMap::new();
        for p in crate::orders::guard::positions_from_account(data)? {
            if let (Some(symbol), Some(vq)) = (self.symbol_of(p.asset_id), p.virtual_quote_lots)
                && positions.contains_key(&symbol)
            {
                entries.insert(symbol, (p.base_lots, vq));
            }
        }
        let mut sequences = BTreeMap::new();
        for (asset_id, p) in
            phoenix_rise::accounts::trader::Trader::try_from_account_bytes(data)?.positions()
        {
            if let Some(symbol) = self.symbol_of(asset_id)
                && positions.contains_key(&symbol)
            {
                sequences.insert(symbol, p.to_position().position_sequence_number);
            }
        }
        Ok(TraderInfo {
            trader,
            signer: t.position_authority,
            fee_payer: t.authority,
            subaccount_index: t.subaccount_index,
            positions,
            stops,
            take_profits,
            resting,
            entries,
            sequences,
            conditional_orders: co_data.is_some(),
        })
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
            ..
        } = tx
        else {
            unreachable!("place takes a PlaceStop");
        };
        let ixs = self.instructions(who, tx).await?;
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
            error: sim.err.as_ref().map(|_| crate::report::sim_error(&sim)),
            fill: None,
            stop_after,
            live: None,
        })
    }

    async fn place_bracket(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let Tx::PlaceBracket {
            symbol,
            side,
            stop,
            take_profit,
            ..
        } = tx
        else {
            unreachable!("place_bracket takes a PlaceBracket");
        };
        let ixs = self.instructions(who, tx).await?;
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
            error: sim.err.as_ref().map(|_| crate::report::sim_error(&sim)),
            fill: None,
            stop_after,
            live: None,
        })
    }

    async fn place_take_profits(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let ixs = self.instructions(who, tx).await?;
        let co = get_conditional_orders_address(&who.trader)?;
        let sim =
            simulate_reading(&self.rpc, &unsigned_transaction(&ixs, who.fee_payer), &[co]).await?;
        Ok(SimResult {
            ok: sim.err.is_none(),
            units: sim.units_consumed,
            error: sim.err.as_ref().map(|_| crate::report::sim_error(&sim)),
            fill: None,
            stop_after: None,
            live: None,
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

    /// The close's reduce-only IOC behind a cancel of each stop in [`crossed_stops`], and the
    /// IOC's limit price.
    async fn close_ixs(
        &self,
        who: &TraderInfo,
        tx: &Tx,
    ) -> anyhow::Result<(Vec<Instruction>, f64)> {
        let d = delegation(who);
        let mut ixs = crossed_stops(tx, who)
            .into_iter()
            .map(|i| self.executor.cancel_stop(d, self.metadata, tx.symbol(), i))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let (ix, limit_price) = self.close_ix(who, tx).await?;
        ixs.push(ix);
        Ok((ixs, limit_price))
    }

    async fn close(&self, who: &TraderInfo, tx: &Tx) -> anyhow::Result<SimResult> {
        let Tx::Close { symbol, .. } = tx else {
            unreachable!("close takes a Close");
        };
        let (ixs, limit_price) = self.close_ixs(who, tx).await?;
        let sim = simulate_reading(
            &self.rpc,
            &unsigned_transaction(&ixs, who.fee_payer),
            &[who.trader],
        )
        .await?;
        if sim.err.is_some() {
            let asset_id = self.metadata.get_market(symbol).map_or(0, |m| m.asset_id);
            return Ok(SimResult {
                ok: false,
                units: sim.units_consumed,
                error: Some(crate::report::fill_report(&sim, who.trader, asset_id)?),
                fill: None,
                stop_after: None,
                live: None,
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
            live: None,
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

fn delegation(who: &TraderInfo) -> Delegation {
    Delegation {
        trader_account: who.trader,
        signer: who.signer,
        subaccount_index: who.subaccount_index,
    }
}

impl Shadow for ChainShadow {
    async fn trader(&self, trader: Pubkey) -> anyhow::Result<TraderInfo> {
        let data = crate::chain::account_data(&self.rpc, trader)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no account {trader}"))?;
        let co = get_conditional_orders_address(&trader)?;
        let co_data = crate::chain::account_data(&self.rpc, co).await?;
        let mut info = self.trader_info(trader, &data, co_data.as_deref())?;
        // A live send pays from the Privy wallet (the position authority); every simulation
        // for a live trader pays from it too, so it simulates what will be sent. The account's
        // owner may hold no SOL at all.
        if self
            .live
            .as_ref()
            .is_some_and(|l| l.config.is_live(&trader))
        {
            info.fee_payer = info.signer;
        }
        Ok(info)
    }

    async fn simulate(&self, who: &TraderInfo, tx: &Tx) -> SimResult {
        self.try_simulate(who, tx)
            .await
            .unwrap_or_else(|e| couldnt_simulate(&e))
    }

    async fn execute(&self, who: &TraderInfo, tx: &Tx) -> SimResult {
        self.execute_for(who, tx, None).await
    }

    async fn execute_for(
        &self,
        who: &TraderInfo,
        tx: &Tx,
        order: Option<crate::persist::SavedOrder>,
    ) -> SimResult {
        match &self.live {
            Some(live) if live.gate.lock().await.config().is_live(&who.trader) => {
                // The cached read can be stale (a stop placed in Phoenix's UI creates the
                // conditional-orders account): simulate, check and build from the chain now.
                let fresh = match self.trader(who.trader).await {
                    Ok(fresh) => fresh,
                    Err(e) => {
                        return refused_sim(
                            SimResult::default(),
                            Outcome::unreached(format!("couldn't read the trader: {e:#}")),
                        );
                    }
                };
                let tx = match fit_close(tx, who, &fresh) {
                    Ok(tx) => tx,
                    Err(why) => return refused_sim(SimResult::default(), Outcome::refused(why)),
                };
                if let Err(why) = clear_of_the_keeper(&tx, &fresh) {
                    return refused_sim(SimResult::default(), Outcome::refused(why));
                }
                let tx = &cancel_only_live_stops(&tx, &fresh);
                let tx = &match still_resting(tx, &fresh) {
                    Ok(tx) => tx,
                    Err(why) => {
                        return refused_sim(
                            SimResult::default(),
                            Outcome::refused(format!("{why:#}")),
                        );
                    }
                };
                let shadow = match self.live_shadow(&fresh, tx).await {
                    Ok(shadow) => shadow,
                    Err(why) => {
                        return refused_sim(SimResult::default(), Outcome::unreached(why));
                    }
                };
                let (fresh, shadow) = match keeping_stops_on_a_short_fill(tx, &fresh, &shadow) {
                    Some(kept) => match self.live_shadow(&kept, tx).await {
                        Ok(shadow) => (kept, shadow),
                        Err(why) => {
                            return refused_sim(SimResult::default(), Outcome::unreached(why));
                        }
                    },
                    None => (fresh, shadow),
                };
                self.send_live(live, &fresh, tx, shadow, order).await
            }
            _ => self.simulate(who, tx).await,
        }
    }

    fn landings(&self) -> Option<mpsc::UnboundedReceiver<Landing>> {
        self.live.as_ref()?.landings.borrow_mut().take()
    }

    fn is_live(&self, trader: &Pubkey) -> bool {
        self.live.as_ref().is_some_and(|l| l.config.is_live(trader))
    }

    async fn release(&self, trader: Pubkey) -> bool {
        match &self.live {
            Some(live) => live.gate.lock().await.release(&live.wire, trader).await,
            None => true,
        }
    }

    async fn resolved(&self, trader: Pubkey, signature: &str) -> Option<bool> {
        let live = self.live.as_ref()?;
        live.gate
            .lock()
            .await
            .resolved(&live.wire, trader, signature)
            .await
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

/// A live result the World hasn't seen yet: the landing is still running.
pub(crate) const SENDING: &str = "sending";

/// `shadow` with `out`, a send that was refused or didn't land: failed, no fill.
/// `stop` sized at the position it protects now, so it never fills more than the lots the
/// notional cap was checked against, however the position grows after.
fn sized(stop: NativeStop, who: &TraderInfo, symbol: &str) -> NativeStop {
    match who.positions.get(symbol).map(|l| l.unsigned_abs()) {
        Some(lots) if lots > 0 => stop.sized(lots),
        _ => stop,
    }
}

/// `tx` sized to the chain as read now (`fresh`), not the read the order sized it from
/// (`cached`). Phoenix's keeper (a stop or take-profit leg) or the trader may have reduced the
/// position since. A close of the whole position, like the backstop's, closes what is left
/// of it, never more than it asked for. Any other close sized from a bigger position than the
/// chain holds is refused: closing from the older read would close the reduced part twice.
/// A position closed and opened again since (its sequence number moved on) is refused
/// whatever its size: the close was for the old one.
fn fit_close(tx: &Tx, cached: &TraderInfo, fresh: &TraderInfo) -> Result<Tx, String> {
    let Tx::Close {
        symbol,
        side,
        base_lots,
        ..
    } = tx
    else {
        return Ok(tx.clone());
    };
    if let (Some(was), Some(now)) = (cached.sequences.get(symbol), fresh.sequences.get(symbol))
        && was != now
    {
        return Err(format!(
            "the {symbol} position on chain isn't the one this close was sized from: it was \
             closed and another opened since; not closing the new one"
        ));
    }
    let open = |w: &TraderInfo| {
        super::machine::open_lots(w.positions.get(symbol).copied().unwrap_or(0), *side)
    };
    let (was, now) = (open(cached), open(fresh));
    if now >= was {
        return Ok(tx.clone());
    }
    if now == 0 {
        return Err(format!(
            "the {symbol} position is flat on chain, not the {was} lots this close was sized from: \
             something else closed it first; nothing left to close"
        ));
    }
    if *base_lots < was {
        return Err(format!(
            "the {symbol} position is {now} lots on chain, not the {was} this close was sized from: \
             something else reduced it first; not closing from the older read"
        ));
    }
    let mut tx = tx.clone();
    if let Tx::Close { base_lots, .. } = &mut tx {
        *base_lots = now;
    }
    Ok(tx)
}

/// The stops a close of the whole position in `who` cancels in its own transaction, ahead of
/// the close: the position's stops its mark has reached, which Phoenix's keeper may be filling
/// right now. The keeper's fill and the close can't both land in full then. If the close lands
/// first, the stop is gone and the keeper has nothing to fire, now or on a position opened
/// later. If the keeper lands first, the close only takes what is left (reduce-only). A
/// partial close cancels nothing: the stop still protects what it leaves.
fn crossed_stops(tx: &Tx, who: &TraderInfo) -> Vec<u8> {
    let Tx::Close {
        symbol,
        side,
        base_lots,
        mark,
        ..
    } = tx
    else {
        return Vec::new();
    };
    let open = super::machine::open_lots(who.positions.get(symbol).copied().unwrap_or(0), *side);
    if open == 0 || *base_lots < open {
        return Vec::new();
    }
    who.stops
        .get(symbol)
        .into_iter()
        .flatten()
        .filter(|&&(_, trigger)| match side {
            PositionSide::Long => *mark <= trigger,
            PositionSide::Short => *mark >= trigger,
        })
        .map(|&(index, _)| index)
        .collect()
}

/// Refuses a partial close (cross, trim, guard, time exit, a scale-out chunk) while one of the
/// position's stops or take-profit legs in `who` is crossed at its mark: Phoenix's keeper may
/// be filling it right now, and the two landing together would close more than the close's
/// share, which reduce-only doesn't bound. A close of the whole position goes: reduce-only
/// bounds it, and it cancels the crossed stops ([`crossed_stops`]).
fn clear_of_the_keeper(tx: &Tx, who: &TraderInfo) -> Result<(), String> {
    let Tx::Close {
        symbol,
        side,
        base_lots,
        mark,
        ..
    } = tx
    else {
        return Ok(());
    };
    let open = super::machine::open_lots(who.positions.get(symbol).copied().unwrap_or(0), *side);
    if open == 0 || *base_lots >= open {
        return Ok(());
    }
    let stop = who
        .stops
        .get(symbol)
        .into_iter()
        .flatten()
        .map(|&(_, trigger)| trigger)
        .find(|&trigger| match side {
            PositionSide::Long => *mark <= trigger,
            PositionSide::Short => *mark >= trigger,
        });
    let leg = who
        .take_profits
        .get(symbol)
        .into_iter()
        .flatten()
        .map(|&(_, trigger, _)| trigger)
        .find(|&trigger| match side {
            PositionSide::Long => *mark >= trigger,
            PositionSide::Short => *mark <= trigger,
        });
    let (what, trigger) = match (stop, leg) {
        (Some(t), _) => ("stop", t),
        (None, Some(t)) => ("take-profit leg", t),
        (None, None) => return Ok(()),
    };
    Err(format!(
        "the {symbol} position's {what} at {trigger} ticks is crossed at the mark {mark}: \
         Phoenix's keeper may be filling it now, and a partial close of {base_lots} of {open} \
         lots alongside could close more than its share; not sent"
    ))
}

/// `who` without the stops [`crossed_stops`] would cancel, when `sim` filled less than all of
/// the close `tx`: cancelling them would leave the lots it doesn't fill without a native stop.
/// The close then goes without the cancel, as a partial close does. `None`: nothing to keep.
fn keeping_stops_on_a_short_fill(tx: &Tx, who: &TraderInfo, sim: &SimResult) -> Option<TraderInfo> {
    let Tx::Close {
        symbol, base_lots, ..
    } = tx
    else {
        return None;
    };
    let cancels = crossed_stops(tx, who);
    if cancels.is_empty() || sim.fill.is_some_and(|f| f.base_lots >= *base_lots) {
        return None;
    }
    let mut kept = who.clone();
    if let Some(stops) = kept.stops.get_mut(symbol) {
        stops.retain(|(i, _)| !cancels.contains(i));
    }
    Some(kept)
}

/// `tx` without its cancel when the index it replaces isn't one of the position's stops in
/// `who` (cancelled in Phoenix's UI, or filled): Phoenix may have given that index to another
/// order since, which the cancel would take down.
fn cancel_only_live_stops(tx: &Tx, who: &TraderInfo) -> Tx {
    let mut tx = tx.clone();
    if let Tx::PlaceStop {
        symbol, replace, ..
    }
    | Tx::PlaceBracket {
        symbol, replace, ..
    } = &mut tx
        && let Some(index) = *replace
        && !who
            .stops
            .get(symbol.as_str())
            .is_some_and(|s| s.iter().any(|(i, _)| *i == index))
    {
        *replace = None;
    }
    tx
}

/// A [`Tx::Cancel`] of only the orders `who` still holds as the order read them: same index,
/// legs and size. Any other order at that index took it since (the keeper fired ours, or the
/// trader cancelled it), and cancelling it would take down an order this one didn't place.
/// `Err` when none is left. Any other `tx` is unchanged.
fn still_resting(tx: &Tx, who: &TraderInfo) -> anyhow::Result<Tx> {
    let Tx::Cancel {
        symbol,
        side,
        orders,
    } = tx
    else {
        return Ok(tx.clone());
    };
    let held = who
        .resting
        .get(symbol)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let orders: Vec<_> = orders
        .iter()
        .filter(|o| held.contains(o))
        .copied()
        .collect();
    anyhow::ensure!(
        !orders.is_empty(),
        "nothing to cancel: the {symbol} orders it placed are no longer on Phoenix as placed"
    );
    Ok(Tx::Cancel {
        symbol: symbol.clone(),
        side: *side,
        orders,
    })
}

fn couldnt_simulate(e: &anyhow::Error) -> SimResult {
    SimResult {
        ok: false,
        error: Some(format!("couldn't simulate: {e}")),
        ..SimResult::default()
    }
}

fn refused_sim(shadow: SimResult, out: Outcome) -> SimResult {
    SimResult {
        ok: false,
        units: shadow.units,
        error: Some(match (&out.refused, &out.error) {
            (Some(r), _) => format!("Live: not sent: {r}"),
            (None, Some(e)) => format!("Live: {e}"),
            (None, None) => "Live: not confirmed".into(),
        }),
        fill: None,
        stop_after: None,
        live: Some(out),
    }
}

/// Live mode's chain and signer: the RPC and the trader's Privy wallet.
#[derive(Clone)]
struct ChainWire {
    rpc: Arc<SolanaRpc>,
    privy: Arc<Privy>,
    metadata: &'static PhoenixMetadata,
    builder_account: Pubkey,
}

impl crate::live::SimulateExact for ChainWire {
    fn simulate_exact<'a>(
        &'a self,
        tx: &'a [u8],
        trader: Pubkey,
        symbol: &'a str,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<LiveSim>> {
        Box::pin(simulate_live(
            &self.rpc,
            self.metadata,
            self.builder_account,
            tx,
            trader,
            symbol,
        ))
    }
}

impl Wire for ChainWire {
    async fn latest_blockhash(&self) -> anyhow::Result<solana_message::Hash> {
        let r = self
            .rpc
            .call(
                "getLatestBlockhash",
                serde_json::json!([{"commitment": "confirmed"}]),
            )
            .await?;
        let hash = bs58::decode(r["value"]["blockhash"].as_str().unwrap_or_default())
            .into_vec()?
            .try_into()
            .map_err(|_| anyhow::anyhow!("bad blockhash in {r}"))?;
        Ok(solana_message::Hash::new_from_array(hash))
    }

    async fn simulate(&self, tx: &[u8], trader: Pubkey, symbol: &str) -> anyhow::Result<LiveSim> {
        simulate_live(
            &self.rpc,
            self.metadata,
            self.builder_account,
            tx,
            trader,
            symbol,
        )
        .await
    }

    async fn land(
        &self,
        ticket: Ticket,
        trader: Pubkey,
        build: Build<'_>,
    ) -> anyhow::Result<Landed> {
        let privy = crate::live::PrivySigner {
            privy: &self.privy,
            trader,
        };
        let signer = crate::live::SimulateFirst {
            ticket: &ticket,
            sim: self,
            signer: &privy,
        };
        let record = |signature: &str, last_valid_block_height: u64| {
            ticket.record(signature, last_valid_block_height)
        };
        crate::landing::land_recorded(
            &crate::landing::Rpc::new(self.rpc.url()),
            &signer,
            build,
            &record,
        )
        .await
    }

    async fn settled(&self, signature: &str, last_valid: u64) -> anyhow::Result<Option<bool>> {
        use crate::landing::{Settled, Status};
        let s = crate::landing::settle(
            &crate::landing::Rpc::new(self.rpc.url()),
            signature,
            last_valid,
        )
        .await?;
        Ok(match s {
            Settled::Landed(l) => Some(l.status != Status::Failed),
            Settled::Expired => Some(false),
            Settled::Pending => None,
        })
    }
}

/// Simulates a live transaction exactly as it will be signed, reading the trader's position
/// after and what it filled. Live mode's [`Wire::simulate`]; `pao live check` uses it too.
pub async fn simulate_live(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    builder_account: Pubkey,
    tx: &[u8],
    trader: Pubkey,
    symbol: &str,
) -> anyhow::Result<LiveSim> {
    let co = get_conditional_orders_address(&trader)?;
    let read = [trader, co];
    // Only triggers are held against the mark: a close doesn't wait for it.
    let triggers = crate::live::conditional_orders(tx).is_ok_and(|o| !o.is_empty());
    let (sim, mark) = futures::join!(simulate_exact(rpc, tx, &read), async {
        match triggers {
            true => Some(read_mark(rpc, metadata, symbol).await),
            false => None,
        }
    });
    let sim = sim?;
    if sim.err.is_some() {
        return Ok(LiveSim {
            error: Some(crate::report::sim_error(&sim)),
            retry: crate::report::sim_retry(&sim),
            units: sim.units_consumed,
            logs: sim.logs,
            ..LiveSim::default()
        });
    }
    let market = metadata
        .get_market(symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    let position_after = match sim.accounts.first() {
        Some(Some(data)) => Some(
            crate::orders::guard::positions_from_account(data)?
                .into_iter()
                .find(|p| p.asset_id == u64::from(market.asset_id))
                .map_or(0, |p| p.base_lots),
        ),
        _ => None,
    };
    let resting_after = match sim.accounts.get(1) {
        Some(Some(data)) => Some(resting_legs(
            &ConditionalOrders::try_from_account_bytes(data)?,
            market.asset_id,
        )),
        _ => Some(Vec::new()),
    };
    let mark = mark.transpose().map_err(|e| {
        let e = e.context(format!("couldn't read the {symbol} mark on chain"));
        match crate::rpc::transient(&e) {
            true => e,
            false => crate::live::MarkWait(format!("{e:#}")).into(),
        }
    })?;
    let fill = fill_from_events(&sim.events, trader, builder_account);
    let fill_usdc = metadata
        .get_market_calculator(symbol)
        .map_or(f64::INFINITY, |c| {
            c.quote_lots_to_usd(QuoteLots::new(fill.quote_lots))
        });
    Ok(LiveSim {
        error: None,
        retry: false,
        units: sim.units_consumed,
        position_after,
        fill_usdc,
        logs: sim.logs,
        resting_after,
        mark,
    })
}

/// `symbol`'s mark in Phoenix's perp asset map now.
async fn read_mark(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    symbol: &str,
) -> anyhow::Result<crate::live::ChainMark> {
    use base64::Engine as _;
    // The map is 1.6 MB, mostly zeros: compressed, a few tens of KB.
    let r = rpc
        .call(
            "getAccountInfo",
            serde_json::json!([
                metadata.keys().perp_asset_map,
                {"encoding": "base64+zstd", "commitment": "confirmed"}
            ]),
        )
        .await?;
    let data = r["value"]["data"][0]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("no perp asset map"))?;
    let data = zstd::decode_all(
        base64::engine::general_purpose::STANDARD
            .decode(data)?
            .as_slice(),
    )?;
    chain_mark(&data, symbol, r["context"]["slot"].as_u64().unwrap_or(0))
}

/// `symbol`'s mark in Phoenix's perp asset map, read at slot `read_at`.
pub fn chain_mark(
    perp_asset_map: &[u8],
    symbol: &str,
    read_at: u64,
) -> anyhow::Result<crate::live::ChainMark> {
    let entry = PerpAssetMap::try_from_account_bytes(perp_asset_map)?
        .find_by_symbol(symbol)?
        .ok_or_else(|| anyhow::anyhow!("{symbol} isn't in the perp asset map"))?;
    let price = entry.metadata.oracle_price().mark_price.price;
    Ok(crate::live::ChainMark {
        ticks: price.ticks.as_inner(),
        set_at: price.slot,
        read_at,
    })
}

/// Every active leg on `asset_id` in a conditional-orders account.
pub fn resting_legs(orders: &ConditionalOrders<'_>, asset_id: u32) -> Vec<crate::live::RestingLeg> {
    let mut out = Vec::new();
    for o in orders.iter().flatten() {
        if o.asset_id() != asset_id || !o.is_active() {
            continue;
        }
        let base_lots = (!o.flags().uses_percent()).then(|| o.fillable_size().as_inner());
        for leg in [o.greater_trigger_order(), o.less_trigger_order()] {
            if leg.is_active() {
                out.push(crate::live::RestingLeg {
                    greater_than: leg.flags().is_greater_than_trigger(),
                    bid: leg.flags().is_bid(),
                    base_lots,
                });
            }
        }
    }
    out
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

    #[test]
    fn a_cancel_goes_only_for_orders_the_fresh_read_holds_as_placed() {
        let order = |index, lots| super::super::Resting {
            index,
            less: Some(5893),
            greater: None,
            lots,
        };
        let mut who = crate::runtime::testing::Fake::new(true).info.into_inner();
        who.positions.clear();
        who.resting = BTreeMap::from([("SOL".to_string(), vec![order(1, Some(482))])]);
        let cancel = |orders| Tx::Cancel {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            orders,
        };
        // #2 isn't on chain any more: only #1 is cancelled.
        assert_eq!(
            still_resting(
                &cancel(vec![order(1, Some(482)), order(2, Some(482))]),
                &who
            )
            .unwrap(),
            cancel(vec![order(1, Some(482))])
        );
        // #1 holds another size: another order took the index since.
        assert_eq!(
            still_resting(&cancel(vec![order(1, Some(100))]), &who)
                .unwrap_err()
                .to_string(),
            "nothing to cancel: the SOL orders it placed are no longer on Phoenix as placed"
        );
    }

    /// Each live market's mark, read from Phoenix's perp asset map as live mode reads it before
    /// signing a trigger: Phoenix keeps it within a few slots of now.
    #[tokio::test]
    #[ignore = "network: reads mainnet"]
    async fn the_mark_on_chain_is_fresh() {
        crate::init_tls();
        let rpc = SolanaRpc::from_env();
        let metadata = crate::runtime::testing::metadata();
        for symbol in crate::live::LIVE_SYMBOLS {
            let mark = read_mark(&rpc, metadata, symbol).await.unwrap();
            println!("{symbol}: {mark:?}");
            assert!(mark.ticks > 0, "{symbol}");
            assert!(
                mark.read_at.saturating_sub(mark.set_at) <= crate::live::MAX_MARK_AGE_SLOTS,
                "{symbol}: {mark:?}"
            );
        }
    }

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

    /// Our builder is onboarded, and a reduce-only close through it fills in simulation.
    /// Simulation only: no live config, so nothing can be sent.
    #[tokio::test]
    #[ignore = "network: reads and simulates against mainnet"]
    async fn mainnet_a_close_through_our_builder_fills() {
        crate::init_tls();
        std::env::set_current_dir(crate::runtime::testing::ROOT).unwrap();
        let builder = crate::executor::our_builder();
        let rpc = SolanaRpc::from_env();
        assert_eq!(
            crate::chain::builder_can_receive_fees(&rpc, builder)
                .await
                .unwrap(),
            Some(true),
            "our builder can receive fees (onboarded)"
        );
        let metadata = crate::runtime::testing::metadata();
        let store = crate::executor::store_from_json(
            &std::fs::read("data/exchange/snapshot.json").unwrap(),
        )
        .unwrap();
        let shadow = ChainShadow::new(metadata, store, builder);
        let trader: Pubkey = std::env::var("PAO_SAMPLE_TRADER")
            .unwrap_or_else(|_| crate::runtime::DEMO_TRADER.into())
            .parse()
            .unwrap();
        let who = shadow.trader(trader).await.unwrap();
        let (symbol, lots) = who
            .positions
            .iter()
            .next()
            .map(|(s, l)| (s.clone(), *l))
            .expect("the sample trader has a position");
        let mark = LiveMarks::default()
            .latest(std::slice::from_ref(&symbol))
            .await[&symbol];
        let calc = metadata.get_market_calculator(&symbol).unwrap();
        let close = Tx::Close {
            symbol: symbol.clone(),
            side: if lots > 0 {
                PositionSide::Long
            } else {
                PositionSide::Short
            },
            base_lots: 1,
            mark: calc.price_to_ticks(mark).unwrap().as_inner(),
            client_order_id: 1,
        };
        let sim = shadow.simulate(&who, &close).await;
        println!("{trader} {symbol} {lots} lots, mark {mark}: {sim:?}");
        assert!(sim.ok, "{sim:?}");
        assert_eq!(sim.fill.map(|f| f.base_lots), Some(1), "{sim:?}");
        assert!(sim.live.is_none());
    }

    fn recorded(name: &str) -> Vec<u8> {
        use base64::Engine as _;
        let root = crate::runtime::testing::ROOT;
        let text = std::fs::read_to_string(format!("{root}/data/accounts/{name}.b64")).unwrap();
        base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .unwrap()
    }

    fn recorded_shadow() -> ChainShadow {
        let root = crate::runtime::testing::ROOT;
        let store = crate::executor::store_from_json(
            &std::fs::read(format!("{root}/data/exchange/snapshot.json")).unwrap(),
        )
        .unwrap();
        ChainShadow::new(
            crate::runtime::testing::metadata(),
            store,
            crate::executor::our_builder(),
        )
    }

    fn every_kind(side: PositionSide, lots: u64) -> Vec<Tx> {
        let symbol = "SOL".to_string();
        let (stop, take_profit) = match side {
            PositionSide::Long => (4_200, 7_800),
            PositionSide::Short => (7_800, 4_200),
        };
        vec![
            Tx::PlaceStop {
                symbol: symbol.clone(),
                side,
                trigger: stop,
                replace: None,
            },
            Tx::PlaceBracket {
                symbol: symbol.clone(),
                side,
                stop,
                take_profit,
                replace: None,
            },
            Tx::PlaceTakeProfits {
                symbol: symbol.clone(),
                side,
                legs: vec![(take_profit, lots)],
                cancel: Vec::new(),
            },
            Tx::Close {
                symbol,
                side,
                base_lots: lots,
                mark: 6_000,
                client_order_id: 1,
            },
        ]
    }

    /// 27M9Ac (recorded 9 Dec, after Temi opened a 16-lot SOL short and delegated to the
    /// Privy wallet) is our builder's own trader account and has never held a stop. Every
    /// live transaction failed simulation: Phoenix found no conditional-orders account
    /// (InvalidAccountData), and the close's builder fee was a transfer from the account to
    /// itself (Custom 263, AccountDuplicate).
    #[tokio::test]
    async fn the_builders_own_account_without_stops_creates_the_account_and_pays_no_fee() {
        use crate::privy::{
            CREATE_CONDITIONAL_ORDERS_ACCOUNT, PROXY_INSTRUCTION_WITH_FEE_OVERRIDE,
            ZERO_FEE_OVERRIDE,
        };
        use crate::register::{FLIGHT, PHOENIX};
        let shadow = recorded_shadow();
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let wallet: Pubkey = "DfpXHBRdaejDj1ybZGwujFuAbpZ2EYA1KUP4gJ8qhuHP"
            .parse()
            .unwrap();
        let co: Pubkey = "5KsPPCseWHXJTWCgN1B7pAAYThSfvkGfe2ihvkedS8aS"
            .parse()
            .unwrap();
        let who = shadow
            .trader_info(trader, &recorded("trader-27M9Ac"), None)
            .unwrap();
        assert_eq!(who.signer, wallet);
        assert_eq!(who.positions, BTreeMap::from([("SOL".to_string(), -16)]));
        assert!(!who.conditional_orders);

        let txs = every_kind(PositionSide::Short, 16);
        for tx in &txs[..3] {
            let ixs = shadow.instructions(&who, tx).await.unwrap();
            let create = &ixs[0];
            assert_eq!(create.program_id, PHOENIX, "{tx:?}");
            assert_eq!(
                create.data,
                [&CREATE_CONDITIONAL_ORDERS_ACCOUNT[..], &[8]].concat()
            );
            assert_eq!(create.accounts[3].pubkey, wallet, "payer");
            assert_eq!(create.accounts[6].pubkey, co, "conditional orders");
            assert_eq!(ixs[1].program_id, FLIGHT);
        }
        let close = shadow.instructions(&who, &txs[3]).await.unwrap();
        assert_eq!(close.len(), 1);
        assert_eq!(close[0].data[..8], PROXY_INSTRUCTION_WITH_FEE_OVERRIDE);
        assert_eq!(close[0].data[8..17], ZERO_FEE_OVERRIDE);

        for tx in &txs {
            let ixs = shadow.instructions(&who, tx).await.unwrap();
            let bytes = crate::landing::wire(&crate::live::live_transaction(
                &ixs,
                wallet,
                solana_message::Hash::new_from_array([9; 32]),
            ));
            crate::live::market_orders(&bytes).unwrap_or_else(|e| panic!("{tx:?}: {e}"));
        }
    }

    /// Every conditional order Ratchet builds for 27M9Ac's 16-lot short decodes from the
    /// bytes and passes the checks: on SOL, buying back, sized in lots at the position (a
    /// percent would let a stop fill past the cap once the position grows).
    #[tokio::test]
    async fn every_conditional_order_ratchet_builds_passes_the_byte_checks() {
        let shadow = recorded_shadow();
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let who = shadow
            .trader_info(trader, &recorded("trader-27M9Ac"), None)
            .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), Some("1000000"))
            .unwrap()
            .unwrap();
        for tx in &every_kind(PositionSide::Short, 16)[..3] {
            let ixs = shadow.instructions(&who, tx).await.unwrap();
            let bytes = crate::landing::wire(&crate::live::live_transaction(
                &ixs,
                who.signer,
                solana_message::Hash::new_from_array([9; 32]),
            ));
            let orders = crate::live::conditional_orders(&bytes).unwrap();
            assert_eq!(orders.len(), 1, "{tx:?}");
            assert_eq!(orders[0].base_lots, Some(16), "{tx:?}");
            assert_eq!(orders[0].percent, None, "{tx:?}");
            let check = crate::live::Check {
                trader,
                symbol: "SOL".into(),
                side: PositionSide::Short,
                before: -16,
                after: Some(-16),
                close_lots: None,
                market_orders: Vec::new(),
                asset_id: shadow.metadata.get_market("SOL").unwrap().asset_id,
                mark: Some(crate::live::ChainMark {
                    ticks: 6_000,
                    set_at: 1,
                    read_at: 1,
                }),
                conditional_orders: orders,
                cancels: Vec::new(),
                resting_after: Some(Vec::new()),
                notional_bound_usdc: 1.0,
                simulated_fill_usdc: 0.0,
            };
            assert_eq!(crate::live::check_limits(&config, &check), Ok(()), "{tx:?}");
        }
    }

    /// A JSON-RPC stand-in: accounts by address, and a `simulateTransaction` that refuses
    /// `CreateConditionalOrdersAccount` once the trader's conditional-orders account exists,
    /// as Phoenix does. Every simulated transaction is kept.
    #[derive(Default)]
    struct FakeChain {
        accounts: std::collections::HashMap<String, Vec<u8>>,
        co: String,
        simulated: Vec<Vec<u8>>,
        /// When set, a simulation whose fee payer isn't one of these fails with
        /// `InvalidAccountForFee`, as Solana's does for a payer with no lamports.
        funded: Option<Vec<String>>,
        /// Simulations answer 503, as an overloaded RPC does.
        simulations_down: bool,
        /// Reads of Phoenix's perp asset map (the mark on chain) answer 503.
        marks_down: bool,
    }

    /// The first account key of a wire transaction's message: its fee payer.
    fn fee_payer_of(tx: &[u8]) -> String {
        let compact = |b: &[u8]| -> (usize, usize) {
            let (mut n, mut i) = (0usize, 0usize);
            loop {
                n |= usize::from(b[i] & 0x7f) << (7 * i);
                i += 1;
                if b[i - 1] & 0x80 == 0 {
                    return (n, i);
                }
            }
        };
        let (sigs, len) = compact(tx);
        let mut m = &tx[len + 64 * sigs..];
        if m[0] & 0x80 != 0 {
            m = &m[1..];
        }
        let (_, len) = compact(&m[3..]);
        let key: [u8; 32] = m[3 + len..3 + len + 32].try_into().unwrap();
        Pubkey::new_from_array(key).to_string()
    }

    type Chain = Arc<std::sync::Mutex<FakeChain>>;

    async fn rpc_call(
        axum::extract::State(chain): axum::extract::State<Chain>,
        axum::Json(req): axum::Json<serde_json::Value>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse as _;
        use base64::Engine as _;
        use serde_json::json;
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut c = chain.lock().unwrap();
        if c.simulations_down && req["method"] == "simulateTransaction" {
            return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "overloaded").into_response();
        }
        if c.marks_down
            && req["method"] == "getAccountInfo"
            && req["params"][0] == crate::runtime::testing::metadata().keys().perp_asset_map
        {
            return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "overloaded").into_response();
        }
        let params = &req["params"];
        let value = match req["method"].as_str().unwrap() {
            "getAccountInfo" => json!(c.accounts.get(params[0].as_str().unwrap()).map(|d| json!({
                "data": [b64.encode(d), "base64"],
                "lamports": 1,
            }))),
            "simulateTransaction" => {
                let tx = b64.decode(params[0].as_str().unwrap()).unwrap();
                let creates = crate::register::decode(&tx)
                    .unwrap()
                    .instructions
                    .iter()
                    .any(|(program, data)| {
                        *program == crate::register::PHOENIX
                            && data[..8] == crate::privy::CREATE_CONDITIONAL_ORDERS_ACCOUNT
                    });
                let payer = fee_payer_of(&tx);
                let err = if c.funded.as_ref().is_some_and(|f| !f.contains(&payer)) {
                    Some(json!("InvalidAccountForFee"))
                } else {
                    (creates && c.accounts.contains_key(&c.co))
                        .then(|| json!({"InstructionError": [1, "AccountAlreadyInitialized"]}))
                };
                c.simulated.push(tx);
                json!({"err": err, "logs": [], "accounts": null, "unitsConsumed": 1000})
            }
            m => panic!("unexpected {m}"),
        };
        axum::Json(
            json!({"jsonrpc": "2.0", "id": 1, "result": {"context": {"slot": 1}, "value": value}}),
        )
        .into_response()
    }

    /// The RPC answers 503 to the shadow simulation before a live send: nothing is sent, and
    /// the outcome blames the network, so the order tries again instead of stopping.
    #[tokio::test]
    async fn a_shadow_simulation_the_rpc_failed_is_the_networks_fault() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [(trader.to_string(), recorded("trader-27M9Ac"))].into(),
            co: get_conditional_orders_address(&trader).unwrap().to_string(),
            simulations_down: true,
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain).await)
            .with_live(Some((config, Arc::new(privy))), None);
        let armed = shadow.trader(trader).await.unwrap();
        let stop = Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 7_800,
            replace: None,
        };
        let out = shadow.execute(&armed, &stop).await.live.unwrap();
        assert_eq!(
            (out.refused.as_deref(), out.retry, out.signature),
            (
                Some("the shadow simulation couldn't reach the RPC: 503 from the RPC"),
                true,
                None
            )
        );
    }

    async fn fake_chain(chain: Chain) -> SolanaRpc {
        let app = axum::Router::new()
            .route("/", axum::routing::post(rpc_call))
            .with_state(chain);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        SolanaRpc::new(url)
    }

    /// Armed while 27M9Ac had no conditional-orders account; then a stop placed in Phoenix's
    /// UI created it. The live send must not build from the cached read: its create would
    /// fail (AccountAlreadyInitialized) and the send would be refused.
    #[tokio::test]
    async fn a_live_send_reads_the_trader_again_before_it_builds() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [(trader.to_string(), recorded("trader-27M9Ac"))].into(),
            co: co.clone(),
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);

        let armed = shadow.trader(trader).await.unwrap();
        assert!(!armed.conditional_orders);
        chain
            .lock()
            .unwrap()
            .accounts
            .insert(co, recorded("co-4jFc9m"));

        let stop = Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 7_800,
            replace: None,
        };
        let r = shadow.execute(&armed, &stop).await;
        // Past the shadow simulation, refused only for want of a Privy wallet in this test.
        assert_eq!(
            r.live.and_then(|o| o.refused).as_deref(),
            Some("no Privy wallet for 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh")
        );
        let simulated = chain.lock().unwrap().simulated.clone();
        assert_eq!(simulated.len(), 1);
        assert_eq!(
            crate::register::decode(&simulated[0])
                .unwrap()
                .instructions
                .len(),
            2,
            "compute limit and the Flight placement, no create"
        );
    }

    /// The trader account's owner holds no SOL (on Fly, Temi's is the app key, not on chain):
    /// a live trader's simulations pay from its Privy wallet, as the live send does, so the
    /// shadow simulation doesn't fail with InvalidAccountForFee before live mode can send.
    #[tokio::test]
    async fn a_live_traders_simulations_pay_from_its_privy_wallet() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let signer = recorded_shadow()
            .trader_info(trader, &recorded("trader-27M9Ac"), None)
            .unwrap()
            .signer;
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [(trader.to_string(), recorded("trader-27M9Ac"))].into(),
            co,
            funded: Some(vec![signer.to_string()]),
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);

        let armed = shadow.trader(trader).await.unwrap();
        assert_eq!(armed.fee_payer, signer);
        let stop = Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 7_800,
            replace: None,
        };
        let r = shadow.execute(&armed, &stop).await;
        // Past the shadow simulation, refused only for want of a Privy wallet in this test.
        assert_eq!(
            r.live.and_then(|o| o.refused).as_deref(),
            Some("no Privy wallet for 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh")
        );
        let simulated = chain.lock().unwrap().simulated.clone();
        assert_eq!(simulated.len(), 1);
        assert_eq!(fee_payer_of(&simulated[0]), signer.to_string());
        // Shadow mode is unchanged: another trader still pays from its owner.
        let shadow_only = recorded_shadow();
        let other = shadow_only
            .trader_info(trader, &recorded("trader-27M9Ac"), None)
            .unwrap();
        assert_ne!(other.fee_payer, signer);
    }

    /// A stop is simulated for live mode only with the mark read on chain. A read the RPC
    /// couldn't serve is the network's (`rpc::transient`); one it served that has no mark is
    /// the mark's (`live::waits_on_mark`). Either way the order tries again, whether it failed
    /// before arming or right before signing. A close doesn't read the mark.
    #[tokio::test]
    async fn a_stop_needs_the_mark_on_chain_and_a_close_does_not() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [(trader.to_string(), recorded("trader-27M9Ac"))].into(),
            co,
            ..FakeChain::default()
        }));
        let rpc = fake_chain(chain.clone()).await;
        let shadow = recorded_shadow();
        let who = shadow
            .trader_info(trader, &recorded("trader-27M9Ac"), None)
            .unwrap();
        let bytes = |ixs: &[Instruction]| {
            crate::landing::wire(&crate::live::live_transaction(
                ixs,
                who.signer,
                solana_message::Hash::new_from_array([9; 32]),
            ))
        };
        let stop = Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 7_800,
            replace: None,
        };
        let stop = bytes(&shadow.instructions(&who, &stop).await.unwrap());
        let e = simulate_live(
            &rpc,
            shadow.metadata,
            shadow.builder_account,
            &stop,
            trader,
            "SOL",
        )
        .await
        .unwrap_err();
        assert_eq!(
            format!("{e:#}"),
            "held back by the mark on chain: couldn't read the SOL mark on chain: no perp asset map"
        );
        // Not the network's, but the order still waits for a mark it can read.
        assert!(!crate::rpc::transient(&e));
        assert!(crate::live::outcome(Err(e)).retry);
        chain.lock().unwrap().marks_down = true;
        let e = simulate_live(
            &rpc,
            shadow.metadata,
            shadow.builder_account,
            &stop,
            trader,
            "SOL",
        )
        .await
        .unwrap_err();
        assert_eq!(
            format!("{e:#}"),
            "couldn't read the SOL mark on chain: 503 from the RPC"
        );
        assert!(crate::rpc::transient(&e));
        let close = Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            base_lots: 1,
            mark: 6_000,
            client_order_id: 1,
        };
        let close = bytes(&shadow.instructions(&who, &close).await.unwrap());
        let sim = simulate_live(
            &rpc,
            shadow.metadata,
            shadow.builder_account,
            &close,
            trader,
            "SOL",
        )
        .await
        .unwrap();
        assert_eq!(sim.mark, None);
        assert_eq!(chain.lock().unwrap().simulated.len(), 3);
    }

    /// The index a ratchet would cancel isn't one of the position's stops on chain now (here
    /// the account holds only another position's orders): the live send places without it.
    #[tokio::test]
    async fn a_live_ratchet_cancels_only_a_stop_the_position_still_has() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [
                (trader.to_string(), recorded("trader-27M9Ac")),
                (co.clone(), recorded("co-4jFc9m")),
            ]
            .into(),
            co,
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);
        let armed = shadow.trader(trader).await.unwrap();
        assert_eq!(armed.stops.get("SOL"), None);
        let ratchet = Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 7_800,
            replace: Some(1),
        };
        shadow.execute(&armed, &ratchet).await;
        let simulated = chain.lock().unwrap().simulated.clone();
        let programs: Vec<Pubkey> = crate::register::decode(&simulated[0])
            .unwrap()
            .instructions
            .iter()
            .map(|(p, _)| *p)
            .collect();
        assert_eq!(
            programs,
            vec![crate::register::COMPUTE_BUDGET, crate::register::FLIGHT],
            "no Phoenix cancel"
        );
    }

    /// A backstop sized its close from a read that showed 20 lots; the chain now holds 16
    /// (the keeper filled part). The close is refused in the same moment it would be built.
    #[tokio::test]
    async fn a_live_close_sized_from_a_bigger_position_than_the_chain_has_is_refused() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [(trader.to_string(), recorded("trader-27M9Ac"))].into(),
            co,
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);
        let mut cached = shadow.trader(trader).await.unwrap();
        let close = Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            base_lots: 4,
            mark: 6_000,
            client_order_id: 1,
        };
        let same = shadow.execute(&cached, &close).await;
        assert_eq!(
            same.live.and_then(|o| o.refused).as_deref(),
            Some("no Privy wallet for 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh")
        );
        cached.positions.insert("SOL".into(), -20);
        let stale = shadow.execute(&cached, &close).await;
        assert_eq!(
            stale.live.and_then(|o| o.refused).as_deref(),
            Some(
                "the SOL position is 16 lots on chain, not the 20 this close was sized from: \
                 something else reduced it first; not closing from the older read"
            )
        );
    }

    fn holding(lots: i64, stops: &[(u8, u64)]) -> TraderInfo {
        TraderInfo {
            trader: Pubkey::new_from_array([1; 32]),
            signer: Pubkey::new_from_array([2; 32]),
            fee_payer: Pubkey::new_from_array([2; 32]),
            subaccount_index: 0,
            positions: BTreeMap::from([("SOL".to_string(), lots)]),
            stops: BTreeMap::from([("SOL".to_string(), stops.to_vec())]),
            take_profits: BTreeMap::new(),
            resting: BTreeMap::new(),
            entries: BTreeMap::new(),
            sequences: BTreeMap::new(),
            conditional_orders: true,
        }
    }

    fn close_of(base_lots: u64, mark: u64) -> Tx {
        Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            base_lots,
            mark,
            client_order_id: 1,
        }
    }

    fn lots_of(tx: &Tx) -> u64 {
        match tx {
            Tx::Close { base_lots, .. } => *base_lots,
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_close_of_the_whole_position_closes_what_the_chain_has_left_and_no_more() {
        let cached = holding(20, &[]);
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &holding(20, &[])),
            Ok(close_of(20, 6_000))
        );
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &holding(12, &[])),
            Ok(close_of(12, 6_000))
        );
        // The trader added since: still no more than the close asked for.
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &holding(30, &[])),
            Ok(close_of(20, 6_000))
        );
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &holding(0, &[])),
            Err(
                "the SOL position is flat on chain, not the 20 lots this close was sized from: \
                 something else closed it first; nothing left to close"
                    .into()
            )
        );
        // A short is someone else's: nothing of the long is left.
        assert!(fit_close(&close_of(20, 6_000), &cached, &holding(-5, &[])).is_err());
        // A partial close sized from the bigger read is refused, not shrunk.
        assert_eq!(
            fit_close(&close_of(5, 6_000), &cached, &holding(12, &[])),
            Err(
                "the SOL position is 12 lots on chain, not the 20 this close was sized from: \
                 something else reduced it first; not closing from the older read"
                    .into()
            )
        );
    }

    #[test]
    fn only_a_close_of_the_whole_position_cancels_and_only_the_stops_its_mark_reached() {
        let who = holding(20, &[(1, 5_000), (3, 4_000)]);
        assert_eq!(crossed_stops(&close_of(20, 5_000), &who), vec![1]);
        assert_eq!(crossed_stops(&close_of(20, 3_900), &who), vec![1, 3]);
        assert_eq!(crossed_stops(&close_of(20, 5_001), &who), Vec::<u8>::new());
        assert_eq!(crossed_stops(&close_of(19, 3_900), &who), Vec::<u8>::new());
        let short = Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            base_lots: 20,
            mark: 7_000,
            client_order_id: 1,
        };
        let who = holding(-20, &[(2, 7_000), (4, 7_500)]);
        assert_eq!(crossed_stops(&short, &who), vec![2]);
    }

    #[test]
    fn a_close_that_wont_fill_in_full_keeps_the_stops_it_would_cancel() {
        let who = holding(20, &[(1, 5_000), (3, 4_000)]);
        let filled = |base_lots| SimResult {
            ok: true,
            fill: Some(FillLots {
                base_lots,
                ..FillLots::default()
            }),
            ..SimResult::default()
        };
        let close = close_of(20, 4_500);
        assert_eq!(
            keeping_stops_on_a_short_fill(&close, &who, &filled(20)),
            None
        );
        let kept = keeping_stops_on_a_short_fill(&close, &who, &filled(19)).unwrap();
        assert_eq!(kept.stops["SOL"], vec![(3, 4_000)]);
        assert_eq!(crossed_stops(&close, &kept), Vec::<u8>::new());
        assert!(keeping_stops_on_a_short_fill(&close, &who, &SimResult::default()).is_some());
        // Nothing to cancel: nothing to keep.
        assert_eq!(
            keeping_stops_on_a_short_fill(&close_of(19, 4_500), &who, &filled(0)),
            None
        );
    }

    /// 4jFc9m's whole close at its stop's trigger, live, where the shadow simulation fills
    /// nothing (the fake chain reports no fill): it is simulated again without the cancel, and
    /// that is what goes on to be sent.
    #[tokio::test]
    async fn a_live_close_that_wont_fill_in_full_doesnt_cancel_the_stop() {
        use crate::register::PHOENIX;
        let trader: Pubkey = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [
                (trader.to_string(), recorded("trader-4jFc9m")),
                (co.clone(), recorded("co-4jFc9m")),
            ]
            .into(),
            co,
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);
        let cached = shadow.trader(trader).await.unwrap();
        let lots = cached.positions["SOL"];
        let (_, trigger) = cached.stops["SOL"][0];
        let close = close_of(lots.unsigned_abs(), trigger);
        let r = shadow.execute(&cached, &close).await;
        assert_eq!(
            r.live.and_then(|o| o.refused).as_deref(),
            Some("no Privy wallet for 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF")
        );
        let cancels = |tx: &Vec<u8>| {
            crate::register::decode(tx)
                .unwrap()
                .instructions
                .iter()
                .filter(|(p, _)| *p == PHOENIX)
                .count()
        };
        let simulated = chain.lock().unwrap().simulated.clone();
        assert_eq!(
            simulated.iter().map(cancels).collect::<Vec<_>>(),
            vec![1, 0]
        );
    }

    /// 4jFc9m's half close at its stop's trigger, live: refused before anything is simulated,
    /// since Phoenix's keeper may be filling the crossed stop.
    #[tokio::test]
    async fn a_live_partial_close_beside_a_crossed_stop_is_refused() {
        let trader: Pubkey = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [
                (trader.to_string(), recorded("trader-4jFc9m")),
                (co.clone(), recorded("co-4jFc9m")),
            ]
            .into(),
            co,
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);
        let cached = shadow.trader(trader).await.unwrap();
        let lots = cached.positions["SOL"].unsigned_abs();
        let side = if cached.positions["SOL"] > 0 {
            PositionSide::Long
        } else {
            PositionSide::Short
        };
        let (_, trigger) = cached.stops["SOL"][0];
        let half = Tx::Close {
            symbol: "SOL".into(),
            side,
            base_lots: lots / 2,
            mark: trigger,
            client_order_id: 1,
        };
        let r = shadow.execute(&cached, &half).await;
        let refused = r.live.and_then(|o| o.refused).unwrap_or_default();
        assert!(
            refused.starts_with(&format!(
                "the SOL position's stop at {trigger} ticks is crossed at the mark {trigger}"
            )),
            "{refused}"
        );
        assert!(chain.lock().unwrap().simulated.is_empty());
    }

    /// The position sequence number comes from the trader account's bytes. 4jFc9m's SOL
    /// position (recorded 8 Dec) is at 39: Phoenix keeps it across positions that went flat.
    #[test]
    fn a_traders_position_sequence_is_read_from_its_account() {
        let shadow = recorded_shadow();
        let trader: Pubkey = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"
            .parse()
            .unwrap();
        let who = shadow
            .trader_info(trader, &recorded("trader-4jFc9m"), None)
            .unwrap();
        assert_eq!(who.sequences, BTreeMap::from([("SOL".to_string(), 39)]));
    }

    /// Phoenix as the keeper race sees it: a long, the trader's native stop on it (sized at the
    /// whole position), Phoenix's keeper firing that stop, and Ratchet's close transaction
    /// landing. Reduce-only as simulated on mainnet: a fill takes at most what is open, and a
    /// close on a flat position is refused (`OrderReduceOnlyIncreaseExposure`). A cancel of a
    /// stop that is gone does nothing, as simulated on mainnet
    /// (`mainnet_a_backstop_close_cancels_its_crossed_stop_and_closes`). A position that goes
    /// through zero moves its sequence number on, as Phoenix's SDK mirrors it.
    struct Phoenix {
        lots: i64,
        stop: Option<(u8, u64)>,
        sequence: u8,
    }

    impl Phoenix {
        fn new(lots: i64, stop: Option<(u8, u64)>) -> Self {
            Self {
                lots,
                stop,
                sequence: 0,
            }
        }

        fn read(&self) -> TraderInfo {
            let mut who = holding(self.lots, &self.stop.into_iter().collect::<Vec<_>>());
            who.sequences.insert("SOL".into(), self.sequence);
            who
        }

        /// The keeper fires the stop if it is still there, filling at most `liquidity`.
        fn keeper(&mut self, liquidity: u64) -> u64 {
            if self.stop.take().is_none() {
                return 0;
            }
            self.fill(liquidity)
        }

        /// A reduce-only fill of at most `liquidity` lots of the long.
        fn fill(&mut self, liquidity: u64) -> u64 {
            let fill = self.lots.max(0).unsigned_abs().min(liquidity);
            self.lots -= fill as i64;
            if fill > 0 && self.lots == 0 {
                self.sequence = self.sequence.wrapping_add(1);
            }
            fill
        }

        /// The trader opens `lots` more of a long.
        fn open(&mut self, lots: i64) {
            self.lots += lots;
        }

        fn land(&mut self, cancels: &[u8], base_lots: u64) -> Result<u64, &'static str> {
            if self.lots <= 0 {
                return Err("OrderReduceOnlyIncreaseExposure");
            }
            if self.stop.is_some_and(|(i, _)| cancels.contains(&i)) {
                self.stop = None;
            }
            Ok(self.fill(base_lots))
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum KeeperLands {
        Never,
        /// Before the runtime's read the backstop sizes its close from.
        BeforeTheRead,
        /// After that read, before the live send reads the chain again.
        BeforeTheFreshRead,
        /// As `BeforeTheFreshRead`, and the trader opens a new 7-lot long right after.
        BeforeTheFreshReadThenReopened,
        /// After the fresh read, before the close lands: its transaction is already built.
        BeforeTheClose,
        /// After the close landed, once the trader has opened a new long.
        AfterTheClose,
    }

    /// One crossing: the backstop's read, the live send's fresh read and its transaction, with
    /// the keeper filling `keeper_fills` (all 20 lots, or part for want of liquidity) at
    /// `when`. Returns the lots the keeper and the close filled, and the position after.
    fn race(when: KeeperLands, keeper_fills: u64) -> (u64, Option<u64>, i64) {
        use crate::trailing::{Backstop, Step};
        let (stop, mark) = (5_000, 4_990);
        let mut chain = Phoenix::new(20, Some((1, stop)));
        let mut keeper = 0;
        let mut backstop = Backstop::new(PositionSide::Long, 100, 20);
        if when == KeeperLands::BeforeTheRead {
            keeper += chain.keeper(keeper_fills);
        }
        let cached = chain.read();
        let base_lots = match backstop.on_position(120, cached.positions["SOL"]) {
            Some(Step::Backstop { base_lots, .. }) => base_lots,
            Some(Step::Closed { .. }) => return (keeper, None, chain.lots),
            other => panic!("{other:?}"),
        };
        if when == KeeperLands::BeforeTheFreshRead {
            keeper += chain.keeper(keeper_fills);
        }
        if when == KeeperLands::BeforeTheFreshReadThenReopened {
            keeper += chain.keeper(keeper_fills);
            chain.open(7);
        }
        let fresh = chain.read();
        let Ok(tx) = fit_close(&close_of(base_lots, mark), &cached, &fresh) else {
            return (keeper, None, chain.lots);
        };
        assert!(lots_of(&tx) <= fresh.positions["SOL"].unsigned_abs());
        let cancels = crossed_stops(&tx, &fresh);
        if when == KeeperLands::BeforeTheClose {
            keeper += chain.keeper(keeper_fills);
        }
        let closed = chain.land(&cancels, lots_of(&tx)).ok();
        if when == KeeperLands::AfterTheClose {
            chain.open(7);
            keeper += chain.keeper(keeper_fills);
        }
        (keeper, closed, chain.lots)
    }

    /// Issues #131 and #112: wherever the keeper's fill lands against the backstop's close,
    /// full or partial, the two together close the 20 lots once, the position never flips,
    /// and once the close lands the keeper has nothing left to fire, even on a long the trader
    /// opens after. A long the trader opens after the keeper closed the old one, before the
    /// send reads the chain again, isn't closed: it is another position.
    #[test]
    fn the_backstop_and_the_keeper_never_close_the_position_twice() {
        use KeeperLands::*;
        let cases = [
            (Never, 20, (0, Some(20), 0)),
            (BeforeTheRead, 20, (20, None, 0)),
            (BeforeTheRead, 8, (8, Some(12), 0)),
            (BeforeTheFreshRead, 20, (20, None, 0)),
            (BeforeTheFreshRead, 8, (8, Some(12), 0)),
            (BeforeTheFreshReadThenReopened, 20, (20, None, 7)),
            (BeforeTheClose, 20, (20, None, 0)),
            (BeforeTheClose, 8, (8, Some(12), 0)),
            (AfterTheClose, 20, (0, Some(20), 7)),
            (AfterTheClose, 8, (0, Some(20), 7)),
        ];
        for (when, fills, want) in cases {
            assert_eq!(
                race(when, fills),
                want,
                "{when:?}, the keeper fills {fills}"
            );
        }
    }

    /// A partial close of half the position (a cross, a trim, a guard, a time exit) sized from
    /// the runtime's read at `mark`, with the keeper filling `keeper_fills` of the stop at 5000
    /// at `when`. Returns the lots the keeper and the close filled, and the position after.
    fn partial_race(when: KeeperLands, keeper_fills: u64, mark: u64) -> (u64, Option<u64>, i64) {
        use KeeperLands::*;
        let mut chain = Phoenix::new(20, Some((1, 5_000)));
        let mut keeper = 0;
        if when == BeforeTheRead {
            keeper += chain.keeper(keeper_fills);
        }
        let cached = chain.read();
        let share = cached.positions["SOL"].unsigned_abs() / 2;
        if when == BeforeTheFreshRead {
            keeper += chain.keeper(keeper_fills);
        }
        let fresh = chain.read();
        let sent = fit_close(&close_of(share, mark), &cached, &fresh)
            .and_then(|tx| clear_of_the_keeper(&tx, &fresh).map(|()| tx));
        if when == BeforeTheClose {
            keeper += chain.keeper(keeper_fills);
        }
        let closed = sent
            .ok()
            .and_then(|tx| chain.land(&crossed_stops(&tx, &fresh), lots_of(&tx)).ok());
        if when == AfterTheClose {
            keeper += chain.keeper(keeper_fills);
        }
        (keeper, closed, chain.lots)
    }

    /// A partial close and the keeper never both take their share of the same position: while
    /// the stop is crossed the close waits for the keeper (it is refused), and once the keeper
    /// has filled, the close is sized from what is left. Unrefused, the keeper's 8 lots
    /// landing between the send's read and its close would leave 2 lots, not 6 or 12.
    #[test]
    fn a_partial_close_and_the_keeper_never_both_take_their_share() {
        use KeeperLands::*;
        let crossed = 4_990;
        let cases = [
            (Never, 20, crossed, (0, None, 20)),
            (BeforeTheRead, 20, crossed, (20, None, 0)),
            (BeforeTheRead, 8, crossed, (8, Some(6), 6)),
            (BeforeTheFreshRead, 8, crossed, (8, None, 12)),
            (BeforeTheClose, 20, crossed, (20, None, 0)),
            (BeforeTheClose, 8, crossed, (8, None, 12)),
            (AfterTheClose, 8, crossed, (8, None, 12)),
            // The mark hasn't reached the stop: the keeper has nothing to fire.
            (Never, 20, 5_010, (0, Some(10), 10)),
        ];
        for (when, fills, mark, want) in cases {
            assert_eq!(
                partial_race(when, fills, mark),
                want,
                "{when:?}, the keeper fills {fills}, mark {mark}"
            );
        }
    }

    /// The backstop's whole close at the crossed stop: the shadow simulation finds `shadow`
    /// lots of liquidity, the final simulation before signing (`SimulateFirst`, through
    /// `check_limits`) and the landing `signing`. The keeper then fires whatever stop is left,
    /// with all the liquidity it needs. Returns what the close and the keeper filled, and the
    /// position after.
    fn short_fill_race(shadow: u64, signing: u64) -> (Option<u64>, u64, i64) {
        let mut chain = Phoenix::new(20, Some((1, 5_000)));
        let fresh = chain.read();
        let tx = close_of(20, 4_990);
        let shadow_sim = SimResult {
            ok: true,
            fill: Some(FillLots {
                base_lots: shadow.min(20),
                ..FillLots::default()
            }),
            ..SimResult::default()
        };
        let who = keeping_stops_on_a_short_fill(&tx, &fresh, &shadow_sim).unwrap_or(fresh);
        let cancels = crossed_stops(&tx, &who);
        let config = LiveConfig::from_vars(None, Some(&who.trader.to_string()), None)
            .unwrap()
            .unwrap();
        let at_signing = crate::live::Check {
            trader: who.trader,
            symbol: "SOL".into(),
            side: PositionSide::Long,
            before: 20,
            after: Some(20 - signing.min(20) as i64),
            close_lots: Some(20),
            market_orders: vec![crate::live::MarketOrder {
                side: Side::Ask,
                base_lots: 20,
                immediate_or_cancel: true,
                reduce_only: true,
            }],
            asset_id: 2,
            mark: None,
            conditional_orders: Vec::new(),
            cancels: cancels.clone(),
            resting_after: None,
            notional_bound_usdc: 1.0,
            simulated_fill_usdc: 1.0,
        };
        let closed = crate::live::check_limits(&config, &at_signing)
            .ok()
            .and_then(|()| chain.land(&cancels, signing.min(20)).ok());
        let keeper = chain.keeper(u64::MAX);
        (closed, keeper, chain.lots)
    }

    /// A close that cancels the stop fills it all or isn't signed: the book thinning to 12
    /// lots between the shadow simulation and signing would otherwise leave 8 lots open with
    /// no stop (`(Some(12), 0, 8)`). Not signed, the stop stays and the keeper closes them.
    #[test]
    fn a_close_that_cancels_the_stop_never_leaves_lots_without_it() {
        assert_eq!(short_fill_race(20, 20), (Some(20), 0, 0));
        assert_eq!(short_fill_race(20, 12), (None, 20, 0));
        assert_eq!(short_fill_race(12, 12), (Some(12), 8, 0));
    }

    /// A scale-out level's chunk of 5 lots, its leg on chain, at the backstop: the leg is
    /// cancelled in a transaction of its own (`cancel_lands` decides whether that lands before
    /// or after the keeper's fill), the position read after, and the chunk closed for what
    /// the read says is still owed. Returns the lots the keeper and the close filled, and the
    /// position after. The leg is the model's stop slot: it fires once, and a cancel of it
    /// once gone does nothing.
    fn scale_out_race(keeper_first: bool, keeper_fills: u64) -> (u64, Option<u64>, i64) {
        let mut chain = Phoenix::new(20, Some((2, 6_200)));
        let sized_from = 20;
        let mut keeper = 0;
        let mut cached = chain.read();
        cached.stops.clear();
        cached
            .take_profits
            .insert("SOL".into(), vec![(2, 6_200, Some(5))]);
        // The chunk close beside its crossed leg is refused: the cancel goes first.
        assert!(clear_of_the_keeper(&close_of(5, 6_210), &cached).is_err());
        if keeper_first {
            keeper += chain.keeper(keeper_fills);
        }
        chain.stop = chain.stop.filter(|&(i, _)| i != 2);
        keeper += chain.keeper(keeper_fills);
        let mut after = chain.read();
        after.stops.clear();
        let owed = 5 - (sized_from - after.positions["SOL"]).unsigned_abs().min(5);
        if owed == 0 {
            return (keeper, None, chain.lots);
        }
        let tx = close_of(owed, 6_210);
        let closed = fit_close(&tx, &after, &after)
            .and_then(|tx| clear_of_the_keeper(&tx, &after).map(|()| tx))
            .ok()
            .and_then(|tx| chain.land(&[], lots_of(&tx)).ok());
        (keeper, closed, chain.lots)
    }

    /// The scale-out backstop and its own leg take the level's 5 lots once between them,
    /// wherever the keeper's fill lands against the cancel.
    #[test]
    fn a_scale_out_backstop_and_its_leg_take_the_chunk_once() {
        assert_eq!(scale_out_race(false, 5), (0, Some(5), 15));
        assert_eq!(scale_out_race(true, 5), (5, None, 15));
        assert_eq!(scale_out_race(true, 2), (2, Some(3), 15));
    }

    #[test]
    fn a_close_for_a_position_since_closed_and_opened_again_is_refused() {
        let mut cached = holding(20, &[]);
        cached.sequences.insert("SOL".into(), 3);
        let mut fresh = holding(7, &[]);
        fresh.sequences.insert("SOL".into(), 4);
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &fresh),
            Err(
                "the SOL position on chain isn't the one this close was sized from: it was \
                 closed and another opened since; not closing the new one"
                    .into()
            )
        );
        fresh.sequences.insert("SOL".into(), 3);
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &fresh),
            Ok(close_of(7, 6_000))
        );
        // A read without sequence numbers can't tell: sized as before.
        assert_eq!(
            fit_close(&close_of(20, 6_000), &cached, &holding(7, &[])),
            Ok(close_of(7, 6_000))
        );
    }

    #[test]
    fn a_partial_close_waits_while_a_stop_or_take_profit_leg_of_the_position_is_crossed() {
        let mut who = holding(20, &[(1, 5_000)]);
        who.take_profits
            .insert("SOL".into(), vec![(4, 6_200, Some(5))]);
        assert_eq!(
            clear_of_the_keeper(&close_of(10, 5_000), &who),
            Err(
                "the SOL position's stop at 5000 ticks is crossed at the mark 5000: Phoenix's \
                 keeper may be filling it now, and a partial close of 10 of 20 lots alongside \
                 could close more than its share; not sent"
                    .into()
            )
        );
        assert!(
            clear_of_the_keeper(&close_of(10, 6_200), &who)
                .unwrap_err()
                .starts_with("the SOL position's take-profit leg at 6200 ticks is crossed")
        );
        assert_eq!(clear_of_the_keeper(&close_of(10, 5_001), &who), Ok(()));
        assert_eq!(clear_of_the_keeper(&close_of(10, 6_199), &who), Ok(()));
        // A close of the whole position goes, and cancels the stop.
        assert_eq!(clear_of_the_keeper(&close_of(20, 5_000), &who), Ok(()));
        let short = Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            base_lots: 10,
            mark: 7_000,
            client_order_id: 1,
        };
        let mut who = holding(-20, &[(2, 7_000)]);
        assert!(clear_of_the_keeper(&short, &who).is_err());
        who.stops.clear();
        who.take_profits
            .insert("SOL".into(), vec![(3, 7_000, None)]);
        assert!(clear_of_the_keeper(&short, &who).is_err());
        who.take_profits
            .insert("SOL".into(), vec![(3, 6_999, None)]);
        assert_eq!(clear_of_the_keeper(&short, &who), Ok(()));
    }

    /// The live send builds the whole close from the fresh read: 27M9Ac holds 16 lots on chain
    /// where the runtime's read said 20, so the shadow simulation, and what would be sent,
    /// closes 16.
    #[tokio::test]
    async fn a_live_close_of_the_whole_position_closes_what_the_chain_holds_now() {
        let trader: Pubkey = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"
            .parse()
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap().to_string();
        let chain: Chain = Arc::new(std::sync::Mutex::new(FakeChain {
            accounts: [(trader.to_string(), recorded("trader-27M9Ac"))].into(),
            co,
            ..FakeChain::default()
        }));
        let privy = crate::privy::Privy::new(
            crate::privy::Config::new("app".into(), "secret".into(), "http://127.0.0.1:9".into()),
            &std::env::temp_dir().join("pao-no-privy-store"),
        )
        .unwrap();
        let config = LiveConfig::from_vars(None, Some(&trader.to_string()), None)
            .unwrap()
            .unwrap();
        let shadow = recorded_shadow()
            .with_rpc(fake_chain(chain.clone()).await)
            .with_live(Some((config, Arc::new(privy))), None);
        let mut cached = shadow.trader(trader).await.unwrap();
        cached.positions.insert("SOL".into(), -20);
        let close = Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            base_lots: 20,
            mark: 6_000,
            client_order_id: 1,
        };
        let r = shadow.execute(&cached, &close).await;
        assert_eq!(
            r.live.and_then(|o| o.refused).as_deref(),
            Some("no Privy wallet for 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh")
        );
        let simulated = chain.lock().unwrap().simulated.clone();
        assert_eq!(simulated.len(), 1);
        let orders = crate::live::market_orders(&simulated[0]).unwrap();
        assert_eq!(
            orders.iter().map(|o| o.base_lots).collect::<Vec<_>>(),
            vec![16]
        );
    }

    /// 4jFc9m's stop (recorded 8 Dec) is index 1: a close of the whole position at or under
    /// its trigger cancels it first, in the same transaction; one above it, or of part of the
    /// position, doesn't.
    #[tokio::test]
    async fn a_close_of_the_whole_position_cancels_its_crossed_stop_in_the_same_transaction() {
        use crate::register::{FLIGHT, PHOENIX};
        let shadow = recorded_shadow();
        let trader: Pubkey = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"
            .parse()
            .unwrap();
        let mut who = shadow
            .trader_info(
                trader,
                &recorded("trader-4jFc9m"),
                Some(&recorded("co-4jFc9m")),
            )
            .unwrap();
        who.positions.insert("SOL".into(), 10);
        let (index, trigger) = who.stops["SOL"][0];
        let programs = |ixs: Vec<Instruction>| ixs.iter().map(|i| i.program_id).collect::<Vec<_>>();
        let crossed = shadow
            .instructions(&who, &close_of(10, trigger))
            .await
            .unwrap();
        assert_eq!(
            crossed[0],
            shadow
                .executor
                .cancel_stop(delegation(&who), shadow.metadata, "SOL", index)
                .unwrap()
        );
        assert_eq!(programs(crossed), vec![PHOENIX, FLIGHT]);
        for close in [close_of(10, trigger + 1), close_of(9, trigger)] {
            let ixs = shadow.instructions(&who, &close).await.unwrap();
            assert_eq!(programs(ixs), vec![FLIGHT], "{close:?}");
        }
    }

    /// What Phoenix does with a take-profit leg bigger than the position, by simulation.
    #[tokio::test]
    #[ignore = "network: simulates against mainnet"]
    async fn mainnet_an_oversized_take_profit_leg() {
        use phoenix_rise::ix::conditional_order::{
            ConditionalOrderKeeperAccounts, create_execute_conditional_orders_ix,
        };
        use phoenix_rise::ix::prelude::Direction;
        crate::init_tls();
        let shadow = recorded_shadow();
        let trader: Pubkey = std::env::var("PAO_LEG_TRADER")
            .unwrap_or_else(|_| "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh".into())
            .parse()
            .unwrap();
        let who = shadow.trader(trader).await.unwrap();
        assert!(!who.conditional_orders, "the leg must land at slot 1");
        let (symbol, lots) = who
            .positions
            .iter()
            .next()
            .map(|(s, l)| (s.clone(), *l))
            .unwrap();
        let side = if lots > 0 {
            PositionSide::Long
        } else {
            PositionSide::Short
        };
        let mark = LiveMarks::default()
            .latest(std::slice::from_ref(&symbol))
            .await[&symbol];
        let calc = shadow.metadata.get_market_calculator(&symbol).unwrap();
        let mark = calc.price_to_ticks(mark).unwrap().as_inner();
        // 0.5% through the mark, so the leg's trigger is already met.
        let (tp, direction) = match side {
            PositionSide::Long => (mark * 995 / 1000, Direction::GreaterThan),
            PositionSide::Short => (mark * 1005 / 1000, Direction::LessThan),
        };
        let keys = shadow.metadata.keys();
        let market = shadow.metadata.get_market(&symbol).unwrap();
        let authority: Pubkey = keys.current_authorities.market_authority.parse().unwrap();
        let parse = |s: &String| s.parse::<Pubkey>().unwrap();
        for size in [lots.unsigned_abs(), lots.unsigned_abs() * 60] {
            let tx = Tx::PlaceTakeProfits {
                symbol: symbol.clone(),
                side,
                legs: vec![(tp, size)],
                cancel: Vec::new(),
            };
            let mut ixs = shadow.instructions(&who, &tx).await.unwrap();
            let keeper = ConditionalOrderKeeperAccounts::builder()
                .signer(authority)
                .market_authority(authority)
                .trader_account(trader)
                .perp_asset_map(parse(&keys.perp_asset_map))
                .orderbook(parse(&market.market_pubkey))
                .global_trader_index(keys.global_trader_index.iter().map(parse).collect())
                .active_trader_buffer(keys.active_trader_buffer.iter().map(parse).collect())
                .build()
                .unwrap();
            ixs.push(
                create_execute_conditional_orders_ix(keeper, 1, direction)
                    .unwrap()
                    .into(),
            );
            let sim = simulate_reading(
                &shadow.rpc,
                &unsigned_transaction(&ixs, who.signer),
                &[trader],
            )
            .await
            .unwrap();
            let after = sim.accounts.first().cloned().flatten().map(|d| {
                shadow
                    .trader_info(trader, &d, None)
                    .unwrap()
                    .positions
                    .get(&symbol)
                    .copied()
                    .unwrap_or(0)
            });
            println!(
                "{trader} {symbol} {lots} lots, leg of {size} lots fired: err {:?}, position after {after:?}",
                sim.err
            );
            for l in sim
                .logs
                .iter()
                .filter(|l| l.contains("rror") || l.contains("failed") || l.contains("xecut"))
            {
                println!("    {l}");
            }
        }
    }

    #[tokio::test]
    async fn another_trader_with_stops_gets_neither() {
        use crate::privy::PROXY_INSTRUCTION;
        let shadow = recorded_shadow();
        let trader: Pubkey = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"
            .parse()
            .unwrap();
        let who = shadow
            .trader_info(
                trader,
                &recorded("trader-4jFc9m"),
                Some(&recorded("co-4jFc9m")),
            )
            .unwrap();
        assert!(who.conditional_orders);
        for tx in every_kind(PositionSide::Long, 1) {
            let ixs = shadow.instructions(&who, &tx).await.unwrap();
            assert_eq!(ixs.len(), 1, "{tx:?}");
            assert_eq!(ixs[0].program_id, crate::register::FLIGHT);
            assert_eq!(ixs[0].data[..8], PROXY_INSTRUCTION, "{tx:?}");
        }
    }

    /// Phoenix's conditional-order index is the order's slot in the account, and slot 0 is
    /// never used (`can_fit_raw_index`): 4jFc9m's stop (recorded 8 Dec) is slot 1 and Ratchet
    /// reads it as index 1.
    #[test]
    fn a_stop_index_is_its_slot_and_slot_zero_is_never_an_order() {
        let data = recorded("co-4jFc9m");
        let orders = ConditionalOrders::try_from_account_bytes(&data).unwrap();
        assert!(!orders.header().can_fit_raw_index(0));
        let active: Vec<usize> = orders
            .iter()
            .enumerate()
            .filter(|(_, o)| o.as_ref().unwrap().is_active())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(active, vec![1]);
        let shadow = recorded_shadow();
        let trader: Pubkey = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"
            .parse()
            .unwrap();
        let who = shadow
            .trader_info(trader, &recorded("trader-4jFc9m"), Some(&data))
            .unwrap();
        assert_eq!(
            who.stops["SOL"].iter().map(|(i, _)| *i).collect::<Vec<_>>(),
            vec![1]
        );
    }

    /// The index Ratchet reads is the one Phoenix cancels: simulating a cancel of the stop at
    /// the index `trader` reports leaves that slot inactive. Simulation only.
    #[tokio::test]
    #[ignore = "network: simulates against mainnet"]
    async fn mainnet_cancelling_the_index_ratchet_reads_removes_that_stop() {
        crate::init_tls();
        let shadow = recorded_shadow();
        let trader: Pubkey = std::env::var("PAO_STOP_TRADER")
            .unwrap_or_else(|_| "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF".into())
            .parse()
            .unwrap();
        let who = shadow.trader(trader).await.unwrap();
        let (symbol, stops) = who.stops.iter().next().expect("the trader has a stop");
        let index = stops[0].0;
        let cancel = shadow
            .executor
            .cancel_stop(delegation(&who), shadow.metadata, symbol, index)
            .unwrap();
        let co = get_conditional_orders_address(&trader).unwrap();
        let sim = simulate_reading(
            &shadow.rpc,
            &unsigned_transaction(&[cancel], who.fee_payer),
            &[co],
        )
        .await
        .unwrap();
        assert_eq!(sim.err, None, "{:?}", sim.logs);
        let after = sim.accounts[0].clone().unwrap();
        let orders = ConditionalOrders::try_from_account_bytes(&after).unwrap();
        let slot = orders.iter().nth(usize::from(index)).unwrap().unwrap();
        println!(
            "{trader} {symbol}: cancelled index {index}, slot {index} active after: {}",
            slot.is_active()
        );
        assert!(!slot.is_active());
    }

    /// A backstop's close of the whole position at its crossed stop, as built: the cancel and
    /// the IOC land together and leave the stop inactive. A cancel of a stop already gone, as
    /// when the keeper fired it first, does nothing. Simulation only. On 9 Dec, 46SPub (SOL
    /// short, 12,969 lots, stop #1 at 6312): both passed and the position was flat after.
    #[tokio::test]
    #[ignore = "network: reads and simulates against mainnet"]
    async fn mainnet_a_backstop_close_cancels_its_crossed_stop_and_closes() {
        crate::init_tls();
        let shadow = recorded_shadow();
        let trader: Pubkey = std::env::var("PAO_STOP_TRADER")
            .unwrap_or_else(|_| "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF".into())
            .parse()
            .unwrap();
        let who = shadow.trader(trader).await.unwrap();
        let (symbol, stops) = who.stops.iter().next().expect("the trader has a stop");
        let (index, trigger) = stops[0];
        let lots = who.positions[symbol];
        let side = if lots > 0 {
            PositionSide::Long
        } else {
            PositionSide::Short
        };
        let close = Tx::Close {
            symbol: symbol.clone(),
            side,
            base_lots: lots.unsigned_abs(),
            mark: trigger,
            client_order_id: 1,
        };
        let ixs = shadow.instructions(&who, &close).await.unwrap();
        assert_eq!(ixs.len(), 2, "the cancel and the IOC");
        let co = get_conditional_orders_address(&trader).unwrap();
        let sim = simulate_reading(
            &shadow.rpc,
            &unsigned_transaction(&ixs, who.fee_payer),
            &[co, trader],
        )
        .await
        .unwrap();
        println!(
            "{trader} {symbol} {lots} lots, stop #{index} at {trigger}: err {:?}",
            sim.err
        );
        for l in sim
            .logs
            .iter()
            .filter(|l| l.contains("rror") || l.contains("failed"))
        {
            println!("    {l}");
        }
        assert_eq!(sim.err, None, "{:?}", sim.logs);
        let orders_after = sim.accounts[0].clone().unwrap();
        let orders = ConditionalOrders::try_from_account_bytes(&orders_after).unwrap();
        assert!(
            !orders
                .iter()
                .nth(usize::from(index))
                .unwrap()
                .unwrap()
                .is_active()
        );
        let after = shadow
            .trader_info(trader, &sim.accounts[1].clone().unwrap(), None)
            .unwrap();
        println!("position after: {:?}", after.positions.get(symbol));

        let cancel = ixs[0].clone();
        let twice = simulate_reading(
            &shadow.rpc,
            &unsigned_transaction(&[cancel.clone(), cancel], who.fee_payer),
            &[co],
        )
        .await
        .unwrap();
        println!("a cancel of a stop already cancelled: err {:?}", twice.err);
        assert_eq!(twice.err, None, "{:?}", twice.logs);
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
