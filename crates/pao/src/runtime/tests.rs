//! Det replays through a world with a fake shadow: no network, the same events every run.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::OnceLock;

use phoenix_rise::api::PhoenixMetadata;
use solana_pubkey::Pubkey;
use tokio::sync::broadcast;

use super::world::{Publisher, World, demo_orders};
use super::*;
use crate::trailing::PositionSide;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn metadata() -> &'static PhoenixMetadata {
    static M: OnceLock<PhoenixMetadata> = OnceLock::new();
    M.get_or_init(|| {
        crate::executor::metadata_from_json(
            &std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap(),
        )
        .unwrap()
    })
}

fn tape() -> Vec<(u64, MarkTick)> {
    recorded_marks(&std::fs::read(format!("{ROOT}/{DEMO_TAPE}")).unwrap()).unwrap()
}

fn trader() -> Pubkey {
    DEMO_TRADER.parse().unwrap()
}

/// The demo trader as `pao demo` read it on 2026-12-06: SOL long 482 lots, native stop #1
/// at 58.93. Closes fill completely at the mark; every stop placement lands.
struct Fake {
    info: TraderInfo,
    fills: bool,
    sims: RefCell<Vec<Tx>>,
}

impl Fake {
    fn new(fills: bool) -> Self {
        Self {
            info: TraderInfo {
                trader: trader(),
                signer: Pubkey::new_from_array([7; 32]),
                fee_payer: Pubkey::new_from_array([8; 32]),
                subaccount_index: 0,
                positions: BTreeMap::from([("SOL".to_string(), 482)]),
                stops: BTreeMap::from([("SOL".to_string(), vec![(1, 5893)])]),
                entries: BTreeMap::new(),
            },
            fills,
            sims: RefCell::default(),
        }
    }
}

impl Shadow for Fake {
    async fn trader(&self, t: Pubkey) -> anyhow::Result<TraderInfo> {
        anyhow::ensure!(t == self.info.trader, "no account {t}");
        Ok(self.info.clone())
    }

    async fn simulate(&self, _: &TraderInfo, tx: &Tx) -> SimResult {
        self.sims.borrow_mut().push(tx.clone());
        match tx {
            Tx::PlaceStop { trigger, .. } => SimResult {
                ok: true,
                units: Some(52_235),
                stop_after: Some(*trigger),
                ..SimResult::default()
            },
            Tx::Close {
                base_lots, mark, ..
            } if self.fills => SimResult {
                ok: true,
                units: Some(60_000),
                fill: Some(FillLots {
                    base_lots: *base_lots,
                    // SOL: a base lot is 0.01 SOL, a tick 0.01 USDC, a quote lot 1e-6 USDC.
                    quote_lots: base_lots * mark * 100,
                    phoenix_fee: 0,
                    builder_fee: 0,
                }),
                ..SimResult::default()
            },
            Tx::PlaceTakeProfits { legs, .. } if self.fills => SimResult {
                ok: true,
                units: Some(40_000 * legs.len() as u64),
                ..SimResult::default()
            },
            Tx::PlaceTakeProfits { .. } => SimResult {
                ok: false,
                error: Some("FAILED at instruction 0 (fake refusal)".into()),
                ..SimResult::default()
            },
            Tx::Close { .. } => SimResult {
                ok: false,
                units: Some(40_000),
                error: Some("FAILED at instruction 1 TraderCapabilityDenied".into()),
                ..SimResult::default()
            },
        }
    }
}

/// Every event but marks, one line each.
fn render(events: &[Published]) -> Vec<String> {
    events
        .iter()
        .filter_map(|p| match &p.event {
            Event::Mark { .. } => None,
            Event::Step {
                order_id,
                step,
                slot,
                detail,
                ..
            } => Some(format!("{order_id} step {step} @{slot}: {detail}")),
            Event::Sim {
                order_id,
                ok,
                error,
                fill,
                stop_after,
                ..
            } => Some(format!(
                "{order_id} sim ok={ok} fill={:?} stop_after={stop_after:?} error={error:?}",
                fill.as_ref().map(|f| f.lots)
            )),
            Event::Order { order } => Some(format!(
                "{} order {:?}: {}",
                order.order_id, order.state, order.detail
            )),
        })
        .collect()
}

