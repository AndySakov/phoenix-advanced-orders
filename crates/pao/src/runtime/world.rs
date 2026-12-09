//! A world is a set of orders over one mark stream: the live one (every live order) or a
//! demo session's replay. It feeds each mark to every order, runs the transactions they ask
//! for through the shadow, moves the tracked positions by simulated fills, and publishes it
//! all.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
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

/// Orders a world keeps, live and finished; the oldest finished goes first to make room.
pub(crate) const MAX_ORDERS: usize = 2_000;

/// Where a world's events go.
pub(crate) struct Publisher {
    pub tx: broadcast::Sender<Published>,
    pub session: Option<String>,
    /// The live world keeps the order list `GET /api/orders` reads.
    pub views: Option<Views>,
    /// The live world keeps its orders here too, for the next run.
    pub store: Option<Arc<crate::persist::Store>>,
}

impl Publisher {
    fn send(&self, trader: Option<&Pubkey>, event: Event) {
        if let Event::Order { order } = &event {
            self.keep(order);
        }
        let _ = self.tx.send(Published {
            trader: trader.map(Pubkey::to_string),
            session: self.session.clone(),
            event,
        });
    }

    /// Lists `order` and keeps it for the next run, without publishing it.
    fn keep(&self, order: &OrderView) {
        if let Some(views) = &self.views {
            views
                .lock()
                .expect("views lock")
                .insert(order.order_id.clone(), order.clone());
        }
        if let Some(store) = &self.store {
            store.put_order(order);
        }
    }

    /// Saves an order's machine memory for the next run.
    fn remember(&self, order_id: &str, memory: &serde_json::Value) {
        if let Some(store) = &self.store {
            store.put_memory(order_id, memory);
        }
    }

    /// Saves an order's sends the network kept from going out, for the next run.
    fn hold(&self, order_id: &str, held: Option<&crate::persist::HeldSends>) {
        if let Some(store) = &self.store {
            store.put_held(order_id, held);
        }
    }

    fn forget(&self, order_id: &str) {
        if let Some(views) = &self.views {
            views.lock().expect("views lock").remove(order_id);
        }
        if let Some(store) = &self.store {
            store.remove_order(order_id);
        }
    }
}

struct Entry {
    view: OrderView,
    trader: Pubkey,
    machine: Box<dyn Machine>,
    /// A live trader's last placement, if it left nothing confirmed on Phoenix: the order
    /// says so instead of the stop its machine asked for.
    live: Option<Unplaced>,
    /// Kept from an earlier run and not armed again yet: its machine does nothing.
    waiting: bool,
    /// A send of this order has come back (landed, refused or failed).
    sent: bool,
    /// Ticks run while placing without sending anything: past [`QUIET_TICKS`] the order has
    /// nothing to place yet, and opens.
    quiet: u32,
    /// The machine's memory as last saved (or recalled from an earlier run).
    memory: Option<serde_json::Value>,
    /// Its sends have failed on the network, the last one included.
    net: Option<NetFail>,
    /// [`Entry::net`] as last saved (or recalled from an earlier run).
    saved_net: Option<crate::persist::HeldSends>,
}

/// An order's sends the network kept from going out, in a row.
struct NetFail {
    /// When the first of them failed (tick milliseconds).
    since_ms: u64,
    failures: u32,
    /// The slot from which the held sends go again.
    due_slot: u64,
    why: String,
    /// Sends to try again, each with the lots open on its side when it was held; empty when
    /// the order tries again by itself.
    held: Vec<(Tx, u64)>,
}

impl NetFail {
    /// What an earlier run saved of it. With `closes`, its held closes go again.
    fn resumed(h: &crate::persist::HeldSends, closes: bool) -> Self {
        let held = h
            .closes
            .iter()
            .filter(|_| closes)
            .map(|c| {
                let tx = Tx::Close {
                    symbol: c.symbol.clone(),
                    side: if c.long {
                        PositionSide::Long
                    } else {
                        PositionSide::Short
                    },
                    base_lots: c.base_lots,
                    mark: c.mark,
                    client_order_id: c.client_order_id,
                };
                (tx, c.open_then)
            })
            .collect();
        Self {
            since_ms: h.since_ms,
            failures: h.failures,
            due_slot: h.due_slot,
            why: h.why.clone(),
            held,
        }
    }

    /// What is kept of it for the next run.
    fn saved(&self) -> crate::persist::HeldSends {
        crate::persist::HeldSends {
            since_ms: self.since_ms,
            failures: self.failures,
            due_slot: self.due_slot,
            why: self.why.clone(),
            closes: self
                .held
                .iter()
                .filter_map(|(tx, open_then)| match tx {
                    Tx::Close {
                        symbol,
                        side,
                        base_lots,
                        mark,
                        client_order_id,
                    } => Some(crate::persist::HeldClose {
                        symbol: symbol.clone(),
                        long: *side == PositionSide::Long,
                        base_lots: *base_lots,
                        mark: *mark,
                        client_order_id: *client_order_id,
                        open_then: *open_then,
                    }),
                    _ => None,
                })
                .collect(),
        }
    }
}

/// Slots before an unsent send goes again, doubled for each failure in a row (at most
/// [`MAX_BACKOFF`] times), as a trailing stop's ratchet interval is.
const RETRY_SLOTS: u64 = 25;
/// How long an order's sends may fail on the network in a row before it stops.
pub(crate) const GIVE_UP_MS: u64 = 30 * 60_000;

/// Ticks a placing order may run without sending before it counts as placed with nothing to
/// send (a time exit, a cross waiting for its level).
const QUIET_TICKS: u32 = 5;
const PLACING: &str = "placing on Phoenix";

/// The machine of an order that waits to be armed again after a restart.
struct Paused;

impl Machine for Paused {
    fn on_mark(&mut self, _: &Ctx<'_>, _: &MarkTick, _: u64) -> Vec<Intent> {
        Vec::new()
    }
    fn on_sim(&mut self, _: &Ctx<'_>, _: &Tx, _: &SimResult) -> Vec<Intent> {
        Vec::new()
    }
    fn state(&self) -> (OrderState, String) {
        (OrderState::Armed, "resuming after a restart".into())
    }
}

/// Closes a fired order sends after a restart before it ends.
const RESUMED_CLOSE_TRIES: u32 = 3;

/// The machine of a fired order taken back after a restart only to send the close the
/// network kept from going out. It isn't armed again: it ends once the close is settled.
struct HeldCloseMachine {
    /// The close was for the whole side: if the position shrank, what is left is closed.
    whole: bool,
    tries: u32,
    state: OrderState,
    detail: String,
}

impl Machine for HeldCloseMachine {
    fn on_mark(&mut self, _: &Ctx<'_>, _: &MarkTick, _: u64) -> Vec<Intent> {
        Vec::new()
    }

