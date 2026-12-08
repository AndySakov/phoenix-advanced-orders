//! A world is a set of orders over one mark stream: the live one (every live order) or a
//! demo session's replay. It feeds each mark to every order, runs the transactions they ask
//! for through the shadow, moves the tracked positions by simulated fills, and publishes it
//! all.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use phoenix_rise::api::PhoenixMetadata;
use phoenix_rise::math::quantities::{BaseLots, QuoteLots, Ticks};
use solana_pubkey::Pubkey;
use tokio::sync::{broadcast, mpsc};

use super::machine::{self, Ctx, Intent, Machine};
use super::{
    Cmd, DEMO_LEAD_MS, DemoConfig, Event, Fill, HEALTH_EVERY_MS, HealthRead, MarkSource, NewOrder,
    OrderSpec, OrderState, OrderView, Published, Shadow, SimResult, TraderInfo, Tx, Views,
};
use crate::mark::MarkTick;
use crate::trailing::PositionSide;

/// Where a world's events go.
pub(crate) struct Publisher {
    pub tx: broadcast::Sender<Published>,
    pub session: Option<String>,
    /// The live world keeps the order list `GET /api/orders` reads.
    pub views: Option<Views>,
}

impl Publisher {
    fn send(&self, trader: Option<&Pubkey>, event: Event) {
        if let (Some(views), Event::Order { order }) = (&self.views, &event) {
            views
                .lock()
                .expect("views lock")
                .insert(order.order_id.clone(), order.clone());
        }
        let _ = self.tx.send(Published {
            trader: trader.map(Pubkey::to_string),
            session: self.session.clone(),
            event,
        });
    }
}

struct Entry {
    view: OrderView,
    trader: Pubkey,
    machine: Box<dyn Machine>,
}

pub(crate) struct World<S> {
    shadow: Rc<S>,
    metadata: &'static PhoenixMetadata,
    out: Publisher,
    /// Traders with orders, positions moved by simulated fills.
    traders: BTreeMap<Pubkey, TraderInfo>,
    orders: Vec<Entry>,
    last: BTreeMap<String, (u64, u32)>,
    marks: BTreeMap<String, u64>,
    /// Positions with a close out: at most one per (trader, symbol).
    in_flight: BTreeSet<(Pubkey, String)>,
    next_id: u64,
    id_prefix: String,
    /// Phoenix's margin and funding by trader, for kinds that act on them, with when it was
    /// last read (Unix ms).
    health: BTreeMap<Pubkey, (u64, HealthRead)>,
    health_seq: u64,
}

impl<S: Shadow> World<S> {
    pub fn new(
        shadow: Rc<S>,
        metadata: &'static PhoenixMetadata,
        out: Publisher,
        id_prefix: &str,
    ) -> Self {
        Self {
            shadow,
            metadata,
            out,
            traders: BTreeMap::new(),
            orders: Vec::new(),
            last: BTreeMap::new(),
            marks: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            next_id: 1,
            id_prefix: id_prefix.to_string(),
            health: BTreeMap::new(),
            health_seq: 0,
        }
    }

    /// Symbols the world's open orders need marks of.
    pub fn symbols(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for e in &self.orders {
            if e.view.state.is_terminal() {
                continue;
            }
            out.insert(e.view.symbol.clone());
            if let OrderSpec::Cross { ref_symbol, .. } = &e.view.spec {
                out.insert(ref_symbol.clone());
            }
        }
        out
    }

    /// Arms `order`, reading the trader account the first time the world sees the trader.
    pub async fn add(&mut self, order: NewOrder, now_ms: u64) -> Result<String, String> {
        let trader: Pubkey = order
            .trader
            .parse()
            .map_err(|_| format!("not a trader account address: {}", order.trader))?;
        if !self.traders.contains_key(&trader) {
            let info = self
                .shadow
                .trader(trader)
                .await
                .map_err(|e| format!("couldn't read trader {trader}: {e}"))?;
            self.traders.insert(trader, info);
        }
        let id = format!("{}{}", self.id_prefix, self.next_id);
        let machine = machine::build(
            &order.spec,
            &order.symbol,
            &self.traders[&trader],
            self.metadata,
            &id,
        )?;
        self.next_id += 1;
        let (state, detail) = machine.state();
        let view = OrderView {
            order_id: id.clone(),
            trader: trader.to_string(),
            symbol: order.symbol,
            spec: order.spec,
            state,
            detail,
            created_ms: now_ms,
        };
        self.out.send(
            Some(&trader),
            Event::Order {
                order: view.clone(),
            },
        );
        self.orders.push(Entry {
            view,
            trader,
            machine,
        });
        Ok(id)
    }