async fn run_demo_world(fake: Fake) -> (Vec<Published>, Vec<Tx>) {
    run_world(fake, None).await
}

async fn run_world(fake: Fake, backstop_tries: Option<u32>) -> (Vec<Published>, Vec<Tx>) {
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
        },
        "o",
    );
    if let Some(n) = backstop_tries {
        world.limit_backstop(n);
    }
    for order in demo_orders(DEMO_TRADER, 46_100.0) {
        world.add(order, 0).await.unwrap();
    }
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    let sims = shadow.sims.borrow().clone();
    (out, sims)
}

#[tokio::test]
async fn the_demo_tape_runs_the_trail_the_cross_and_the_backstop_in_order() {
    let (events, sims) = run_demo_world(Fake::new(true)).await;
    let lines = render(&events);
    for l in &lines {
        println!("{l}");
    }
    assert_eq!(
        lines,
        [
            "o1 order Armed: waiting for the first SOL mark; will ratchet native stop #1 (now at 58.93)",
            "o2 order Armed: when BTC trades at or below 46100, close 50% of the SOL position",
            "o1 step armed @478300601: trailing stop armed at mark 61.87 → native stop 61.74",
            "o1 sim ok=true fill=None stop_after=Some(61.74) error=None",
            "o1 order Armed: native stop at 61.74",
            "o2 step fired @478301825: BTC 46100 crossed 46100 · client order id 0xec145c459a7670c926f4063bc79f2134",
            "o2 step close @478301825: 241 of 482 lots reduce-only at mark 61.78",
            "o2 sim ok=true fill=Some(241) stop_after=None error=None",
            "o2 step done @478301825: done: the SOL position is at or under what the order leaves",
            "o2 order Done: done: the SOL position is at or under what the order leaves",
            "o1 step crossed @478301912: mark 61.73 reached the stop 61.74: Phoenix's keeper fires the native stop (not simulated); backstop due at slot 478301932",
            "o1 order Fired: stop 61.74 crossed at 61.73; backstop due at slot 478301932",
            "o1 step backstop @478301932: the position is still 241 lots 20 slots after the crossing: the engine closes it reduce-only at mark 61.72",
            "o1 sim ok=true fill=Some(241) stop_after=None error=None",
            "o1 step closed @478301932: position flat: nothing left to close",
            "o1 order Done: position flat",
        ]
    );
    assert_eq!(
        sims,
        [
            Tx::PlaceStop {
                symbol: "SOL".into(),
                side: PositionSide::Long,
                trigger: 6174,
                replace: Some(1)
            },
            Tx::Close {
                symbol: "SOL".into(),
                side: PositionSide::Long,
                base_lots: 241,
                mark: 6178,
                client_order_id: 0xec14_5c45_9a76_70c9_26f4_063b_c79f_2134
            },
            Tx::Close {
                symbol: "SOL".into(),
                side: PositionSide::Long,
                base_lots: 241,
                mark: 6172,
                client_order_id: 478_301_932
            },
        ]
    );
}

/// With our builder, whose trader account Phoenix hasn't onboarded, every close fails
/// (`TraderCapabilityDenied`). The saved run over the same tape
/// (`data/shadow/demo-replay-4jFc9m-ours.txt`) simulated 78 transactions: the ratchet, three
/// cross closes and 74 backstop retries, one every 20 slots to the end of the tape.
#[tokio::test]
async fn when_closes_fail_the_cross_gives_up_after_three_and_the_backstop_keeps_retrying() {
    let (events, sims) = run_demo_world(Fake::new(false)).await;
    assert_eq!(sims.len(), 78);
    let lines = render(&events);
    assert!(lines.contains(&"o2 order Error: 3 closes didn't bring the position down to what the order leaves; last: FAILED at instruction 1 TraderCapabilityDenied".to_string()), "{lines:#?}");
    let backstops = lines.iter().filter(|l| l.contains("step backstop")).count();
    assert_eq!(backstops, 74);
    assert!(lines.last().unwrap().starts_with("o1 sim ok=false"));
}