    fn on_sim(&mut self, ctx: &Ctx<'_>, tx: &Tx, sim: &SimResult) -> Vec<Intent> {
        let Tx::Close {
            symbol,
            side,
            mark,
            client_order_id,
            ..
        } = tx
        else {
            return Vec::new();
        };
        self.tries += 1;
        let open = ctx.open(symbol, *side);
        let sent = sim.live.as_ref();
        let (state, detail) = if open == 0 {
            (
                OrderState::Done,
                format!("done after a restart: the {symbol} position is closed"),
            )
        } else if let Some(out) = sent.filter(|o| !o.landed()) {
            let why = out
                .refused
                .clone()
                .or_else(|| out.error.clone())
                .or_else(|| out.status.clone())
                .unwrap_or_default();
            (
                OrderState::Error,
                format!(
                    "the close held before the restart wasn't confirmed: {why}. Check the {symbol} position"
                ),
            )
        } else if sent.is_some() && !self.whole {
            (
                OrderState::Done,
                format!(
                    "done after a restart: the held close landed, {open} lots of the {symbol} position stay open"
                ),
            )
        } else if !self.whole {
            (
                OrderState::Error,
                format!(
                    "not sent after the restart: the {symbol} position changed while the close was held. Check it and arm the order again"
                ),
            )
        } else if self.tries >= RESUMED_CLOSE_TRIES {
            (
                OrderState::Error,
                format!(
                    "{RESUMED_CLOSE_TRIES} closes after the restart left {open} lots of the {symbol} position open"
                ),
            )
        } else {
            return vec![Intent::Tx(Tx::Close {
                symbol: symbol.clone(),
                side: *side,
                base_lots: open,
                mark: ctx.marks.get(symbol).copied().unwrap_or(*mark),
                client_order_id: *client_order_id,
            })];
        };
        self.state = state;
        self.detail = detail;
        Vec::new()
    }

    fn state(&self) -> (OrderState, String) {
        (self.state, self.detail.clone())
    }
}

/// The closes in `held`, if it has any.
fn held_closes(held: Option<&crate::persist::HeldSends>) -> Option<&[crate::persist::HeldClose]> {
    held.map(|h| h.closes.as_slice()).filter(|c| !c.is_empty())
}

/// A live placement the chain hasn't confirmed.
#[derive(Clone, Debug, PartialEq)]
enum Unplaced {
    /// Landing, or sent and not confirmed in time: it may still land.
    Waiting(String),
    /// Refused before sending, or failed: nothing is on Phoenix, and the order ends.
    Not(String),
    /// Its sends were kept from going out for [`GIVE_UP_MS`]: the order stops, saying this.
    GaveUp(String),
}

impl Unplaced {
    /// What `sim` of placement `tx` left: `None` when it landed, for a close, and for a shadow
    /// trader, whose simulated stop is the point.
    fn of(tx: &Tx, sim: &SimResult) -> Option<Self> {
        if matches!(tx, Tx::Close { .. }) {
            return None;
        }
        let out = sim.live.as_ref()?;
        if out.landed() {
            return None;
        }
        Some(match (out.status.as_deref(), &out.refused, &out.error) {
            (Some(super::chain::SENDING), ..) => {
                Self::Waiting("sending to Phoenix, waiting for the chain to confirm".into())
            }
            (_, Some(why), _) => Self::Not(why.clone()),
            (Some("sent"), _, e) => Self::Waiting(format!(
                "sent, not confirmed yet{}",
                e.as_ref().map(|e| format!(": {e}")).unwrap_or_default()
            )),
            (_, _, Some(e)) => Self::Not(e.clone()),
            _ => Self::Not("not confirmed".into()),
        })
    }
}

