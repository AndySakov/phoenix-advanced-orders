//! The last events of each trader, so a page opened or reloaded later still shows what
//! happened: `GET /api/events?trader=`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::runtime::{Event, Published};

/// Events kept per trader.
pub const KEPT: usize = crate::persist::EVENTS_KEPT;
/// Traders kept; the one with the oldest last event goes first.
const TRADERS: usize = 1_000;

#[derive(Default)]
pub struct History {
    by_trader: BTreeMap<String, VecDeque<(u64, Event)>>,
    /// Where each trader's events are kept for the next run.
    store: Option<Arc<crate::persist::Store>>,
}

/// An event [`History::push`] kept, for the store.
pub struct Kept {
    trader: String,
    at_ms: u64,
    event: Event,
    /// The trader dropped to make room, if one was.
    evicted: Option<String>,
}

impl History {
    /// The events `store` kept; [`keep`] appends every new one there.
    pub fn restored(store: Arc<crate::persist::Store>) -> Self {
        let by_trader = store
            .events()
            .into_iter()
            .map(|(trader, events)| {
                let skip = events.len().saturating_sub(KEPT);
                (trader, events.into_iter().skip(skip).collect())
            })
            .collect();
        Self {
            by_trader,
            store: Some(store),
        }
    }

    /// Keeps `p` if it is about a trader (not a demo session) and isn't a mark. Returns what
    /// it kept, for the store.
    pub fn push(&mut self, p: Published, at_ms: u64) -> Option<Kept> {
        let (Some(trader), None) = (p.trader, p.session) else {
            return None;
        };
        if matches!(p.event, Event::Mark { .. }) {
            return None;
        }
        let mut evicted = None;
        if !self.by_trader.contains_key(&trader) && self.by_trader.len() >= TRADERS {
            let stalest = self
                .by_trader
                .iter()
                .min_by_key(|(_, q)| q.back().map_or(0, |(t, _)| *t))
                .map(|(k, _)| k.clone());
            if let Some(k) = stalest {
                self.by_trader.remove(&k);
                evicted = Some(k);
            }
        }
        let q = self.by_trader.entry(trader.clone()).or_default();
        while q.len() >= KEPT {
            q.pop_front();
        }
        q.push_back((at_ms, p.event.clone()));
        Some(Kept {
            trader,
            at_ms,
            event: p.event,
            evicted,
        })
    }

    /// `trader`'s events, oldest first, each as the stream sends it plus `at_ms`.
    pub fn of(&self, trader: &str) -> Vec<Value> {
        self.by_trader
            .get(trader)
            .into_iter()
            .flatten()
            .map(|(at, e)| {
                let mut v = serde_json::to_value(e).expect("json");
                v["at_ms"] = (*at).into();
                v
            })
            .collect()
    }
}

/// Keeps `p` in `history`, then appends it to the history's store with the lock released.
pub fn keep(history: &Mutex<History>, p: Published, at_ms: u64) {
    let (kept, store) = {
        let mut h = history.lock().expect("lock");
        (h.push(p, at_ms), h.store.clone())
    };
    let (Some(k), Some(store)) = (kept, store) else {
        return;
    };
    if let Some(gone) = k.evicted {
        store.remove_events(&gone);
    }
    store.append_event(&k.trader, k.at_ms, &k.event);
}

/// Keeps every trader event the runtime publishes in `history`.
pub async fn record(
    mut published: tokio::sync::broadcast::Receiver<Published>,
    history: Arc<Mutex<History>>,
) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        match published.recv().await {
            Ok(p) => keep(&history, p, now_ms()),
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(trader: Option<&str>, session: Option<&str>, n: u64) -> Published {
        Published {
            trader: trader.map(str::to_string),
            session: session.map(str::to_string),
            event: Event::Step {
                order_id: "o1".into(),
                kind: "trailing".into(),
                step: "ratcheted".into(),
                slot: n,
                detail: format!("step {n}"),
            },
        }
    }

    #[test]
    fn keeps_a_traders_last_200_events_oldest_first_without_marks_or_demo_events() {
        let mut h = History::default();
        for n in 0..250 {
            h.push(step(Some("T"), None, n), 1_000 + n);
        }
        h.push(step(Some("T"), Some("demo-1"), 999), 5_000);
        h.push(step(None, None, 998), 5_000);
        h.push(
            Published {
                trader: Some("T".into()),
                session: None,
                event: Event::Mark {
                    symbol: "SOL".into(),
                    price: 60.0,
                    slot: 1,
                    ts: 1,
                },
            },
            5_000,
        );
        let got = h.of("T");
        assert_eq!(got.len(), 200);
        assert_eq!(
            got[0],
            serde_json::json!({ "type": "step", "order_id": "o1", "kind": "trailing", "step": "ratcheted", "slot": 50, "detail": "step 50", "at_ms": 1050 })
        );
        assert_eq!(got[199]["slot"], 249);
        assert_eq!(h.of("U"), Vec::<Value>::new());
    }

    #[test]
    fn the_trader_quiet_longest_goes_first_when_full() {
        let mut h = History::default();
        for n in 0..TRADERS as u64 {
            h.push(step(Some(&format!("T{n}")), None, n), 10 + n);
        }
        h.push(step(Some("T0"), None, 0), 1_000_000);
        h.push(step(Some("new"), None, 0), 1_000_001);
        assert_eq!(h.of("T0").len(), 2);
        assert_eq!(h.of("T1"), Vec::<Value>::new());
        assert_eq!(h.of("new").len(), 1);
    }
}

#[cfg(test)]
mod restart {
    use super::*;
    use crate::persist::Store;

    #[test]
    fn a_restart_keeps_each_traders_last_200_events() {
        let dir = crate::persist::test_dir("events");
        let h = Mutex::new(History::restored(Arc::new(Store::open(&dir).unwrap())));
        for n in 0..230 {
            keep(
                &h,
                Published {
                    trader: Some("T".into()),
                    session: None,
                    event: Event::Step {
                        order_id: "ord-1".into(),
                        kind: "trailing".into(),
                        step: "ratcheted".into(),
                        slot: n,
                        detail: format!("step {n}"),
                    },
                },
                1_000 + n,
            );
        }
        let before = h.lock().unwrap().of("T");
        drop(h);
        let h = History::restored(Arc::new(Store::open(&dir).unwrap()));
        assert_eq!(h.of("T"), before);
        assert_eq!(before.len(), 200);
        assert_eq!(before[0]["slot"], 30);
        assert_eq!(before[0]["at_ms"], 1_030);
    }
}