#[test]
fn a_new_order_parses_from_the_contract_shape() {
    let order: NewOrder = serde_json::from_str(
        r#"{"trader":"T","symbol":"SOL","kind":"trailing","params":{"trail_bps":80}}"#,
    )
    .unwrap();
    assert_eq!(
        order.spec,
        OrderSpec::Trailing {
            trail_bps: 80,
            min_step_ticks: 5,
            min_interval_slots: 25,
            backstop_slots: 20
        }
    );
    let cross: NewOrder = serde_json::from_str(
        r#"{"trader":"T","symbol":"SOL","kind":"cross","params":{"ref_symbol":"BTC","direction":"below","level":46100,"action":{"stop_price":61.5}}}"#,
    )
    .unwrap();
    assert_eq!(
        cross.spec,
        OrderSpec::Cross {
            ref_symbol: "BTC".into(),
            direction: Direction::Below,
            level: 46_100.0,
            action: CrossAction::Stop { stop_price: 61.5 }
        }
    );
    let close: CrossAction = serde_json::from_str(r#"{"close_pct":50}"#).unwrap();
    assert_eq!(close, CrossAction::Close { close_pct: 50 });
}

#[test]
fn events_serialize_to_the_contract_shapes() {
    let view = OrderView {
        order_id: "ord-1".into(),
        trader: "T".into(),
        symbol: "SOL".into(),
        spec: OrderSpec::TimeExit {
            at_unix_ms: 1,
            close_pct: 100,
        },
        state: OrderState::Armed,
        detail: "d".into(),
        created_ms: 2,
    };
    assert_eq!(
        serde_json::to_string(&Event::Order { order: view }).unwrap(),
        r#"{"type":"order","order":{"order_id":"ord-1","trader":"T","symbol":"SOL","kind":"time_exit","params":{"at_unix_ms":1,"close_pct":100},"state":"armed","detail":"d","created_ms":2}}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::Mark {
            symbol: "SOL".into(),
            price: 61.87,
            slot: 3,
            ts: 4
        })
        .unwrap(),
        r#"{"type":"mark","symbol":"SOL","price":61.87,"slot":3,"ts":4}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::Sim {
            order_id: "o".into(),
            ok: false,
            units: None,
            error: Some("e".into()),
            fill: None,
            stop_after: None
        })
        .unwrap(),
        r#"{"type":"sim","order_id":"o","ok":false,"units":null,"error":"e","fill":null,"stop_after":null}"#
    );
}

#[test]
fn filters_split_live_traders_from_demo_sessions() {
    let mark = |trader: Option<&str>, session: Option<&str>| Published {
        trader: trader.map(str::to_string),
        session: session.map(str::to_string),
        event: Event::Mark {
            symbol: "SOL".into(),
            price: 1.0,
            slot: 1,
            ts: 1,
        },
    };
    let t = Filter::Trader("A".into());
    assert!(t.matches(&mark(None, None)));
    assert!(t.matches(&mark(Some("A"), None)));
    assert!(!t.matches(&mark(Some("B"), None)));
    assert!(!t.matches(&mark(Some("A"), Some("demo-1"))));
    let s = Filter::Session("demo-1".into());
    assert!(s.matches(&mark(Some("A"), Some("demo-1"))));
    assert!(!s.matches(&mark(None, Some("demo-2"))));
    assert!(!s.matches(&mark(None, None)));
}

type Feed = (Vec<String>, tokio::sync::mpsc::Sender<MarkTick>);

/// Hands the runtime's tick sender back to the test, which plays the live feed.
struct TestMarks(std::sync::mpsc::Sender<Feed>);

impl MarkSource for TestMarks {
    fn subscribe(
        &mut self,
        symbols: &[String],
        out: tokio::sync::mpsc::Sender<MarkTick>,
    ) -> anyhow::Result<()> {
        self.0.send((symbols.to_vec(), out))?;
        Ok(())
    }

    async fn latest(&mut self, _: &[String]) -> BTreeMap<String, f64> {
        BTreeMap::new()
    }
}