pub(crate) struct World<S> {
    shadow: Rc<S>,
    metadata: &'static PhoenixMetadata,
    out: Publisher,
    /// Traders with orders as last read, positions moved by simulated fills.
    traders: BTreeMap<Pubkey, TraderInfo>,
    /// Lots simulated fills have closed, by trader and market: reapplied on every re-read,
    /// since nothing is sent and the chain never shows them.
    closed: BTreeMap<(Pubkey, String), i64>,
    orders: Vec<Entry>,
    last: BTreeMap<String, (u64, u32)>,
    /// Placements sent but not confirmed, which may still land, by trader: the order, the
    /// transaction, the slot and the signature. Their order hears once the chain settles them.
    maybe_landed: BTreeMap<Pubkey, (String, Tx, u64, String)>,
    /// Orders whose stop landed but whose re-read after failed, by order id: the trader, the
    /// market and the stop's trigger. Their placements wait until a read finds the stop, so a
    /// ratchet never cancels by an index from before.
    unread_stops: BTreeMap<String, (Pubkey, String, u64)>,
    /// When [`World::maybe_landed`] was last checked, in tick milliseconds.
    maybe_checked_ms: Option<u64>,
    /// When each live trader was last read from chain, in tick milliseconds.
    live_read_ms: BTreeMap<Pubkey, u64>,
    marks: BTreeMap<String, u64>,
    /// Positions with a close out: at most one per (trader, symbol).
    in_flight: BTreeSet<(Pubkey, String)>,
    /// Live sends still landing, by trader: the order, the transaction and the slot.
    landing: BTreeMap<Pubkey, (String, Tx, u64)>,
    next_id: u64,
    id_prefix: String,
    /// Phoenix's margin and funding by trader, for kinds that act on them, with when it was
    /// last read (Unix ms).
    health: BTreeMap<Pubkey, (u64, HealthRead)>,
    health_seq: u64,
    backstop_tries: Option<u32>,
    /// The last mark's arrival time (Unix milliseconds).
    now_ms: u64,
    /// Transactions simulated, and how many failed.
    sims: (u64, u64),
    /// Sends an earlier run left pending, by trader: nothing of the trader's resumes until
    /// its send settles.
    held: BTreeMap<Pubkey, crate::persist::PendingSend>,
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
            closed: BTreeMap::new(),
            orders: Vec::new(),
            last: BTreeMap::new(),
            live_read_ms: BTreeMap::new(),
            maybe_landed: BTreeMap::new(),
            maybe_checked_ms: None,
            unread_stops: BTreeMap::new(),
            marks: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            landing: BTreeMap::new(),
            next_id: 1,
            id_prefix: id_prefix.to_string(),
            health: BTreeMap::new(),
            health_seq: 0,
            backstop_tries: None,
            now_ms: 0,
            sims: (0, 0),
            held: BTreeMap::new(),
        }
    }

    /// Takes back what an earlier run kept. Finished orders are listed as they were. Each
    /// live one waits, doing nothing, until [`World::resume_ready`] arms it again from a fresh
    /// read of its trader. An order that had fired isn't resumed: it could act twice. Nor is
    /// a scale-out: its take-profits may already be on Phoenix, and placing them again could
    /// double them. `saved.pending` says which traders wait for a send to settle; the live
    /// gate holds them itself.
    pub fn restore(&mut self, saved: crate::persist::RuntimeState) {
        let mut memory = saved.memory;
        let mut held = saved.held;
        let mut orders: Vec<OrderView> = saved.orders.into_values().collect();
        orders.sort_by_key(|o| (o.created_ms, o.order_id.clone()));
        let excess = orders.len().saturating_sub(MAX_ORDERS);
        for o in orders.drain(..excess) {
            self.out.forget(&o.order_id);
        }
        self.held = saved
            .pending
            .into_iter()
            .filter_map(|(t, p)| Some((t.parse().ok()?, p)))
            .collect();
        for mut view in orders {
            if let Some(n) = view
                .order_id
                .strip_prefix(&self.id_prefix)
                .and_then(|n| n.parse::<u64>().ok())
            {
                self.next_id = self.next_id.max(n + 1);
            }
            let Ok(trader) = view.trader.parse::<Pubkey>() else {
                self.out.forget(&view.order_id);
                continue;
            };
            let waiting = !view.state.is_terminal();
            let saved_net = held.remove(&view.order_id);
            if view.state == OrderState::Fired && held_closes(saved_net.as_ref()).is_none() {
                view.state = OrderState::Error;
                view.detail = "not resumed after the server restarted: it had already fired, and \
                               arming it again could act twice. Check the position and arm it again."
                    .into();
                self.out.send(
                    Some(&trader),
                    Event::Order {
                        order: view.clone(),
                    },
                );
            } else if waiting
                && matches!(view.spec, OrderSpec::ScaleOut { .. })
                && !memory.contains_key(&view.order_id)
            {
                view.state = OrderState::Error;
                view.detail = "not resumed after the server restarted: its take-profits may \
                               already be on Phoenix, and placing them again could double them. \
                               Check Phoenix and arm it again."
                    .into();
                self.out.send(
                    Some(&trader),
                    Event::Order {
                        order: view.clone(),
                    },
                );
            } else if waiting {
                view.detail = self.waiting_detail(&trader);
                self.out.send(
                    Some(&trader),
                    Event::Order {
                        order: view.clone(),
                    },
                );
            } else {
                self.out.keep(&view);
            }
            let waiting = !view.state.is_terminal();
            let memory = memory.remove(&view.order_id);
            self.orders.push(Entry {
                view,
                trader,
                machine: Box::new(Paused),
                live: None,
                waiting,
                sent: false,
                quiet: 0,
                memory,
                net: None,
                saved_net,
            });
        }
    }

    fn waiting_detail(&self, trader: &Pubkey) -> String {
        match self.held.get(trader) {
            Some(p) => format!(
                "resuming after a restart: waiting for an earlier live send {} to show on chain or expire",
                p.signature
            ),
            None => "resuming after a restart: reading the trader from chain".into(),
        }
    }

    /// Arms again each waiting order whose trader has no send that may still land, from a
    /// fresh read of the trader. Returns whether anything still waits.
    pub async fn resume_ready(&mut self) -> bool {
        let traders: BTreeSet<Pubkey> = self
            .orders
            .iter()
            .filter(|e| e.waiting && !e.view.state.is_terminal())
            .map(|e| e.trader)
            .chain(self.held.keys().copied())
            .collect();
        for trader in traders {
            if !self.shadow.release(trader).await {
                continue;
            }
            self.held.remove(&trader);
            self.resume(trader).await;
        }
        self.orders
            .iter()
            .any(|e| e.waiting && !e.view.state.is_terminal())
            || !self.held.is_empty()
    }

    async fn resume(&mut self, trader: Pubkey) {
        let read = self.refresh(trader).await;
        for i in 0..self.orders.len() {
            let e = &self.orders[i];
            if !e.waiting || e.trader != trader {
                continue;
            }
            if e.view.state.is_terminal() {
                self.orders[i].waiting = false;
                continue;
            }
            let fired_close = e.view.state == OrderState::Fired;
            // A read that failed, or a stop another order or app drives: it waits, and tries
            // again at the next resume. A fired order back only for its held close drives no
            // stop.
            let blocked = read.clone().and_then(|()| {
                if fired_close {
                    return Ok(());
                }
                self.one_stop_driver(&trader, &e.view.spec, &e.view.symbol, false)?;
                self.stops_of_others(&trader, &e.view.spec, &e.view.symbol)
            });
            if let Err(why) = blocked {
                let detail = format!("resuming after a restart: {why}; trying again");
                if detail != self.orders[i].view.detail {
                    self.orders[i].view.detail = detail;
                    let order = self.orders[i].view.clone();
                    self.out.send(Some(&trader), Event::Order { order });
                }
                continue;
            }
            let built = if fired_close {
                let closes = held_closes(e.saved_net.as_ref()).unwrap_or_default();
                let lots: u64 = closes.iter().map(|c| c.base_lots).sum();
                Ok(Box::new(HeldCloseMachine {
                    whole: closes.iter().all(|c| c.base_lots >= c.open_then),
                    tries: 0,
                    state: OrderState::Fired,
                    detail: format!(
                        "resumed after a restart only to send the close the network held: {lots} lots of the {} position",
                        e.view.symbol
                    ),
                }) as Box<dyn Machine>)
            } else {
                machine::build(
                    &e.view.spec,
                    &e.view.symbol,
                    &self.traders[&trader],
                    self.metadata,
                    &e.view.order_id,
                    self.backstop_tries,
                )
            };
            let (state, detail, machine) = match built {
                Ok(mut m) => {
                    if let Some(memory) = &e.memory {
                        m.recall(memory);
                    }
                    let (state, detail) = m.state();
                    (state, detail, Some(m))
                }
                Err(why) => (
                    OrderState::Error,
                    format!("couldn't resume after a restart: {why}"),
                    None,
                ),
            };
            let e = &mut self.orders[i];
            e.waiting = false;
            if let Some(m) = machine {
                e.machine = m;
                // The backoff and the 30-minute limit go on. Only a fired order sends what it
                // held; any other was built again from the read and asks again itself.
                e.net = e
                    .saved_net
                    .as_ref()
                    .map(|h| NetFail::resumed(h, fired_close));
                self.out.send(
                    Some(&trader),
                    Event::Step {
                        order_id: e.view.order_id.clone(),
                        kind: e.view.spec.kind().to_string(),
                        step: "resumed".into(),
                        slot: 0,
                        detail: if fired_close {
                            "taken back after a restart to send the close the network held".into()
                        } else {
                            "armed again after a restart, from a fresh read of the trader".into()
                        },
                    },
                );
            }
            e.view.state = state;
            e.view.detail = detail;
            self.out.send(
                Some(&trader),
                Event::Order {
                    order: e.view.clone(),
                },
            );
        }
    }

    /// Stops each trailing order's backstop after `tries` closes that leave the position open.
    pub fn limit_backstop(&mut self, tries: u32) {
        self.backstop_tries = Some(tries);
    }

    /// Publishes where the world's marks come from, as a `source` step of kind `demo`.
    pub fn source(&self, slot: u64, detail: String) {
        self.demo_step("source", slot, detail);
    }

    /// Publishes the replay's end, with what it simulated, as an `end` step of kind `demo`.
    pub fn finish(&self) {
        let slot = self.last.values().map(|(s, _)| *s).max().unwrap_or(0);
        self.demo_step(
            "end",
            slot,
            format!(
                "replay finished: {} transactions, {} failed",
                self.sims.0, self.sims.1
            ),
        );
    }

    fn demo_step(&self, step: &str, slot: u64, detail: String) {
        self.out.send(
            None,
            Event::Step {
                order_id: self.out.session.clone().unwrap_or_default(),
                kind: "demo".into(),
                step: step.into(),
                slot,
                detail,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn position(&self, trader: &Pubkey, symbol: &str) -> Option<i64> {
        self.traders.get(trader)?.positions.get(symbol).copied()
    }

    /// Reads `trader` again; returns the markets it has positions in.
    pub async fn trader_symbols(&mut self, trader: Pubkey) -> Result<Vec<String>, String> {
        self.refresh(trader).await?;
        Ok(self.traders[&trader].positions.keys().cloned().collect())
    }

    /// Reads `trader` from the chain, then takes off what simulated fills have closed.
    async fn refresh(&mut self, trader: Pubkey) -> Result<(), String> {
        let mut info = self
            .shadow
            .trader(trader)
            .await
            .map_err(|e| format!("couldn't read trader {trader}: {e}"))?;
        for (symbol, p) in info.positions.iter_mut() {
            let closed = self
                .closed
                .get(&(trader, symbol.clone()))
                .copied()
                .unwrap_or(0);
            *p = if *p > 0 {
                (*p - closed).max(0)
            } else {
                (*p + closed).min(0)
            };
        }
        self.traders.insert(trader, info);
        Ok(())
    }

    /// Re-reads every trader with a live auto-protect order, so a position opened on Phoenix
    /// after arming gets a trail at its next mark. Returns the traders it couldn't read.
    pub async fn poll_protected(&mut self) -> Vec<String> {
        let traders: BTreeSet<Pubkey> = self
            .orders
            .iter()
            .filter(|e| {
                !e.view.state.is_terminal() && matches!(e.view.spec, OrderSpec::AutoProtect { .. })
            })
            .map(|e| e.trader)
            .collect();
        let mut failed = Vec::new();
        for t in traders {
            if let Err(e) = self.refresh(t).await {
                failed.push(e);
            }
        }
        failed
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
            if let (OrderSpec::AutoProtect { .. }, Some(t)) =
                (&e.view.spec, self.traders.get(&e.trader))
            {
                out.extend(t.positions.keys().cloned());
            }
            if let (OrderSpec::DrawdownGuard { .. }, Some(t)) =
                (&e.view.spec, self.traders.get(&e.trader))
            {
                out.extend(t.positions.keys().cloned());
            }
        }
        out
    }

    /// Arms `order` against a fresh read of the trader account.
    pub async fn add(&mut self, order: NewOrder, now_ms: u64) -> Result<String, String> {
        let trader: Pubkey = order
            .trader
            .parse()
            .map_err(|_| format!("not a trader account address: {}", order.trader))?;
        self.one_stop_driver(&trader, &order.spec, &order.symbol, true)?;
        self.refresh(trader).await?;
        self.stops_of_others(&trader, &order.spec, &order.symbol)?;
        if self.orders.len() >= MAX_ORDERS {
            let oldest = self
                .orders
                .iter()
                .position(|e| e.view.state.is_terminal())
                .ok_or_else(|| format!("{MAX_ORDERS} orders are live: the order book is full"))?;
            let gone = self.orders.remove(oldest);
            self.out.forget(&gone.view.order_id);
        }
        let id = format!("{}{}", self.id_prefix, self.next_id);
        let machine = machine::build(
            &order.spec,
            &order.symbol,
            &self.traders[&trader],
            self.metadata,
            &id,
            self.backstop_tries,
        )?;
        self.next_id += 1;
        let (mut state, mut detail) = machine.state();
        // An order Ratchet will send for real opens only once its first send lands.
        if self.out.session.is_none() && !order.simulate && self.shadow.is_live(&trader) {
            (state, detail) = (OrderState::Placing, PLACING.into());
        }
        let view = OrderView {
            order_id: id.clone(),
            trader: trader.to_string(),
            symbol: order.symbol,
            spec: order.spec,
            state,
            detail,
            created_ms: now_ms,
            simulate: order.simulate,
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
            live: None,
            waiting: false,
            sent: false,
            quiet: 0,
            memory: None,
            net: None,
            saved_net: None,
        });
        Ok(id)
    }

    /// Refuses a second order that moves the Phoenix stop of a position another order already
    /// moves: each would replace the other's stop.
    fn one_stop_driver(
        &self,
        trader: &Pubkey,
        spec: &OrderSpec,
        symbol: &str,
        count_waiting: bool,
    ) -> Result<(), String> {
        let Some(new) = moves_stop(spec, symbol) else {
            return Ok(());
        };
        for e in &self.orders {
            if &e.trader != trader || e.view.state.is_terminal() || (e.waiting && !count_waiting) {
                continue;
            }
            let Some(old) = moves_stop(&e.view.spec, &e.view.symbol) else {
                continue;
            };
            let shared = match (new.is_empty(), old.is_empty()) {
                (false, false) => match new.iter().find(|s| old.contains(s)) {
                    Some(s) => Some(s),
                    None => continue,
                },
                _ => new.first().or(old.first()),
            };
            let what = match shared {
                Some(s) => format!("This {s} position"),
                None => "This account".into(),
            };
            let from = match e.view.spec {
                OrderSpec::AutoProtect { .. } => "a trailing stop from Auto-protect",
                OrderSpec::Bracket { .. } => "a trailing stop from a bracket",
                OrderSpec::Breakeven { .. } => "a breakeven order that moves its stop",
                OrderSpec::Cross { .. } => "a cross order that places its stop",
                _ => "a trailing stop",
            };
            return Err(format!(
                "{what} already has {from} ({}). Cancel it first: two orders moving one stop on Phoenix would undo each other.",
                e.view.order_id
            ));
        }
        Ok(())
    }

    /// Refuses an order that moves the Phoenix stop of a position holding more than one stop
    /// on chain. Ratchet drives one stop per position (the order takes over the one there),
    /// so the others were placed in Phoenix's UI or by another app, and it would move its
    /// stop next to them.
    fn stops_of_others(
        &self,
        trader: &Pubkey,
        spec: &OrderSpec,
        symbol: &str,
    ) -> Result<(), String> {
        let (Some(moved), Some(info)) = (moves_stop(spec, symbol), self.traders.get(trader)) else {
            return Ok(());
        };
        for (s, stops) in &info.stops {
            if stops.len() < 2 || !(moved.is_empty() || moved.contains(s)) {
                continue;
            }
            let at = |t: u64| {
                self.metadata.get_market_calculator(s).map_or_else(
                    || format!("{t} ticks"),
                    |c| c.ticks_to_price(Ticks::new(t)).to_string(),
                )
            };
            let list: Vec<String> = stops
                .iter()
                .map(|&(i, t)| format!("#{i} at {}", at(t)))
                .collect();
            return Err(format!(
                "This {s} position has {} stops on Phoenix ({}), placed in Phoenix's UI or by \
                 another app. Cancel all but one of them first: Ratchet would move one and leave \
                 the others",
                stops.len(),
                list.join(", ")
            ));
        }
        Ok(())
    }

    pub fn cancel(&mut self, id: &str) -> Result<(), String> {
        let e = self
            .orders
            .iter_mut()
            .find(|e| e.view.order_id == id)
            .ok_or_else(|| format!("no order {id}"))?;
        if e.view.state.is_terminal() {
            return Ok(());
        }
        e.view.state = OrderState::Cancelled;
        e.view.detail = "cancelled".into();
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
        self.now_ms = ts;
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
        self.read_unread_stops().await;
        self.reread_live(ts).await;
        for i in 0..self.orders.len() {
            if self.orders[i].view.state.is_terminal() || self.orders[i].waiting {
                continue;
            }
            self.resend_held(i, tick.slot).await;
            if self.orders[i].view.state.is_terminal() {
                continue;
            }
            let intents = {
                let e = &mut self.orders[i];
                let ctx = Ctx {
                    metadata: self.metadata,
                    marks: &self.marks,
                    positions: &self.traders[&e.trader].positions,
                    take_profits: &self.traders[&e.trader].take_profits,
                    resting: &self.traders[&e.trader].resting,
                    sequences: &self.traders[&e.trader].sequences,
                    health: self.health.get(&e.trader).map(|(_, h)| h),
                    now_ms: self.now_ms,
                };
                e.machine.on_mark(&ctx, tick, mark)
            };
            self.run(i, tick.slot, intents).await;
        }
        self.remember_all();
    }

    /// Saves each order's machine memory and held sends that changed since they were last
    /// saved.
    fn remember_all(&mut self) {
        for e in &mut self.orders {
            // A waiting order hasn't taken back what it saved yet.
            if !e.waiting {
                let net = e
                    .net
                    .as_ref()
                    .filter(|_| !e.view.state.is_terminal())
                    .map(NetFail::saved);
                if net != e.saved_net {
                    self.out.hold(&e.view.order_id, net.as_ref());
                    e.saved_net = net;
                }
            }
            let Some(m) = e.machine.memory() else {
                continue;
            };
            if e.memory.as_ref() != Some(&m) {
                self.out.remember(&e.view.order_id, &m);
                e.memory = Some(m);
            }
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
                    if !matches!(tx, Tx::Close { .. } | Tx::Cancel { .. })
                        && self.unread_stops.contains_key(&order_id)
                    {
                        self.out.send(
                            Some(&trader),
                            Event::Step {
                                order_id,
                                kind,
                                step: "skipped".into(),
                                slot,
                                detail: "waiting to read the stop that landed from chain".into(),
                            },
                        );
                        continue;
                    }
                    if self.landing.contains_key(&trader) {
                        self.out.send(
                            Some(&trader),
                            Event::Step {
                                order_id,
                                kind,
                                step: "skipped".into(),
                                slot,
                                detail: "a live send for this trader is still landing".into(),
                            },
                        );
                        continue;
                    }
                    if let Some(n) = self.orders[i].net.as_mut() {
                        n.held.retain(|(held, _)| !same_send(held, &tx));
                    }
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
                    // Only the live world sends, and never for a simulated order; a demo
                    // session simulates, whoever its trader.
                    let sim = if self.out.session.is_none() && !self.orders[i].view.simulate {
                        let order = crate::persist::SavedOrder {
                            view: self.orders[i].view.clone(),
                            memory: self.orders[i].machine.memory(),
                        };
                        self.shadow.execute_for(&info, &tx, Some(order)).await
                    } else {
                        self.shadow.simulate(&info, &tx).await
                    };
                    self.sims.0 += 1;
                    self.sims.1 += u64::from(!sim.ok);
                    self.orders[i].sent = true;
                    let unsent = self.network(i, &tx, &sim, slot);
                    if sim
                        .live
                        .as_ref()
                        .is_some_and(|l| l.status.as_deref() == Some(super::chain::SENDING))
                    {
                        // Landing runs on its own; `on_landed` carries on from here. The
                        // close stays in flight until then.
                        self.landing.insert(trader, (order_id.clone(), tx, slot));
                        self.out.send(
                            Some(&trader),
                            Event::Step {
                                order_id,
                                kind,
                                step: "sending".into(),
                                slot,
                                detail: "sent for real; waiting for confirmation".into(),
                            },
                        );
                        continue;
                    }
                    if close {
                        self.in_flight.remove(&key);
                    }
                    if unsent {
                        let event = self.sim_event(order_id, &tx, &sim);
                        self.out.send(Some(&trader), event);
                        continue;
                    }
                    if sim.fill.is_some_and(|f| f.base_lots > 0) && self.needs_health(&trader) {
                        self.margin_after_fill(&info, &tx).await;
                    }
                    if self.shadow.is_live(&trader)
                        || sim.live.as_ref().is_some_and(|l| l.status.is_some())
                    {
                        // A live trader's position is the chain's, whatever the simulation
                        // filled: a refused send filled nothing.
                        if let Err(e) = self.refresh(trader).await {
                            eprintln!("after a live send: {e}");
                        }
                    } else {
                        self.apply_fill(&trader, &tx, &sim);
                    }
                    // A simulation of an order that is sent for real is only the check before
                    // sending: the send's own result is its transaction.
                    let check_only = sim.live.is_none()
                        && self.out.session.is_none()
                        && !self.orders[i].view.simulate
                        && self.shadow.is_live(&trader);
                    if !check_only {
                        let event = self.sim_event(order_id, &tx, &sim);
                        self.out.send(Some(&trader), event);
                    }
                    let more = {
                        let e = &mut self.orders[i];
                        let ctx = Ctx {
                            metadata: self.metadata,
                            marks: &self.marks,
                            positions: &self.traders[&trader].positions,
                            take_profits: &self.traders[&trader].take_profits,
                            resting: &self.traders[&trader].resting,
                            sequences: &self.traders[&trader].sequences,
                            health: self.health.get(&trader).map(|(_, h)| h),
                            now_ms: self.now_ms,
                        };
                        e.machine.on_sim(&ctx, &tx, &sim)
                    };
                    if matches!(self.orders[i].live, Some(Unplaced::Not(_))) {
                        break;
                    }
                    queue.extend(more);
                }
            }
        }
        let e = &mut self.orders[i];
        let (mut state, mut detail) = e.machine.state();
        let placing = e.view.state == OrderState::Placing;
        match &e.live {
            Some(Unplaced::Not(why)) if placing => {
                state = OrderState::NotPlaced;
                detail = format!("not placed: {why}");
            }
            Some(Unplaced::Not(why)) => {
                state = OrderState::Error;
                detail = format!(
                    "stopped: a later send wasn't placed: {why}. What it placed before stays on Phoenix"
                );
            }
            Some(Unplaced::GaveUp(why)) => {
                state = OrderState::Error;
                detail = why.clone();
            }
            Some(Unplaced::Waiting(why)) if !state.is_terminal() => {
                detail = why.clone();
                if placing {
                    state = OrderState::Placing;
                }
            }
            _ if !state.is_terminal() && e.net.as_ref().is_some_and(|n| !n.held.is_empty()) => {
                let why = e.net.as_ref().map(|n| n.why.as_str()).unwrap_or_default();
                detail = format!("not sent, {}. Trying again", unsent(why));
                if placing {
                    state = OrderState::Placing;
                }
            }
            _ if placing && !state.is_terminal() && !e.sent => {
                e.quiet += 1;
                if e.quiet < QUIET_TICKS {
                    (state, detail) = (OrderState::Placing, PLACING.into());
                }
            }
            _ => {}
        }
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
            // Never opened: it leaves the order list; its attempt stays in the transactions.
            if state == OrderState::NotPlaced {
                self.out.forget(&e.view.order_id);
            }
        }
    }

    /// What live send `tx` of order `i` left, as `sim` says. Returns whether the network, or
    /// the mark on chain on a send after the order's first, kept it from going out: then the
    /// order tries it again, by itself or from what this holds once its backoff passes, unless
    /// its sends have been kept so for [`GIVE_UP_MS`], when it stops. Any other outcome ends
    /// the order's run of failures. A first send the mark held back is refused, so arming
    /// says why at once.
    fn network(&mut self, i: usize, tx: &Tx, sim: &SimResult, slot: u64) -> bool {
        let Some(out) = sim.live.as_ref() else {
            return false;
        };
        let first = self.orders[i].view.state == OrderState::Placing;
        let held = |w: &Option<String>| w.as_deref().is_some_and(crate::live::held_by_mark);
        if !out.retry || (first && (held(&out.refused) || held(&out.error))) {
            let e = &mut self.orders[i];
            if out.status.as_deref() != Some(super::chain::SENDING) {
                e.net = None;
            }
            if !matches!(tx, Tx::Close { .. }) {
                e.live = Unplaced::of(tx, sim);
            }
            return false;
        }
        let why = out
            .refused
            .clone()
            .or_else(|| out.error.clone())
            .unwrap_or_default();
        let trader = &self.traders[&self.orders[i].trader];
        let symbol = tx.symbol();
        let stop = match trader.stops.get(symbol).and_then(|s| s.first()) {
            Some(&(_, t)) => format!(
                "the stop on Phoenix is still at {}",
                self.metadata.get_market_calculator(symbol).map_or_else(
                    || format!("{t} ticks"),
                    |c| { format!("{}", c.ticks_to_price(Ticks::new(t))) }
                )
            ),
            None => format!("there is no {symbol} stop on Phoenix"),
        };
        let open = match tx {
            Tx::Close { side, .. } => {
                machine::open_lots(trader.positions.get(symbol).copied().unwrap_or(0), *side)
            }
            _ => 0,
        };
        let now = self.now_ms;
        let e = &mut self.orders[i];
        e.live = None;
        let n = e.net.get_or_insert_with(|| NetFail {
            since_ms: now,
            failures: 0,
            due_slot: 0,
            why: String::new(),
            held: Vec::new(),
        });
        n.failures = (n.failures + 1).min(crate::trailing::MAX_BACKOFF);
        n.due_slot = slot + (RETRY_SLOTS << n.failures);
        n.why.clone_from(&why);
        n.held.retain(|(held, _)| !same_send(held, tx));
        if now.saturating_sub(n.since_ms) >= GIVE_UP_MS {
            n.held.clear();
            let failures = match crate::live::held_by_mark(&why) {
                true => format!("trying again, the last time {why}"),
                false => "network failures".into(),
            };
            e.live = Some(Unplaced::GaveUp(format!(
                "stopped after {} minutes of {failures}; {stop}",
                GIVE_UP_MS / 60_000
            )));
        } else if !e.machine.on_unsent(tx, &why) {
            n.held.push((tx.clone(), open));
        }
        true
    }

    /// Sends order `i` again that the network kept from going out, once their backoff has
    /// passed by `slot`. A close goes at the current mark; if its position shrank meanwhile,
    /// the order hears it wasn't sent and sizes it again from the position now.
    async fn resend_held(&mut self, i: usize, slot: u64) {
        let e = &self.orders[i];
        let trader = e.trader;
        let Some(n) = e
            .net
            .as_ref()
            .filter(|n| !n.held.is_empty() && slot >= n.due_slot)
        else {
            return;
        };
        // `run` would skip them now, and they would be lost: they wait for the next mark. A
        // close also waits for a mark of its market, so it never goes at one from before a
        // restart.
        if self.landing.contains_key(&trader)
            || self.unread_stops.contains_key(&e.view.order_id)
            || n.held.iter().any(|(tx, _)| {
                matches!(tx, Tx::Close { .. })
                    && (self.in_flight.contains(&(trader, tx.symbol().to_string()))
                        || !self.marks.contains_key(tx.symbol()))
            })
        {
            return;
        }
        let why = n.why.clone();
        let held = self.orders[i]
            .net
            .as_mut()
            .map(|n| std::mem::take(&mut n.held))
            .unwrap_or_default();
        let mut intents = Vec::new();
        for (tx, open_then) in held {
            let Tx::Close {
                symbol,
                side,
                base_lots,
                mark,
                client_order_id,
            } = tx
            else {
                intents.push(Intent::Tx(tx));
                continue;
            };
            let positions = &self.traders[&trader].positions;
            if machine::open_lots(positions.get(&symbol).copied().unwrap_or(0), side) < open_then {
                let tx = Tx::Close {
                    symbol,
                    side,
                    base_lots,
                    mark,
                    client_order_id,
                };
                let sim = SimResult {
                    error: Some(format!(
                        "not sent, the network failed: {why}; the position has shrunk since"
                    )),
                    ..SimResult::default()
                };
                let e = &mut self.orders[i];
                let ctx = Ctx {
                    metadata: self.metadata,
                    marks: &self.marks,
                    positions,
                    take_profits: &self.traders[&trader].take_profits,
                    resting: &self.traders[&trader].resting,
                    sequences: &self.traders[&trader].sequences,
                    health: self.health.get(&trader).map(|(_, h)| h),
                    now_ms: self.now_ms,
                };
                intents.extend(e.machine.on_sim(&ctx, &tx, &sim));
                continue;
            }
            intents.push(Intent::Tx(Tx::Close {
                mark: self.marks.get(&symbol).copied().unwrap_or(mark),
                symbol,
                side,
                base_lots,
                client_order_id,
            }));
        }
        self.run(i, slot, intents).await;
    }

    /// A live send finished landing: re-read the trader from chain, publish the result and
    /// hand it to its order, as if the simulation had just returned.
    pub async fn on_landed(&mut self, l: super::Landing) {
        let Some((order_id, tx, slot)) = self.landing.remove(&l.trader) else {
            return;
        };
        self.in_flight.remove(&(l.trader, tx.symbol().to_string()));
        let reread = match self.refresh(l.trader).await {
            Ok(()) => true,
            Err(e) => {
                eprintln!("after a live send: {e}");
                false
            }
        };
        let event = self.sim_event(order_id.clone(), &tx, &l.sim);
        self.out.send(Some(&l.trader), event);
        // A cancelled or finished order only hears the result.
        let Some(i) = self
            .orders
            .iter()
            .position(|e| e.view.order_id == order_id && !e.view.state.is_terminal())
        else {
            return;
        };
        self.orders[i].sent = true;
        if self.network(i, &tx, &l.sim, slot) {
            self.run(i, slot, Vec::new()).await;
            self.remember_all();
            return;
        }
        let placed = match &tx {
            Tx::PlaceStop {
                symbol, trigger, ..
            }
            | Tx::PlaceBracket {
                symbol,
                stop: trigger,
                ..
            } if reread && l.sim.live.as_ref().is_some_and(|o| o.landed()) => {
                Some((symbol, *trigger))
            }
            _ => None,
        };
        if let Some((symbol, trigger)) = placed {
            let stop = self
                .traders
                .get(&l.trader)
                .and_then(|t| t.stops.get(symbol))
                .and_then(|s| s.iter().find(|(_, t)| *t == trigger))
                .copied();
            self.orders[i].machine.on_stop_landed(symbol, stop);
        } else if let Tx::PlaceStop {
            symbol, trigger, ..
        }
        | Tx::PlaceBracket {
            symbol,
            stop: trigger,
            ..
        } = &tx
            && !reread
            && l.sim.live.as_ref().is_some_and(|o| o.landed())
        {
            self.unread_stops
                .insert(order_id.clone(), (l.trader, symbol.clone(), *trigger));
        }
        // A send that may still land is neither placed nor failed: telling the order it
        // failed would make it act again (scale-out would close the levels its legs take).
        let more = match self.orders[i].live {
            Some(Unplaced::Waiting(_)) => {
                if let Some(signature) = l.sim.live.as_ref().and_then(|o| o.signature.clone()) {
                    self.maybe_landed
                        .insert(l.trader, (order_id.clone(), tx.clone(), slot, signature));
                }
                Vec::new()
            }
            _ => {
                let e = &mut self.orders[i];
                let ctx = Ctx {
                    metadata: self.metadata,
                    marks: &self.marks,
                    positions: &self.traders[&l.trader].positions,
                    take_profits: &self.traders[&l.trader].take_profits,
                    resting: &self.traders[&l.trader].resting,
                    sequences: &self.traders[&l.trader].sequences,
                    health: self.health.get(&l.trader).map(|(_, h)| h),
                    now_ms: self.now_ms,
                };
                let more = e.machine.on_sim(&ctx, &tx, &l.sim);
                if matches!(self.orders[i].live, Some(Unplaced::Not(_))) {
                    Vec::new()
                } else {
                    more
                }
            }
        };
        self.run(i, slot, more).await;
        self.remember_all();
    }

    /// Reads each live trader with an armed order from chain again, at most every
    /// [`LIVE_READ_EVERY_MS`]: Phoenix's keeper fills stops and take-profit legs without
    /// telling us, and a backstop that closes from an older read would close what the keeper
    /// already did.
    async fn reread_live(&mut self, now: u64) {
        let traders: BTreeSet<Pubkey> = self
            .orders
            .iter()
            .filter(|e| !e.view.state.is_terminal() && self.shadow.is_live(&e.trader))
            .map(|e| e.trader)
            .collect();
        if self
            .maybe_checked_ms
            .is_none_or(|at| now.saturating_sub(at) >= LIVE_READ_EVERY_MS)
        {
            self.maybe_checked_ms = Some(now);
            self.settle_maybe_landed().await;
        }
        for trader in traders {
            if self
                .live_read_ms
                .get(&trader)
                .is_some_and(|at| now.saturating_sub(*at) < LIVE_READ_EVERY_MS)
            {
                continue;
            }
            self.live_read_ms.insert(trader, now);
            if let Err(e) = self.refresh(trader).await {
                eprintln!("live re-read: {e}");
            }
        }
    }

    /// Retries the read for each order whose landed stop wasn't read yet, and gives the order
    /// the stop's index once the read finds it.
    async fn read_unread_stops(&mut self) {
        let pending: Vec<(String, Pubkey)> = self
            .unread_stops
            .iter()
            .map(|(id, (trader, ..))| (id.clone(), *trader))
            .collect();
        for (order_id, trader) in pending {
            if let Err(e) = self.refresh(trader).await {
                eprintln!("reading a landed stop again: {e}");
                continue;
            }
            let (_, symbol, trigger) = self.unread_stops.remove(&order_id).expect("listed above");
            let stop = self.traders[&trader]
                .stops
                .get(&symbol)
                .and_then(|s| s.iter().find(|(_, t)| *t == trigger))
                .copied();
            if let Some(e) = self.orders.iter_mut().find(|e| e.view.order_id == order_id) {
                e.machine.on_stop_landed(&symbol, stop);
            }
        }
    }

    /// Tells each order whose placement may still have landed how it settled, as if it had
    /// just landed (or failed): a stop that landed late is the one its next ratchet replaces.
    async fn settle_maybe_landed(&mut self) {
        let pending: Vec<Pubkey> = self.maybe_landed.keys().copied().collect();
        for trader in pending {
            if self.landing.contains_key(&trader) {
                continue;
            }
            let signature = self.maybe_landed[&trader].3.clone();
            let Some(landed) = self.shadow.resolved(trader, &signature).await else {
                continue;
            };
            let (order_id, tx, slot, signature) =
                self.maybe_landed.remove(&trader).expect("listed above");
            let sim = if landed {
                SimResult {
                    ok: true,
                    live: Some(crate::live::Outcome {
                        signature: Some(signature),
                        status: Some("confirmed".into()),
                        refused: None,
                        error: None,
                        retry: false,
                    }),
                    ..SimResult::default()
                }
            } else {
                let error = format!("{signature} didn't land");
                SimResult {
                    ok: false,
                    error: Some(format!("Live: {error}")),
                    live: Some(crate::live::Outcome {
                        signature: Some(signature),
                        status: Some("failed".into()),
                        refused: None,
                        error: Some(error),
                        retry: false,
                    }),
                    ..SimResult::default()
                }
            };
            self.landing.insert(trader, (order_id, tx, slot));
            Box::pin(self.on_landed(super::Landing { trader, sim })).await;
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
        *self.closed.entry((*trader, symbol.clone())).or_insert(0) += filled;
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
            live: sim
                .live
                .as_ref()
                .map(Into::into)
                .unwrap_or(super::LiveView {
                    simulated: true,
                    ..Default::default()
                }),
        }
    }
}