    pub fn cancel(&mut self, id: &str) -> Result<(), String> {
        let e = self
            .orders
            .iter_mut()
            .find(|e| e.view.order_id == id)
            .ok_or_else(|| format!("no order {id}"))?;
        if e.view.state.is_terminal() {
            return Err(format!("order {id} is already {:?}", e.view.state).to_lowercase());
        }
        e.view.state = OrderState::Cancelled;
        e.view.detail = "cancelled: nothing more is simulated for it".into();
        self.out.send(
            Some(&e.trader),
            Event::Order {
                order: e.view.clone(),
            },
        );
        Ok(())
    }

    /// Publishes every order's current view (a demo does this as its replay starts).
    pub fn announce(&self) {
        for e in &self.orders {
            self.out.send(
                Some(&e.trader),
                Event::Order {
                    order: e.view.clone(),
                },
            );
        }
    }

    /// Takes one mark, arrived at `ts` (Unix milliseconds).
    pub async fn on_tick(&mut self, tick: &MarkTick, ts: u64) {
        let Some(mark) = self
            .metadata
            .get_market_calculator(&tick.symbol)
            .and_then(|c| c.price_to_ticks(tick.mark_price).ok())
            .map(|t| t.as_inner())
            .filter(|&m| m > 0)
        else {
            return;
        };
        let at = (tick.slot, tick.slot_index);
        if self.last.get(&tick.symbol).is_some_and(|prev| at <= *prev) {
            return;
        }
        self.last.insert(tick.symbol.clone(), at);
        self.marks.insert(tick.symbol.clone(), mark);
        self.out.send(
            None,
            Event::Mark {
                symbol: tick.symbol.clone(),
                price: tick.mark_price,
                slot: tick.slot,
                ts,
            },
        );
        self.refresh_health(ts).await;
        for i in 0..self.orders.len() {
            if self.orders[i].view.state.is_terminal() {
                continue;
            }
            let intents = {
                let e = &mut self.orders[i];
                let ctx = Ctx {
                    metadata: self.metadata,
                    marks: &self.marks,
                    positions: &self.traders[&e.trader].positions,
                    health: self.health.get(&e.trader).map(|(_, h)| h),
                };
                e.machine.on_mark(&ctx, tick, mark)
            };
            self.run(i, tick.slot, intents).await;
        }
    }

    /// Carries out `intents` for order `i`, feeding each simulation back to it.
    async fn run(&mut self, i: usize, slot: u64, intents: Vec<Intent>) {
        let mut queue: VecDeque<Intent> = intents.into();
        while let Some(intent) = queue.pop_front() {
            let trader = self.orders[i].trader;
            let (order_id, kind) = {
                let v = &self.orders[i].view;
                (v.order_id.clone(), v.spec.kind().to_string())
            };
            match intent {
                Intent::Step { step, detail } => self.out.send(
                    Some(&trader),
                    Event::Step {
                        order_id,
                        kind,
                        step: step.into(),
                        slot,
                        detail,
                    },
                ),
                Intent::Tx(tx) => {
                    let key = (trader, tx.symbol().to_string());
                    let close = matches!(tx, Tx::Close { .. });
                    if close && !self.in_flight.insert(key.clone()) {
                        self.out.send(
                            Some(&trader),
                            Event::Step {
                                order_id,
                                kind,
                                step: "skipped".into(),
                                slot,
                                detail: format!(
                                    "a close on this {} position is already in flight",
                                    key.1
                                ),
                            },
                        );
                        continue;
                    }
                    let info = self.traders[&trader].clone();
                    let sim = self.shadow.simulate(&info, &tx).await;
                    if close {
                        self.in_flight.remove(&key);
                    }
                    if sim.fill.is_some_and(|f| f.base_lots > 0) && self.needs_health(&trader) {
                        self.margin_after_fill(&info, &tx).await;
                    }
                    self.apply_fill(&trader, &tx, &sim);
                    let event = self.sim_event(order_id, &tx, &sim);
                    self.out.send(Some(&trader), event);
                    let more = {
                        let e = &mut self.orders[i];
                        let ctx = Ctx {
                            metadata: self.metadata,
                            marks: &self.marks,
                            positions: &self.traders[&trader].positions,
                            health: self.health.get(&trader).map(|(_, h)| h),
                        };
                        e.machine.on_sim(&ctx, &tx, &sim)
                    };
                    queue.extend(more);
                }
            }
        }
        let e = &mut self.orders[i];
        let (state, detail) = e.machine.state();
        if e.view.state != OrderState::Cancelled
            && (state, &detail) != (e.view.state, &e.view.detail)
        {
            e.view.state = state;
            e.view.detail = detail;
            self.out.send(
                Some(&e.trader),
                Event::Order {
                    order: e.view.clone(),
                },
            );
        }
    }