fn spawn_runtime() -> (Runtime, std::sync::mpsc::Receiver<Feed>) {
    let (feeds, subscribed) = std::sync::mpsc::channel();
    let demo = DemoConfig {
        tape: std::sync::Arc::new(tape()),
        trader: trader(),
    };
    let rt = Runtime::spawn(
        move || Ok((Fake::new(true), TestMarks(feeds))),
        metadata(),
        demo,
    )
    .unwrap();
    (rt, subscribed)
}

#[tokio::test]
async fn live_orders_are_listed_driven_by_the_feed_and_cancelled() {
    let (rt, subscribed) = spawn_runtime();
    let mut events = rt.subscribe(Filter::Trader(DEMO_TRADER.into()));
    let err = rt
        .add_order(NewOrder {
            trader: DEMO_TRADER.into(),
            symbol: "BTC".into(),
            spec: OrderSpec::Trailing {
                trail_bps: 20,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            },
        })
        .await
        .unwrap_err();
    assert_eq!(err, format!("{DEMO_TRADER} has no BTC position"));
    let err = rt
        .add_order(NewOrder {
            trader: DEMO_TRADER.into(),
            symbol: "SOL".into(),
            spec: OrderSpec::DrawdownGuard { max_loss_usdc: 0.0 },
        })
        .await
        .unwrap_err();
    assert_eq!(err, "max loss must be a positive USDC amount, got 0");
    let [trail, cross] = demo_orders(DEMO_TRADER, 46_100.0).try_into().unwrap();
    assert_eq!(rt.add_order(trail).await.unwrap(), "ord-1");
    let (symbols, feed) = subscribed.recv().unwrap();
    assert_eq!(symbols, ["SOL"]);
    assert_eq!(rt.add_order(cross).await.unwrap(), "ord-2");
    let (symbols, _) = subscribed.recv().unwrap();
    assert_eq!(symbols, ["BTC"]);
    let listed: Vec<(String, OrderState)> = rt
        .list_orders(Some(DEMO_TRADER))
        .into_iter()
        .map(|o| (o.order_id, o.state))
        .collect();
    assert_eq!(
        listed,
        [
            ("ord-1".to_string(), OrderState::Armed),
            ("ord-2".to_string(), OrderState::Armed)
        ]
    );
    assert!(rt.list_orders(Some("someone else")).is_empty());

    feed.send(MarkTick {
        symbol: "SOL".into(),
        slot: 10,
        slot_index: 0,
        mark_price: 61.87,
    })
    .await
    .unwrap();
    let mut seen = Vec::new();
    while seen.len() < 6 {
        seen.push(events.recv().await.unwrap());
    }
    let kinds: Vec<&str> = seen
        .iter()
        .map(|e| match e {
            Event::Mark { .. } => "mark",
            Event::Step { .. } => "step",
            Event::Sim { .. } => "sim",
            Event::Order { .. } => "order",
        })
        .collect();
    assert_eq!(kinds, ["order", "order", "mark", "step", "sim", "order"]);
    assert_eq!(
        rt.list_orders(None)[0].detail,
        "native stop at 61.74".to_string()
    );

    rt.cancel_order("ord-1").await.unwrap();
    assert_eq!(rt.list_orders(None)[0].state, OrderState::Cancelled);
    assert_eq!(
        rt.cancel_order("ord-1").await.unwrap_err(),
        "order ord-1 is already cancelled"
    );
    assert_eq!(
        rt.cancel_order("ord-9").await.unwrap_err(),
        "no order ord-9"
    );
}