/// The positions whose Phoenix stop `spec` places or moves (empty: every position on the
/// account), or `None` if it never touches a stop.
fn moves_stop(spec: &OrderSpec, symbol: &str) -> Option<Vec<String>> {
    match spec {
        OrderSpec::Trailing { .. }
        | OrderSpec::Bracket { .. }
        | OrderSpec::Breakeven { .. }
        | OrderSpec::Cross {
            action: super::CrossAction::Stop { .. },
            ..
        } => Some(vec![symbol.to_string()]),
        OrderSpec::AutoProtect { symbols, .. } => Some(symbols.clone().unwrap_or_default()),
        _ => None,
    }
}

/// How often a live trader is read from chain again while it has armed orders: well inside
/// the 20 slots (about 8 s) between a stop crossing and its backstop close.
const LIVE_READ_EVERY_MS: u64 = 2_000;

/// Backstop closes a demo makes before it stops retrying: a replay's position never gets a
/// keeper fill, so without a limit it would retry every 20 slots to the end of the tape.
pub(crate) const DEMO_BACKSTOP_TRIES: u32 = 3;

/// Backstop closes a live order makes before it stops retrying: about 80 s of closes 20 slots
/// apart. Past that the close keeps failing for a reason retrying won't fix (no liquidity
/// inside the limit), and each try is another mainnet simulation.
pub(crate) const LIVE_BACKSTOP_TRIES: u32 = 10;