    fn needs_health(&self, trader: &Pubkey) -> bool {
        self.orders.iter().any(|e| {
            &e.trader == trader
                && !e.view.state.is_terminal()
                && matches!(
                    e.view.spec,
                    OrderSpec::LiquidationBuffer { .. } | OrderSpec::FundingGuard { .. }
                )
        })
    }

    /// Reads Phoenix's margin and funding for each trader whose orders need them, at most
    /// every [`HEALTH_EVERY_MS`]. After a simulated fill the margin stays the one Phoenix
    /// computed after it: the chain never sees the fill.
    async fn refresh_health(&mut self, now: u64) {
        let traders: BTreeSet<Pubkey> = self.orders.iter().map(|e| e.trader).collect();
        for trader in traders {
            if !self.needs_health(&trader)
                || self
                    .health
                    .get(&trader)
                    .is_some_and(|(at, _)| now.saturating_sub(*at) < HEALTH_EVERY_MS)
            {
                continue;
            }
            let symbols: Vec<String> = self
                .orders
                .iter()
                .filter(|e| e.trader == trader && !e.view.state.is_terminal())
                .map(|e| e.view.symbol.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let read = self.shadow.health(trader, &symbols).await;
            let prev = self.health.get(&trader).map(|(_, h)| h.clone());
            let Ok(mut h) = read else {
                // Keep the last read; try again after the interval.
                if let Some(p) = prev {
                    self.health.insert(trader, (now, p));
                }
                continue;
            };
            if let Some(p) = prev.filter(|p| p.after_shadow_fill) {
                h.effective_collateral = p.effective_collateral;
                h.maintenance_margin = p.maintenance_margin;
                h.after_shadow_fill = true;
                h.slot = h.slot.max(p.slot);
            }
            self.health_seq += 1;
            h.seq = self.health_seq;
            h.at_ms = now;
            self.health.insert(trader, (now, h));
        }
    }

    async fn margin_after_fill(&mut self, info: &TraderInfo, tx: &Tx) {
        let Some((effective_collateral, maintenance_margin)) =
            self.shadow.margin_after(info, tx).await
        else {
            return;
        };
        self.health_seq += 1;
        let seq = self.health_seq;
        let (at, h) = self
            .health
            .entry(info.trader)
            .or_insert_with(|| (0, HealthRead::default()));
        *h = HealthRead {
            seq,
            slot: h.slot + 1,
            at_ms: h.at_ms,
            effective_collateral,
            maintenance_margin,
            funding_micro_bps: std::mem::take(&mut h.funding_micro_bps),
            after_shadow_fill: true,
        };
        let _ = at;
    }

    fn apply_fill(&mut self, trader: &Pubkey, tx: &Tx, sim: &SimResult) {
        let (Tx::Close { symbol, side, .. }, Some(fill)) = (tx, sim.fill) else {
            return;
        };
        let Some(info) = self.traders.get_mut(trader) else {
            return;
        };
        let filled = i64::try_from(fill.base_lots).unwrap_or(i64::MAX);
        let p = info.positions.entry(symbol.clone()).or_insert(0);
        *p = match side {
            PositionSide::Long => (*p - filled).max(0),
            PositionSide::Short => (*p + filled).min(0),
        };
    }

    fn sim_event(&self, order_id: String, tx: &Tx, sim: &SimResult) -> Event {
        let calc = self.metadata.get_market_calculator(tx.symbol());
        let fill = match (sim.fill, calc) {
            (Some(f), Some(c)) if f.base_lots > 0 => Some(Fill {
                lots: f.base_lots,
                avg_price: c
                    .price_from_lots(BaseLots::new(f.base_lots), QuoteLots::new(f.quote_lots)),
                quote_usdc: c.quote_lots_to_usd(QuoteLots::new(f.quote_lots)),
                phoenix_fee_usdc: c.quote_lots_to_usd(QuoteLots::new(f.phoenix_fee)),
                builder_fee_usdc: c.quote_lots_to_usd(QuoteLots::new(f.builder_fee)),
            }),
            _ => None,
        };
        Event::Sim {
            order_id,
            ok: sim.ok,
            units: sim.units,
            error: sim.error.clone(),
            fill,
            stop_after: sim
                .stop_after
                .zip(calc)
                .map(|(t, c)| c.ticks_to_price(Ticks::new(t))),
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The demo's orders on `symbol` of `trader`: a 0.20% trailing stop, and closing half the
/// position when BTC trades at or below 46,100 (it does 4m21s into the recording).
pub(crate) fn demo_orders(trader: &str) -> Vec<NewOrder> {
    vec![
        NewOrder {
            trader: trader.to_string(),
            symbol: "SOL".into(),
            spec: OrderSpec::Trailing {
                trail_bps: 20,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: crate::trailing::DEFAULT_BACKSTOP_SLOTS,
            },
        },
        NewOrder {
            trader: trader.to_string(),
            symbol: "SOL".into(),
            spec: OrderSpec::Cross {
                ref_symbol: "BTC".into(),
                direction: super::Direction::Below,
                level: 46_100.0,
                action: super::CrossAction::Close { close_pct: 50 },
            },
        },
    ]
}

/// Replays `tape` through `world`, paced `speed` times faster than recorded, after
/// [`DEMO_LEAD_MS`].
pub(crate) async fn replay<S: Shadow>(mut world: World<S>, tape: &[(u64, MarkTick)], speed: f64) {
    tokio::time::sleep(Duration::from_millis(DEMO_LEAD_MS)).await;
    world.announce();
    let speed = if speed.is_finite() {
        speed.max(0.1)
    } else {
        1.0
    };
    let start = tokio::time::Instant::now();
    let first = tape.first().map_or(0, |(t, _)| *t);
    for (arrived, tick) in tape {
        let elapsed = arrived.saturating_sub(first);
        tokio::time::sleep_until(start + Duration::from_millis((elapsed as f64 / speed) as u64))
            .await;
        world.on_tick(tick, *arrived).await;
    }
}

/// The runtime thread's loop: commands, live marks, and demo sessions as local tasks.
pub(crate) async fn drive<S: Shadow + 'static, M: MarkSource>(
    shadow: S,
    mut marks: M,
    metadata: &'static PhoenixMetadata,
    demo: DemoConfig,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    tx: broadcast::Sender<Published>,
    views: Views,
) {
    let shadow = Rc::new(shadow);
    let (tick_tx, mut ticks) = mpsc::channel::<MarkTick>(4096);
    let mut live = World::new(
        shadow.clone(),
        metadata,
        Publisher {
            tx: tx.clone(),
            session: None,
            views: Some(views),
        },
        "ord-",
    );
    let mut subscribed: BTreeSet<String> = BTreeSet::new();
    let mut sessions = 0u64;
    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                None => break,
                Some(Cmd::Add(order, reply)) => {
                    let r = live.add(order, now_ms()).await;
                    let new: Vec<String> = live.symbols().difference(&subscribed).cloned().collect();
                    if r.is_ok() && !new.is_empty() {
                        match marks.subscribe(&new, tick_tx.clone()) {
                            Ok(()) => subscribed.extend(new),
                            Err(e) => eprintln!("pao runtime: mark feed for {new:?} failed: {e}"),
                        }
                    }
                    let _ = reply.send(r);
                }
                Some(Cmd::Cancel(id, reply)) => {
                    let _ = reply.send(live.cancel(&id));
                }
                Some(Cmd::Demo(trader, speed, reply)) => {
                    sessions += 1;
                    let session = format!("demo-{sessions}");
                    let trader = trader.unwrap_or_else(|| demo.trader.to_string());
                    let mut world = World::new(
                        shadow.clone(),
                        metadata,
                        Publisher { tx: tx.clone(), session: Some(session.clone()), views: None },
                        &format!("{session}-ord-"),
                    );
                    let mut armed = Ok(());
                    for order in demo_orders(&trader) {
                        if let Err(e) = world.add(order, now_ms()).await {
                            armed = Err(e);
                            break;
                        }
                    }
                    match armed {
                        Ok(()) => {
                            let tape = demo.tape.clone();
                            tokio::task::spawn_local(async move {
                                replay(world, &tape, speed).await;
                            });
                            let _ = reply.send(Ok(session));
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
            },
            Some(tick) = ticks.recv() => live.on_tick(&tick, now_ms()).await,
        }
    }
}