#[tokio::test]
async fn a_demo_session_streams_the_replay_to_its_subscribers_only() {
    let (rt, _feeds) = spawn_runtime();
    let mut live = rt.subscribe(Filter::Trader(DEMO_TRADER.into()));
    let err = rt
        .start_demo(Some("11111111111111111111111111111111".into()), 1e5)
        .await
        .unwrap_err();
    assert!(err.starts_with("couldn't read trader"), "{err}");
    let session = rt.start_demo(None, 1e5).await.unwrap();
    assert_eq!(session, "demo-2");
    let mut events = rt.subscribe(Filter::Session(session));
    let mut steps = Vec::new();
    let mut marks = 0;
    while let Some(e) = events.recv().await {
        match e {
            Event::Mark { .. } => marks += 1,
            Event::Step { order_id, step, .. } => steps.push(format!("{order_id} {step}")),
            _ => {}
        }
        if steps.last().is_some_and(|s| s.ends_with("closed")) {
            break;
        }
    }
    assert!(marks > 1000, "{marks}");
    assert_eq!(
        steps,
        [
            "demo-2 source",
            "demo-2-ord-1 armed",
            "demo-2-ord-2 fired",
            "demo-2-ord-2 close",
            "demo-2-ord-2 done",
            "demo-2-ord-1 crossed",
            "demo-2-ord-1 backstop",
            "demo-2-ord-1 closed",
        ]
    );
    assert!(rt.list_orders(None).is_empty());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), live.recv())
            .await
            .is_err()
    );
}

/// The demo against mainnet: reads the demo trader and simulates each transaction. Needs the
/// network; run with `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "network: reads and simulates against mainnet"]
async fn mainnet_demo_simulates_against_the_live_account() {
    crate::init_tls();
    std::env::set_current_dir(ROOT).unwrap();
    let rt = Runtime::mainnet(crate::executor::our_builder()).unwrap();
    let session = rt.start_demo(None, 40.0).await.unwrap();
    let mut events = rt.subscribe(Filter::Session(session));
    let mut sims = 0;
    while let Some(e) = events.recv().await {
        if matches!(e, Event::Mark { .. }) {
            continue;
        }
        println!("{}", serde_json::to_string(&e).unwrap());
        if matches!(e, Event::Sim { .. }) {
            sims += 1;
        }
        if sims == 5 {
            break;
        }
    }
}

/// A SOL short of 482 on the demo tape (SOL 61.87 down to 61.69) with a two-level ladder:
/// half at 61.80, a quarter at 61.72. Each level fires once and closes its chunk of the 482.
#[tokio::test]
async fn a_scale_out_ladder_takes_each_level_once_on_the_demo_tape() {
    let mut fake = Fake::new(true);
    fake.info.positions.insert("SOL".into(), -482);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
        },
        "o",
    );
    let order: NewOrder = serde_json::from_str(&format!(
        r#"{{"trader":"{DEMO_TRADER}","symbol":"SOL","kind":"scale_out","params":{{"levels":[{{"price":61.72,"pct":25}},{{"price":61.80,"pct":50}}]}}}}"#
    ))
    .unwrap();
    world.add(order, 0).await.unwrap();
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    let mut events = Vec::new();
    while let Ok(p) = rx.try_recv() {
        events.push(p);
    }
    let lines: Vec<String> = render(&events)
        .into_iter()
        .map(|l| match l.split_once(" · client order id") {
            Some((head, _)) => head.to_string(),
            None => l,
        })
        .collect();
    for l in &lines {
        println!("{l}");
    }
    let sims = shadow.sims.borrow().clone();
    assert_eq!(
        sims[0],
        Tx::PlaceTakeProfits {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            legs: vec![(6180, 241), (6172, 120)],
        }
    );
    let closes: Vec<u64> = sims[1..]
        .iter()
        .map(|t| match t {
            Tx::Close {
                base_lots, side, ..
            } => {
                assert_eq!(*side, PositionSide::Short);
                *base_lots
            }
            other => panic!("{other:?}"),
        })
        .collect();
    // Phoenix's keeper isn't simulated, so each backstop closes the whole chunk.
    assert_eq!(closes, [241, 120]);
    assert!(lines.contains(&"o1 step crossed @478301632: Phoenix's keeper fills the native leg for level 1 (not simulated); backstop due at slot 478301652".to_string()));
    assert_eq!(
        lines.first().unwrap(),
        "o1 order Armed: take profit on the SOL short of 482 lots: 241 lots at 61.8, 120 lots at 61.72"
    );
    assert_eq!(
        lines.last().unwrap(),
        "o1 order Done: done: every level taken; 121 SOL lots left"
    );
    assert_eq!(lines.iter().filter(|l| l.contains("step fired")).count(), 2);
}