/// The tape with each market's marks scaled so its first mark is that market's mark now
/// (`today`), rounded to the tick: the recorded moves, at today's prices, so simulations
/// against today's book are priced like the market is. Markets missing from `today` are left
/// as recorded. Prices round to the nearest tick. Returns the tape and each rebased market's
/// factor.
pub(crate) fn rebase(
    tape: &[(u64, MarkTick)],
    today: &BTreeMap<String, f64>,
    metadata: &PhoenixMetadata,
) -> (Vec<(u64, MarkTick)>, BTreeMap<String, f64>) {
    let mut factors = BTreeMap::new();
    for (_, t) in tape {
        if let Some(now) = today.get(&t.symbol)
            && t.mark_price > 0.0
            && *now > 0.0
            && !factors.contains_key(&t.symbol)
        {
            factors.insert(t.symbol.clone(), now / t.mark_price);
        }
    }
    let tape = tape
        .iter()
        .map(|(at, t)| {
            let mut t = t.clone();
            if let (Some(f), Some(c)) = (
                factors.get(&t.symbol),
                metadata.get_market_calculator(&t.symbol),
            ) && let Ok(ticks) = c.price_to_ticks(t.mark_price * f)
            {
                t.mark_price = c.ticks_to_price(ticks);
            }
            (*at, t)
        })
        .collect();
    (tape, factors)
}