#[tokio::test]
async fn a_scale_out_over_a_hundred_percent_is_refused_at_arming() {
    let (tx, _rx) = broadcast::channel(16);
    let mut world = World::new(
        Rc::new(Fake::new(true)),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
        },
        "o",
    );
    let order: NewOrder = serde_json::from_str(&format!(
        r#"{{"trader":"{DEMO_TRADER}","symbol":"SOL","kind":"scale_out","params":{{"levels":[{{"price":62.0,"pct":60}},{{"price":63.0,"pct":50}}]}}}}"#
    ))
    .unwrap();
    assert_eq!(
        world.add(order, 0).await.unwrap_err(),
        "scale-out refused: OverHundred"
    );
}

#[tokio::test]
async fn a_demo_stops_the_backstop_after_three_closes_that_leave_the_position_open() {
    let (events, sims) = run_world(Fake::new(false), Some(world::DEMO_BACKSTOP_TRIES)).await;
    // The ratchet, three cross closes, three backstop closes.
    assert_eq!(sims.len(), 7);
    let lines = render(&events);
    assert_eq!(
        lines.last().unwrap(),
        "o1 order Error: the backstop closed 3 times and the position is still 482 lots: this demo stops retrying here (a live order keeps retrying every 20 slots)"
    );
}

#[test]
fn rebasing_moves_the_recorded_marks_onto_todays_prices() {
    let today = BTreeMap::from([("SOL".to_string(), 59.02), ("BTC".to_string(), 46_382.0)]);
    let (rebased, factors) = world::rebase(&tape(), &today, metadata());
    assert_eq!(factors.keys().collect::<Vec<_>>(), ["BTC", "SOL"]);
    let sol: Vec<f64> = rebased
        .iter()
        .filter(|(_, t)| t.symbol == "SOL")
        .map(|(_, t)| t.mark_price)
        .collect();
    assert_eq!(sol[0], 59.02);
    // The recorded low, 61.69: 61.69 * 59.02 / 61.87 = 58.848..., the nearest tick 58.85.
    assert_eq!(sol.iter().copied().fold(f64::MAX, f64::min), 58.85);
    assert_eq!(rebased.len(), tape().len());
    assert_eq!(
        world::source_note(&tape(), &factors, metadata()),
        "replaying the marks recorded on 2026-12-06 (data/marks/sol-btc-fresh-600s.det), each market's moves rebased onto its mark now: BTC 46179 → 46382 (×1.0044), SOL 61.87 → 59.02 (×0.9539). Simulations run against today's accounts and book. Shadow mode: nothing is sent"
    );
    let (same, none) = world::rebase(&tape(), &BTreeMap::new(), metadata());
    assert!(none.is_empty());
    assert_eq!(same, tape());
}

/// When the legs can't be placed the ladder falls back to IOCs at each level, and after three
/// closes that don't fill it stops with the simulation's error.
#[tokio::test]
async fn a_scale_out_whose_legs_are_refused_takes_profit_with_iocs() {
    let mut fake = Fake::new(false);
    fake.info.positions.insert("SOL".into(), -482);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
        },
        "o",
    );
    let order: NewOrder = serde_json::from_str(&format!(
        r#"{{"trader":"{DEMO_TRADER}","symbol":"SOL","kind":"scale_out","params":{{"levels":[{{"price":61.80,"pct":50}}]}}}}"#
    ))
    .unwrap();
    world.add(order, 0).await.unwrap();
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    let mut events = Vec::new();
    while let Ok(p) = rx.try_recv() {
        events.push(p);
    }
    let lines = render(&events);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("step legs_refused") && l.contains("taking profit with IOCs")),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("step crossed")),
        "{lines:#?}"
    );
    let sims = shadow.sims.borrow().clone();
    assert!(matches!(sims[0], Tx::PlaceTakeProfits { .. }));
    assert_eq!(sims.len(), 4, "the placement and three closes");
    assert_eq!(
        lines.last().unwrap(),
        "o1 order Error: 3 closes didn't take the level's lots; last: FAILED at instruction 1 TraderCapabilityDenied"
    );
}

/// The demo trader's 482-lot SOL long with an entry of 62.00 (virtual quote lots
/// -482 * 6,200 ticks * 100), and a guard at 1 USDC: it trips at the first SOL mark at or
/// under 61.79. The tape goes from above that straight to 61.78 at slot 478301813, where
/// 482 * (6,178 - 6,200) * 100 = -1,060,400 quote lots.
async fn run_guard_world(fills: bool) -> (Vec<String>, Vec<Tx>) {
    let mut fake = Fake::new(fills);
    fake.info.entries = BTreeMap::from([("SOL".to_string(), -298_840_000)]);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
        },
        "g",
    );
    assert!(world.symbols().is_empty());
    world
        .add(
            NewOrder {
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::DrawdownGuard { max_loss_usdc: 1.0 },
            },
            0,
        )
        .await
        .unwrap();
    // Account level: the guard subscribes to every market the trader holds.
    assert_eq!(world.symbols(), ["SOL".to_string()].into());
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    let sims = shadow.sims.borrow().clone();
    (render(&out), sims)
}

#[tokio::test]
async fn the_guard_closes_the_position_when_the_loss_reaches_the_limit() {
    let (lines, sims) = run_guard_world(true).await;
    let progress: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("of the limit used"))
        .collect();
    assert_eq!(
        progress.first().map(|s| s.as_str()),
        Some(
            "g1 order Armed: unrealized PnL -0.63 USDC from entry prices in the trader account, funding not counted; trips at -1.00 (62% of the limit used)"
        )
    );
    let lines: Vec<&String> = lines
        .iter()
        .filter(|l| !l.contains("of the limit used"))
        .collect();
    assert_eq!(
        lines,
        [
            "g1 order Armed: watching 1 position(s) on this trader; closes all of them reduce-only when unrealized loss reaches 1 USDC",
            "g1 step tripped @478301813: tripped at slot 478301813: unrealized PnL -1.06 USDC reached -1.00; closing 1 position(s) reduce-only",
            "g1 step close @478301813: 482 SOL lots (Long) reduce-only at mark 61.78",
            "g1 sim ok=true fill=Some(482) stop_after=None error=None",
            "g1 step done @478301813: done: every position on the trader is closed",
            "g1 order Done: done: every position on the trader is closed",
        ]
    );
    let guard = crate::orders::guard::DrawdownGuard::new("g1", 1, false).unwrap();
    assert_eq!(
        sims,
        [Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            base_lots: 482,
            mark: 6178,
            client_order_id: guard.client_order_id(0),
        }]
    );
}

#[tokio::test]
async fn when_its_closes_fail_the_guard_stops_after_three_with_an_error() {
    let (lines, sims) = run_guard_world(false).await;
    assert_eq!(sims.len(), 3);
    assert_eq!(
        lines.last().map(String::as_str),
        Some("g1 order Error: 3 closes of SOL didn't flatten it; the guard stopped")
    );
}

/// A guard on a real trader against mainnet and the live feed, with the stand-in builder so
/// a close can pay its fee. `jEvUqW…` held a 26,326-lot SOL long at about -13,870 USDC
/// unrealized on 2026-12-08, so a 13,000 USDC limit trips on the first marks. Run with
/// `cargo test -p pao --lib runtime::tests::mainnet_guard -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "network: reads, streams live marks and simulates against mainnet"]
async fn mainnet_guard_trips_and_closes_a_real_position() {
    crate::init_tls();
    std::env::set_current_dir(ROOT).unwrap();
    let rt = Runtime::mainnet(crate::executor::stand_in_builder()).unwrap();
    let trader = "jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j";
    let mut events = rt.subscribe(Filter::Trader(trader.into()));
    rt.add_order(NewOrder {
        trader: trader.into(),
        symbol: "SOL".into(),
        spec: OrderSpec::DrawdownGuard {
            max_loss_usdc: 13_000.0,
        },
    })
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    while let Ok(Some(e)) = tokio::time::timeout_at(deadline, events.recv()).await {
        if matches!(e, Event::Mark { .. }) {
            continue;
        }
        println!("{}", serde_json::to_string(&e).unwrap());
        if let Event::Order { order } = &e
            && order.state.is_terminal()
        {
            break;
        }
    }
}