/// Where a demo's marks come from, for its `source` step.
pub(crate) fn source_note(
    tape: &[(u64, MarkTick)],
    factors: &BTreeMap<String, f64>,
    metadata: &PhoenixMetadata,
) -> String {
    let recorded = format!(
        "the marks recorded on {} ({})",
        super::DEMO_TAPE_RECORDED,
        super::DEMO_TAPE
    );
    if factors.is_empty() {
        return format!(
            "replaying {recorded} as recorded: no live mark to rebase onto, so closes are priced from the tape and may not fill against today's book"
        );
    }
    let moves: Vec<String> = factors
        .iter()
        .filter_map(|(symbol, f)| {
            let first = tape.iter().find(|(_, t)| &t.symbol == symbol)?.1.mark_price;
            let c = metadata.get_market_calculator(symbol)?;
            let now = c.ticks_to_price(c.price_to_ticks(first * f).ok()?);
            Some(format!("{symbol} {first} → {now} (×{f:.4})"))
        })
        .collect();
    format!(
        "replaying {recorded}, each market's moves rebased onto its mark now: {}",
        moves.join(", ")
    )
}

/// Why a send that will be tried again wasn't sent, after "not sent, ".
pub(crate) fn unsent(why: &str) -> String {
    match crate::live::held_by_mark(why) {
        true => why.to_string(),
        false => format!("the network failed: {why}"),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The cross level on the recording: BTC trades at or below it 4m21s in.
pub(crate) const DEMO_BTC_LEVEL: f64 = 46_100.0;

/// The demo's orders on SOL of `trader`: a 0.20% trailing stop, and closing half the position
/// when BTC trades at or below `btc_level`.
pub(crate) fn demo_orders(trader: &str, btc_level: f64) -> Vec<NewOrder> {
    vec![
        NewOrder {
            simulate: false,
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
            simulate: false,
            trader: trader.to_string(),
            symbol: "SOL".into(),
            spec: OrderSpec::Cross {
                ref_symbol: "BTC".into(),
                direction: super::Direction::Below,
                level: btc_level,
                action: super::CrossAction::Close { close_pct: 50.0 },
            },
        },
    ]
}

/// Replays `tape` through `world`, paced `speed` times faster than recorded, after
/// [`DEMO_LEAD_MS`].
/// `note` says where the marks come from; it goes out first, as a `source` step.
/// An order a demo's visitor arms in their own session, and where its id goes.
pub(crate) type DemoAdd = (
    NewOrder,
    tokio::sync::oneshot::Sender<Result<String, String>>,
);

pub(crate) async fn replay<S: Shadow>(
    mut world: World<S>,
    tape: &[(u64, MarkTick)],
    speed: f64,
    note: String,
    mut adds: mpsc::UnboundedReceiver<DemoAdd>,
) {
    let lead = tokio::time::Instant::now() + Duration::from_millis(DEMO_LEAD_MS);
    wait_adding(&mut world, &mut adds, lead).await;
    world.source(tape.first().map_or(0, |(_, t)| t.slot), note);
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
        let at = start + Duration::from_millis((elapsed as f64 / speed) as u64);
        wait_adding(&mut world, &mut adds, at).await;
        world.on_tick(tick, *arrived).await;
    }
    world.finish();
}

/// Waits until `until`, arming the visitor's orders as they come.
async fn wait_adding<S: Shadow>(
    world: &mut World<S>,
    adds: &mut mpsc::UnboundedReceiver<DemoAdd>,
    until: tokio::time::Instant,
) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(until) => return,
            Some((order, reply)) = adds.recv() => {
                let _ = reply.send(world.add(order, now_ms()).await);
            }
        }
    }
}

/// How often auto-protect re-reads its traders' accounts for positions opened since arming.
const PROTECT_POLL_SECS: u64 = 30;

/// How often orders kept from an earlier run that still wait (for a pending send to settle,
/// or a trader read that failed) try again.
pub(crate) const RESUME_EVERY: Duration = Duration::from_secs(2);

fn subscribe_new<M: MarkSource>(
    symbols: BTreeSet<String>,
    marks: &mut M,
    subscribed: &mut BTreeSet<String>,
    out: &mpsc::Sender<MarkTick>,
) {
    let new: Vec<String> = symbols.difference(subscribed).cloned().collect();
    if new.is_empty() {
        return;
    }
    match marks.subscribe(&new, out.clone()) {
        Ok(()) => subscribed.extend(new),
        Err(e) => eprintln!("pao runtime: mark feed for {new:?} failed: {e}"),
    }
}

/// The runtime thread's loop: commands, live marks, and demo sessions as local tasks. With a
/// store, it first takes back the orders an earlier run kept: each trader's pending send holds
/// it, and its orders arm again from a fresh read once that send settles.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn drive<S: Shadow + 'static, M: MarkSource>(
    shadow: S,
    mut marks: M,
    metadata: &'static PhoenixMetadata,
    demo: DemoConfig,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    tx: broadcast::Sender<Published>,
    views: Views,
    store: Option<Arc<crate::persist::Store>>,
) {
    let shadow = Rc::new(shadow);
    let mut landings = shadow.landings();
    let (tick_tx, mut ticks) = mpsc::channel::<MarkTick>(4096);
    let mut live = World::new(
        shadow.clone(),
        metadata,
        Publisher {
            tx: tx.clone(),
            session: None,
            views: Some(views),
            store: store.clone(),
        },
        "ord-",
    );
    live.limit_backstop(LIVE_BACKSTOP_TRIES);
    let mut subscribed: BTreeSet<String> = BTreeSet::new();
    let mut resuming = false;
    if let Some(store) = &store {
        live.restore(store.runtime());
        resuming = live.resume_ready().await;
        subscribe_new(live.symbols(), &mut marks, &mut subscribed, &tick_tx);
    }
    let mut resume = tokio::time::interval(RESUME_EVERY);
    resume.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Each running demo's trader, and where its visitor's orders go.
    let mut demo_inputs: BTreeMap<String, (String, mpsc::UnboundedSender<DemoAdd>)> =
        BTreeMap::new();
    let mut poll = tokio::time::interval(std::time::Duration::from_secs(PROTECT_POLL_SECS));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            Some(l) = async {
                match &mut landings {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => live.on_landed(l).await,
            _ = resume.tick(), if resuming => {
                resuming = live.resume_ready().await;
                subscribe_new(live.symbols(), &mut marks, &mut subscribed, &tick_tx);
            }
            _ = poll.tick() => {
                for e in live.poll_protected().await {
                    eprintln!("pao runtime: auto-protect poll: {e}");
                }
                let new: Vec<String> = live.symbols().difference(&subscribed).cloned().collect();
                if !new.is_empty() {
                    match marks.subscribe(&new, tick_tx.clone()) {
                        Ok(()) => subscribed.extend(new),
                        Err(e) => eprintln!("pao runtime: mark feed for {new:?} failed: {e}"),
                    }
                }
            }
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
                Some(Cmd::Watch(trader)) => match live.trader_symbols(trader).await {
                    Ok(symbols) => {
                        let new: Vec<String> = symbols.into_iter().filter(|s| !subscribed.contains(s)).collect();
                        if !new.is_empty() {
                            match marks.subscribe(&new, tick_tx.clone()) {
                                Ok(()) => subscribed.extend(new),
                                Err(e) => eprintln!("pao runtime: mark feed for {new:?} failed: {e}"),
                            }
                        }
                    }
                    Err(e) => eprintln!("pao runtime: {e}"),
                },
                Some(Cmd::DemoAdd(session, mut order, reply)) => {
                    demo_inputs.retain(|_, (_, tx)| !tx.is_closed());
                    match demo_inputs.get(&session) {
                        Some((trader, tx)) => {
                            order.trader = trader.clone();
                            order.simulate = true;
                            if let Err(e) = tx.send((order, reply)) {
                                let _ = e.0.1.send(Err("this demo has ended: play it again".into()));
                            }
                        }
                        None => {
                            let _ = reply.send(Err("no such demo running: play it again".into()));
                        }
                    }
                }
                Some(Cmd::Demo(trader, speed, reply)) => {
                    // Unguessable: the id is the visitor's alone, and with it their orders.
                    let session = format!(
                        "demo-{}",
                        solana_keypair::Keypair::new().secret_bytes()[..16]
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<String>()
                    );
                    let trader = trader.unwrap_or_else(|| demo.trader.to_string());
                    let today = marks.latest(&["SOL".to_string(), "BTC".to_string()]).await;
                    let (tape, factors) = rebase(&demo.tape, &today, metadata);
                    let note = source_note(&demo.tape, &factors, metadata);
                    let level = (DEMO_BTC_LEVEL * factors.get("BTC").copied().unwrap_or(1.0)).round();
                    let mut world = World::new(
                        shadow.clone(),
                        metadata,
                        Publisher { tx: tx.clone(), session: Some(session.clone()), views: None, store: None },
                        &format!("{session}-ord-"),
                    );
                    world.limit_backstop(DEMO_BACKSTOP_TRIES);
                    let mut armed = Ok(());
                    for order in demo_orders(&trader, level) {
                        if let Err(e) = world.add(order, now_ms()).await {
                            armed = Err(e);
                            break;
                        }
                    }
                    match armed {
                        Ok(()) => {
                            let (done, ended) = tokio::sync::oneshot::channel();
                            let (add_tx, adds) = mpsc::unbounded_channel();
                            demo_inputs.retain(|_, (_, tx)| !tx.is_closed());
                            demo_inputs.insert(session.clone(), (trader.clone(), add_tx));
                            tokio::task::spawn_local(async move {
                                replay(world, &tape, speed, note, adds).await;
                                let _ = done.send(());
                            });
                            let _ = reply.send(Ok(super::DemoStarted { session_id: session, ended }));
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

/// Whether `a` and `b` are the same kind of send on the same market: a later one replaces an
/// earlier one held to try again.
fn same_send(a: &Tx, b: &Tx) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b) && a.symbol() == b.symbol()
}
