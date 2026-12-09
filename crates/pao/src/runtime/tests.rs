//! Det replays through a world with a fake shadow: no network, the same events every run.

use std::collections::BTreeMap;
use std::rc::Rc;

use tokio::sync::broadcast;

use super::testing::*;
use super::world::{Publisher, World, demo_orders};
use super::*;
use crate::trailing::PositionSide;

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
            store: None,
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

/// When every close fails. The saved run over the same tape
/// (`data/shadow/demo-replay-4jFc9m-ours.txt`, from before Phoenix onboarded our builder, when
/// closes failed `TraderCapabilityDenied`) simulated 78 transactions: the ratchet, three cross
/// closes and 74 backstop retries, one every 20 slots to the end of the tape.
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
    assert_eq!(close, CrossAction::Close { close_pct: 50.0 });
}

#[test]
fn events_serialize_to_the_contract_shapes() {
    let view = OrderView {
        simulate: false,
        order_id: "ord-1".into(),
        trader: "T".into(),
        symbol: "SOL".into(),
        spec: OrderSpec::TimeExit {
            at_unix_ms: 1,
            close_pct: 100.0,
        },
        state: OrderState::Armed,
        detail: "d".into(),
        created_ms: 2,
    };
    assert_eq!(
        serde_json::to_string(&Event::Order { order: view }).unwrap(),
        r#"{"type":"order","order":{"order_id":"ord-1","trader":"T","symbol":"SOL","kind":"time_exit","params":{"at_unix_ms":1,"close_pct":100.0},"state":"armed","detail":"d","created_ms":2,"simulate":false}}"#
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
            stop_after: None,
            live: Default::default(),
        })
        .unwrap(),
        r#"{"type":"sim","order_id":"o","ok":false,"units":null,"error":"e","fill":null,"stop_after":null}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::Sim {
            order_id: "o".into(),
            ok: true,
            units: Some(5),
            error: None,
            fill: None,
            stop_after: None,
            live: LiveView {
                simulated: false,
                live: Some(true),
                signature: Some("sig".into()),
                status: Some("confirmed".into()),
                refused: None,
            },
        })
        .unwrap(),
        r#"{"type":"sim","order_id":"o","ok":true,"units":5,"error":null,"fill":null,"stop_after":null,"live":true,"signature":"sig","status":"confirmed"}"#
    );
}

/// A trader stream that falls behind gets the current state of the trader's orders again
/// before the events it can still read, so a missed `order` change can't stay on screen.
#[tokio::test]
async fn a_trader_stream_that_falls_behind_gets_its_orders_state_again() {
    let (tx, rx) = broadcast::channel(2);
    let order: OrderView = serde_json::from_str(&format!(
        r#"{{"order_id":"ord-1","trader":"{DEMO_TRADER}","symbol":"SOL","kind":"trailing","params":{{"trail_bps":20}},"state":"fired","detail":"stop crossed","created_ms":5}}"#
    ))
    .unwrap();
    let other: OrderView = serde_json::from_str(
        r#"{"order_id":"ord-2","trader":"someone-else","symbol":"SOL","kind":"trailing","params":{"trail_bps":20},"state":"armed","detail":"","created_ms":6}"#,
    )
    .unwrap();
    let views: Views = Arc::new(Mutex::new(BTreeMap::from([
        ("ord-1".to_string(), order.clone()),
        ("ord-2".to_string(), other),
    ])));
    let mut sub = Subscription {
        rx,
        filter: Filter::Trader(DEMO_TRADER.into()),
        ended: false,
        views,
        resync: Default::default(),
    };
    for slot in 1..=4 {
        tx.send(Published {
            trader: None,
            session: None,
            event: Event::Mark {
                symbol: "SOL".into(),
                price: 59.0,
                slot,
                ts: 0,
            },
        })
        .unwrap();
    }
    assert_eq!(sub.recv().await, Some(Event::Order { order }));
    let Some(Event::Mark { slot, .. }) = sub.recv().await else {
        panic!("expected a mark");
    };
    assert_eq!(slot, 3);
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

/// A live order whose backstop closes keep failing stops after `LIVE_BACKSTOP_TRIES` closes
/// instead of simulating one every 20 slots for good.
#[tokio::test]
async fn a_live_backstop_stops_after_ten_failed_closes() {
    let (rt, subscribed) = spawn_runtime_with(false);
    let mut events = rt.subscribe(Filter::Trader(DEMO_TRADER.into()));
    let [trail, _] = demo_orders(DEMO_TRADER, 46_100.0).try_into().unwrap();
    rt.add_order(trail).await.unwrap();
    let (_, feed) = subscribed.recv().unwrap();
    let marks = [(10, 61.87), (100, 61.73)]
        .into_iter()
        .chain((0..12).map(|k| (120 + 20 * k, if k % 2 == 0 { 61.72 } else { 61.73 })));
    for (slot, mark_price) in marks {
        feed.send(MarkTick {
            symbol: "SOL".into(),
            slot,
            slot_index: 0,
            mark_price,
        })
        .await
        .unwrap();
    }
    let mut closes = 0;
    let detail = loop {
        let e = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
            .await
            .expect("the order should stop")
            .unwrap();
        match e {
            Event::Step { step, .. } if step == "backstop" => closes += 1,
            Event::Order { order } if order.state == OrderState::Error => break order.detail,
            _ => {}
        }
    };
    assert_eq!(closes, world::LIVE_BACKSTOP_TRIES);
    assert_eq!(
        detail,
        "the backstop closed 10 times, 20 slots apart, and the position is still 482 lots: the engine stops retrying"
    );
}

#[tokio::test]
async fn live_orders_are_listed_driven_by_the_feed_and_cancelled() {
    let (rt, subscribed) = spawn_runtime();
    let mut events = rt.subscribe(Filter::Trader(DEMO_TRADER.into()));
    let err = rt
        .add_order(NewOrder {
            simulate: false,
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
            simulate: false,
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
    rt.cancel_order("ord-1").await.unwrap();
    assert_eq!(rt.list_orders(None)[0].state, OrderState::Cancelled);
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
    let started = rt.start_demo(None, 1e5).await.unwrap();
    assert!(
        started.session_id.starts_with("demo-"),
        "{}",
        started.session_id
    );
    let sid = started.session_id.clone();
    let mut events = rt.subscribe(Filter::Session(started.session_id));
    let mut steps = Vec::new();
    let mut marks = 0;
    while let Some(e) = events.recv().await {
        match e {
            Event::Mark { .. } => marks += 1,
            Event::Step { order_id, step, .. } => {
                steps.push(format!("{order_id} {step}").replace(&sid, "demo"))
            }
            _ => {}
        }
    }
    assert!(marks > 1000, "{marks}");
    assert_eq!(
        steps,
        [
            "demo source",
            "demo-ord-1 armed",
            "demo-ord-2 fired",
            "demo-ord-2 close",
            "demo-ord-2 done",
            "demo-ord-1 crossed",
            "demo-ord-1 backstop",
            "demo-ord-1 closed",
            "demo end",
        ]
    );
    started.ended.await.unwrap();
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
    let started = rt.start_demo(None, 40.0).await.unwrap();
    let mut events = rt.subscribe(Filter::Session(started.session_id));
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
    fake.info.get_mut().positions.insert("SOL".into(), -482);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
            store: None,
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
            cancel: Vec::new(),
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
    assert!(lines.contains(&"o1 step crossed @478301632: live, Phoenix's keeper would fill the native leg for level 1 (not simulated); backstop due at slot 478301652".to_string()));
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
            store: None,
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
        "o1 order Error: the backstop closed 3 times, 20 slots apart, and the position is still 482 lots: the engine stops retrying"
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
        "replaying the marks recorded on 2026-12-06 (data/marks/sol-btc-fresh-600s.det), each market's moves rebased onto its mark now: BTC 46179 → 46382 (×1.0044), SOL 61.87 → 59.02 (×0.9539)"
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
    fake.info.get_mut().positions.insert("SOL".into(), -482);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
            store: None,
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

async fn run_protect_world(spec: OrderSpec, entries: &[(&str, i64)]) -> (Vec<String>, Vec<Tx>) {
    let mut fake = Fake::new(true);
    let read = fake.info.get_mut();
    read.entries = entries
        .iter()
        .map(|(s, v)| (s.to_string(), (read.positions[*s], *v)))
        .collect();
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "p",
    );
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec,
            },
            0,
        )
        .await
        .unwrap();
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
async fn auto_protect_arms_the_runtime_trail_on_the_traders_position() {
    let (lines, sims) = run_protect_world(
        OrderSpec::AutoProtect {
            trail_bps: 30,
            symbols: None,
        },
        &[],
    )
    .await;
    assert_eq!(
        lines,
        [
            "p1 order Armed: 1 open position(s); arms a 0.3% trailing stop on each at its first mark",
            "p1 step guarding @478300601: SOL Long: trailing stop arms at the next SOL mark",
            "p1 step armed @478300601: trailing stop armed at mark 61.87 → native stop 61.68",
            "p1 sim ok=true fill=None stop_after=Some(61.68) error=None",
            "p1 order Armed: SOL: native stop at 61.68",
        ]
    );
    assert_eq!(
        sims,
        [Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            trigger: 6168,
            replace: Some(1),
        }]
    );
}

#[tokio::test]
async fn breakeven_moves_the_stop_to_entry_once_the_trigger_is_reached() {
    // Entry 60.00: 482 lots of 0.01 SOL cost 289.20 USDC. +2% is 61.20; the tape opens at 61.87.
    let (lines, sims) = run_protect_world(
        OrderSpec::Breakeven {
            trigger_profit_pct: 2.0,
        },
        &[("SOL", -289_200_000)],
    )
    .await;
    assert_eq!(
        lines,
        [
            "p1 order Armed: moves the SOL stop to entry 60 once the mark reaches 61.2 (+2%)",
            "p1 step moved @478300601: mark 61.87 reached the trigger: stop → entry 60",
            "p1 sim ok=true fill=None stop_after=Some(60.0) error=None",
            "p1 order Done: native stop at entry 60",
        ]
    );
    assert_eq!(
        sims,
        [Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            trigger: 6000,
            replace: Some(1),
        }]
    );
}

#[tokio::test]
async fn breakeven_is_refused_without_an_entry_price() {
    let shadow = Rc::new(Fake::new(true));
    let (tx, _rx) = broadcast::channel(16);
    let mut world = World::new(
        shadow,
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "p",
    );
    let err = world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::Breakeven {
                    trigger_profit_pct: 2.0,
                },
            },
            0,
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "the SOL position has no entry price to move the stop to"
    );
}

async fn run_orders(fake: Fake, orders: Vec<OrderSpec>) -> (Vec<Published>, Vec<Tx>) {
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
            store: None,
        },
        "o",
    );
    for spec in orders {
        let order = NewOrder {
            simulate: false,
            trader: DEMO_TRADER.into(),
            symbol: "SOL".into(),
            spec,
        };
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

/// When the demo tape's first mark arrived (2026-12-06 19:31:48.680 UTC).
const TAPE_START_MS: i64 = 1_796_585_508_680;

#[tokio::test]
async fn a_bracket_takes_profit_then_the_backstop_closes_and_its_legs_are_cancelled() {
    let bracket = OrderSpec::Bracket {
        trail_bps: 20,
        take_profit_price: 61.88,
    };
    let (events, sims) = run_orders(Fake::new(true), vec![bracket]).await;
    assert_eq!(
        render(&events),
        [
            "o1 order Armed: waiting for the first SOL mark; take-profit at 61.88, replacing native stop #1",
            "o1 step armed @478300601: bracket armed at mark 61.87 → one native order: stop leg 61.74, take-profit leg 61.88",
            "o1 sim ok=true fill=None stop_after=Some(61.74) error=None",
            "o1 order Armed: stop leg 61.74, take-profit leg 61.88",
            "o1 step take_profit @478300609: mark 61.88 reached the take-profit leg 61.88: Phoenix's keeper fires it and retires the stop leg (not simulated); backstop due at slot 478300629",
            "o1 order Fired: take-profit leg 61.88 reached at 61.88",
            "o1 step backstop @478300629: the position is still 482 lots 20 slots after the leg fired: the engine closes it reduce-only at mark 61.88",
            "o1 sim ok=true fill=Some(482) stop_after=None error=None",
            "o1 step cancel_legs @478300629: position flat: the engine cancels any leg still active (shadow mode: the bracket never landed, so nothing to send)",
            "o1 step closed @478300629: position flat: the bracket is done",
            "o1 order Done: position flat",
        ]
    );
    assert_eq!(
        sims[0],
        Tx::PlaceBracket {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            stop: 6174,
            take_profit: 6188,
            replace: Some(1),
        }
    );
    assert_eq!(sims.len(), 2);
}

#[tokio::test]
async fn a_bracket_whose_stop_crosses_first_never_takes_profit() {
    let bracket = OrderSpec::Bracket {
        trail_bps: 20,
        take_profit_price: 62.5,
    };
    let (events, _) = run_orders(Fake::new(true), vec![bracket]).await;
    let lines = render(&events);
    assert!(
        lines.contains(&"o1 step crossed @478301912: mark 61.73 reached the stop leg 61.74: Phoenix's keeper fires it and retires the take-profit leg (not simulated); backstop due at slot 478301932".to_string()),
        "{lines:#?}"
    );
    assert!(!lines.iter().any(|l| l.contains("step take_profit")));
    assert_eq!(lines.last().unwrap(), "o1 order Done: position flat");
}

#[tokio::test]
async fn a_bracket_with_its_take_profit_below_a_longs_mark_is_an_error_at_the_first_mark() {
    let bracket = OrderSpec::Bracket {
        trail_bps: 20,
        take_profit_price: 61.0,
    };
    let (events, sims) = run_orders(Fake::new(true), vec![bracket]).await;
    assert!(sims.is_empty());
    assert!(render(&events).contains(
        &"o1 order Error: couldn't arm at mark 61.87: the take-profit is at or through the mark"
            .to_string()
    ));
}

#[tokio::test]
async fn a_time_exit_closes_its_share_once_at_its_time() {
    let exit = OrderSpec::TimeExit {
        at_unix_ms: TAPE_START_MS + 60_000,
        close_pct: 50.0,
    };
    let (events, sims) = run_orders(Fake::new(true), vec![exit]).await;
    assert_eq!(
        render(&events),
        [
            "o1 order Armed: closes 50% reduce-only at 2026-12-06 19:32:48 UTC",
            "o1 step fired @478300881: it is 2026-12-06 19:32:48 UTC: close 50% of the SOL position reduce-only, client order id 0x3a2fe802871ce3c10ed802661bd7da44",
            "o1 step close @478300881: close 241 of 482 lots reduce-only at mark 61.85",
            "o1 sim ok=true fill=Some(241) stop_after=None error=None",
            "o1 order Fired: fired at 2026-12-06 19:32:48 UTC",
            "o1 step done @478300882: done: closed 50%",
            "o1 order Done: done: closed 50%",
        ]
    );
    assert_eq!(
        sims,
        [Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            base_lots: 241,
            mark: 6185,
            client_order_id: 0x3a2f_e802_871c_e3c1_0ed8_0266_1bd7_da44,
        }]
    );
}

/// A time exit closing half of `fake`'s 482-lot SOL long; the position the runtime holds after.
async fn position_after_a_half_close(fake: Fake) -> Option<i64> {
    let (tx, _rx) = broadcast::channel(1 << 16);
    let mut world = World::new(
        Rc::new(fake),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "o",
    );
    let exit = OrderSpec::TimeExit {
        at_unix_ms: TAPE_START_MS + 60_000,
        close_pct: 50.0,
    };
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: exit,
            },
            0,
        )
        .await
        .unwrap();
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    world.position(&DEMO_TRADER.parse().unwrap(), "SOL")
}

#[tokio::test]
async fn a_live_close_that_lands_takes_the_position_from_chain_not_the_simulated_fill() {
    // Shadow: the simulated fill of 241 moves the tracked position.
    assert_eq!(
        position_after_a_half_close(Fake::new(true)).await,
        Some(241)
    );
    // Live: the simulation said 241 would fill; the chain shows 200 left after the send.
    let live = Fake {
        chain_after: Some(200),
        ..Fake::new(true)
    };
    assert_eq!(position_after_a_half_close(live).await, Some(200));
}

/// A live send that is still landing doesn't hold up the runtime: every later tick is
/// handled, the trader's other transactions are skipped while it lands, and when the result
/// arrives the order carries on from the chain's position.
#[tokio::test]
async fn a_live_send_lands_off_the_tick_loop_and_its_result_comes_back_as_events() {
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let fake = Rc::new(Fake {
        sending: true,
        ..Fake::new(true)
    });
    let mut world = World::new(
        fake.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "o",
    );
    for spec in [
        OrderSpec::TimeExit {
            at_unix_ms: TAPE_START_MS + 60_000,
            close_pct: 50.0,
        },
        OrderSpec::TimeExit {
            at_unix_ms: TAPE_START_MS + 120_000,
            close_pct: 100.0,
        },
    ] {
        world
            .add(
                NewOrder {
                    simulate: false,
                    trader: DEMO_TRADER.into(),
                    symbol: "SOL".into(),
                    spec,
                },
                0,
            )
            .await
            .unwrap();
    }
    let tape = tape();
    let ticks = tape.len();
    for (arrived, tick) in &tape {
        world.on_tick(tick, *arrived).await;
    }
    let mut events = Vec::new();
    while let Ok(p) = rx.try_recv() {
        events.push(p);
    }
    let lines = render(&events);
    // Ticks kept being handled while the first close was landing: marks right to the end of
    // the tape come after the `sending` step, and the second order's close was skipped.
    let sending = events
        .iter()
        .position(|p| matches!(&p.event, Event::Step { step, .. } if step == "sending"))
        .expect("a sending step");
    let marks_after = events[sending..]
        .iter()
        .filter(|p| matches!(p.event, Event::Mark { .. }))
        .count();
    assert!(marks_after > 1_000, "{marks_after} of {ticks}");
    assert!(
        lines.contains(
            &"o1 step sending @478300881: sent for real; waiting for confirmation".to_string()
        ),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("o2 step skipped")
            && l.ends_with("a live send for this trader is still landing")),
        "{lines:#?}"
    );
    assert_eq!(fake.sims.borrow().len(), 1, "one send, nothing else");
    assert!(!lines.iter().any(|l| l.starts_with("o1 sim")));

    // The landing finishes: the chain now shows 241 lots, and o1 completes.
    fake.info.borrow_mut().positions.insert("SOL".into(), 241);
    world
        .on_landed(Landing {
            trader: DEMO_TRADER.parse().unwrap(),
            sim: SimResult {
                ok: true,
                units: Some(60_000),
                fill: Some(FillLots {
                    base_lots: 241,
                    quote_lots: 241 * 6185 * 100,
                    phoenix_fee: 0,
                    builder_fee: 0,
                }),
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("confirmed".into()),
                    refused: None,
                    error: None,
                    retry: false,
                }),
                ..SimResult::default()
            },
        })
        .await;
    // The order finishes at its next mark.
    let (arrived, last) = tape.last().unwrap().clone();
    let next = MarkTick {
        slot: last.slot + 1,
        ..last
    };
    world.on_tick(&next, arrived + 400).await;
    let mut after = Vec::new();
    while let Ok(p) = rx.try_recv() {
        after.push(p);
    }
    let after = render(&after);
    assert!(
        after
            .iter()
            .any(|l| l == "o1 sim ok=true fill=Some(241) stop_after=None error=None"),
        "{after:#?}"
    );
    assert!(
        after.iter().any(|l| l == "o1 order Done: done: closed 50%"),
        "{after:#?}"
    );
    assert_eq!(
        world.position(&DEMO_TRADER.parse().unwrap(), "SOL"),
        Some(241)
    );
}

#[tokio::test]
async fn a_demo_session_only_simulates_even_on_a_live_trader() {
    let fake = Fake {
        sending: true,
        ..Fake::new(true)
    };
    let shadow = Rc::new(fake);
    let (tx, _rx) = broadcast::channel(1 << 16);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
            store: None,
        },
        "o",
    );
    for order in demo_orders(DEMO_TRADER, 46_100.0) {
        world.add(order, 0).await.unwrap();
    }
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    assert!(!shadow.sims.borrow().is_empty());
    assert_eq!(*shadow.executes.borrow(), 0);
}

#[tokio::test]
async fn a_time_exit_whose_closes_fail_gives_up_after_three() {
    let exit = OrderSpec::TimeExit {
        at_unix_ms: TAPE_START_MS + 60_000,
        close_pct: 50.0,
    };
    let (events, sims) = run_orders(Fake::new(false), vec![exit]).await;
    assert_eq!(sims.len(), 3);
    assert_eq!(
        render(&events).last().unwrap(),
        "o1 order Error: 3 closes didn't fill; last: FAILED at instruction 1 TraderCapabilityDenied"
    );
}

#[tokio::test]
async fn a_time_exit_after_the_tape_never_fires() {
    let exit = OrderSpec::TimeExit {
        at_unix_ms: TAPE_START_MS + 3_600_000,
        close_pct: 100.0,
    };
    let (events, sims) = run_orders(Fake::new(true), vec![exit]).await;
    assert!(sims.is_empty());
    assert_eq!(
        render(&events),
        ["o1 order Armed: closes 100% reduce-only at 2026-12-06 20:31:48 UTC"]
    );
}

/// A bracket and a time exit on a real delegated SOL long through the live runtime: the
/// bracket's two-leg placement and the exit's close are simulated against mainnet. Needs the
/// network and a trader that still holds the position; run with `cargo test -p pao --lib
/// runtime::tests::mainnet_bracket -- --ignored --nocapture`, with
/// `PAO_TRADER` and `PAO_TP` to pick another trader and take-profit.
#[tokio::test]
#[ignore = "network: reads and simulates against mainnet"]
async fn mainnet_bracket_and_time_exit_simulate_against_a_live_account() {
    crate::init_tls();
    std::env::set_current_dir(ROOT).unwrap();
    let trader = std::env::var("PAO_TRADER")
        .unwrap_or_else(|_| "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF".into());
    let take_profit_price: f64 =
        std::env::var("PAO_TP").map_or(70.0, |s| s.parse().expect("PAO_TP is a price"));
    let rt = Runtime::mainnet(crate::executor::stand_in_builder()).unwrap();
    let mut events = rt.subscribe(Filter::Trader(trader.clone()));
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    for spec in [
        OrderSpec::Bracket {
            trail_bps: 80,
            take_profit_price,
        },
        OrderSpec::TimeExit {
            at_unix_ms: now + 5_000,
            close_pct: 50.0,
        },
    ] {
        rt.add_order(NewOrder {
            simulate: false,
            trader: trader.clone(),
            symbol: "SOL".into(),
            spec,
        })
        .await
        .unwrap();
    }
    let mut sims = 0;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    while sims < 2 && tokio::time::Instant::now() < deadline {
        let Ok(Some(e)) = tokio::time::timeout_at(deadline, events.recv()).await else {
            break;
        };
        if matches!(e, Event::Mark { .. }) {
            continue;
        }
        println!("{}", serde_json::to_string(&e).unwrap());
        if matches!(e, Event::Sim { .. }) {
            sims += 1;
        }
    }
    assert_eq!(
        sims, 2,
        "expected the bracket placement and the exit's close"
    );
}

#[tokio::test]
async fn a_time_exit_with_a_fractional_percent_is_refused_when_armed() {
    let (tx, _rx) = broadcast::channel(16);
    let mut world = World::new(
        Rc::new(Fake::new(true)),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "o",
    );
    let order = NewOrder {
        simulate: false,
        trader: DEMO_TRADER.into(),
        symbol: "SOL".into(),
        spec: OrderSpec::TimeExit {
            at_unix_ms: TAPE_START_MS,
            close_pct: 12.5,
        },
    };
    assert_eq!(
        world.add(order, 0).await,
        Err("time exit refused: close_pct must be a whole number from 1 to 100, got 12.5".into())
    );
}

/// The demo trader's 482-lot SOL long with an entry of 62.00 (virtual quote lots
/// -482 * 6,200 ticks * 100), and a guard at 1 USDC: it trips at the first SOL mark at or
/// under 61.79. The tape goes from above that straight to 61.78 at slot 478301813, where
/// 482 * (6,178 - 6,200) * 100 = -1,060,400 quote lots.
async fn run_guard_world(fills: bool) -> (Vec<String>, Vec<Tx>) {
    run_guard_world_with(Fake::new(fills)).await
}

async fn run_guard_world_with(mut fake: Fake) -> (Vec<String>, Vec<Tx>) {
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "g",
    );
    assert!(world.symbols().is_empty());
    world
        .add(
            NewOrder {
                simulate: false,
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
        Some("g1 order Error: 3 closes of SOL in a row didn't reduce it; the guard stopped")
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
        simulate: false,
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

fn trailing(symbol: &str) -> NewOrder {
    NewOrder {
        simulate: false,
        trader: DEMO_TRADER.into(),
        symbol: symbol.into(),
        spec: OrderSpec::Trailing {
            trail_bps: 20,
            min_step_ticks: 5,
            min_interval_slots: 25,
            backstop_slots: 20,
        },
    }
}

fn test_world(shadow: Rc<Fake>) -> World<Fake> {
    let (tx, _) = broadcast::channel(1 << 16);
    World::new(
        shadow,
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "o",
    )
}

/// A position opened on chain after the trader's first order is seen by the next one.
#[tokio::test]
async fn an_order_sees_a_position_opened_after_the_traders_first_order() {
    let shadow = Rc::new(Fake::new(true));
    let mut world = test_world(shadow.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    assert_eq!(
        world.add(trailing("BTC"), 0).await.unwrap_err(),
        format!("{DEMO_TRADER} has no BTC position")
    );
    shadow.info.borrow_mut().positions.insert("BTC".into(), 7);
    assert_eq!(world.add(trailing("BTC"), 0).await.unwrap(), "o2");
}

/// Simulated closes never reach the chain, so a re-read still takes them off.
#[tokio::test]
async fn lots_closed_in_simulation_stay_closed_after_a_re_read() {
    let shadow = Rc::new(Fake::new(true));
    let mut world = test_world(shadow.clone());
    for order in demo_orders(DEMO_TRADER, 46_100.0) {
        world.add(order, 0).await.unwrap();
    }
    for (arrived, tick) in tape() {
        world.on_tick(&tick, arrived).await;
    }
    assert_eq!(
        world.add(trailing("SOL"), 0).await.unwrap_err(),
        format!("{DEMO_TRADER} has no SOL position")
    );
}

/// Shadow mode never claims a leg is on chain: the order and its steps say it was simulated.
#[tokio::test]
async fn a_scale_out_says_its_legs_were_only_simulated() {
    let mut fake = Fake::new(true);
    fake.info.get_mut().positions.insert("SOL".into(), -482);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let mut world = World::new(
        Rc::new(fake),
        metadata(),
        Publisher {
            tx,
            session: Some("demo-1".into()),
            views: None,
            store: None,
        },
        "o",
    );
    let order: NewOrder = serde_json::from_str(&format!(
        r#"{{"trader":"{DEMO_TRADER}","symbol":"SOL","kind":"scale_out","params":{{"levels":[{{"price":61.0,"pct":50}}]}}}}"#
    ))
    .unwrap();
    world.add(order, 0).await.unwrap();
    for (arrived, tick) in tape().into_iter().take(5) {
        world.on_tick(&tick, arrived).await;
    }
    let mut events = Vec::new();
    while let Ok(p) = rx.try_recv() {
        events.push(p);
    }
    let lines = render(&events);
    assert!(lines.iter().all(|l| !l.contains("on chain")), "{lines:#?}");
    assert!(lines.contains(&"o1 step placed @478300601: 1 native take-profit leg(s) placed in simulation; nothing sent".to_string()), "{lines:#?}");
    assert_eq!(
        lines.last().unwrap(),
        "o1 order Armed: 1 native take-profit leg(s) placed in simulation (shadow mode: nothing sent); live, Phoenix's keeper would fill each at its level"
    );
}

/// A cross closes half of the demo trader's 482-lot SOL long (entry 62.00) on the first BTC
/// mark, and a guard at 1 USDC is armed after that. The 241 lots left keep the 62.00 entry,
/// so the guard would only trip at or under 61.58, below anything on the tape (61.69 at
/// the lowest). Sized against the whole position's entry cost, they'd show a loss of about
/// half the notional and trip at once.
#[tokio::test]
async fn a_guard_armed_after_a_partial_close_prices_the_rest_at_its_entry() {
    let mut fake = Fake::new(true);
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "g",
    );
    let order = |spec| NewOrder {
        simulate: false,
        trader: DEMO_TRADER.into(),
        symbol: "SOL".into(),
        spec,
    };
    world
        .add(
            order(OrderSpec::Cross {
                ref_symbol: "BTC".into(),
                direction: Direction::Below,
                level: 1_000_000.0,
                action: CrossAction::Close { close_pct: 50.0 },
            }),
            0,
        )
        .await
        .unwrap();
    let mut ticks = tape().into_iter();
    for (arrived, tick) in ticks.by_ref() {
        world.on_tick(&tick, arrived).await;
        if !shadow.sims.borrow().is_empty() {
            break;
        }
    }
    world
        .add(order(OrderSpec::DrawdownGuard { max_loss_usdc: 1.0 }), 0)
        .await
        .unwrap();
    for (arrived, tick) in ticks {
        world.on_tick(&tick, arrived).await;
    }
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    let guard: Vec<String> = render(&out)
        .into_iter()
        .filter(|l| l.starts_with("g2 ") && !l.contains("of the limit used"))
        .collect();
    assert_eq!(
        guard,
        [
            "g2 order Armed: watching 1 position(s) on this trader; closes all of them reduce-only when unrealized loss reaches 1 USDC"
        ]
    );
    assert_eq!(shadow.sims.borrow().len(), 1);
}

/// A guard armed after SOL has a mark, at 0.50 USDC on the demo trader's 482-lot SOL long
/// (entry 62.00). The world's SOL mark is already 61.87, a loss of 0.63, so the guard trips on
/// the next tick of any market (here BTC) instead of waiting for SOL to tick again.
#[tokio::test]
async fn a_guard_armed_mid_stream_measures_from_the_marks_the_runtime_already_has() {
    let mut fake = Fake::new(true);
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let shadow = Rc::new(fake);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "g",
    );
    let ticks = tape();
    let (arrived, sol) = ticks.iter().find(|(_, t)| t.symbol == "SOL").unwrap();
    assert_eq!(sol.mark_price, 61.87);
    world.on_tick(sol, *arrived).await;
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::DrawdownGuard { max_loss_usdc: 0.5 },
            },
            0,
        )
        .await
        .unwrap();
    let (arrived, btc) = ticks
        .iter()
        .find(|(_, t)| t.symbol == "BTC" && (t.slot, t.slot_index) > (sol.slot, sol.slot_index))
        .unwrap();
    world.on_tick(btc, *arrived).await;
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    let steps: Vec<String> = render(&out)
        .into_iter()
        .filter(|l| l.starts_with("g1 step"))
        .collect();
    assert_eq!(
        steps,
        [
            format!(
                "g1 step tripped @{0}: tripped at slot {0}: unrealized PnL -0.63 USDC reached -0.50; closing 1 position(s) reduce-only",
                btc.slot
            ),
            format!(
                "g1 step close @{}: 482 SOL lots (Long) reduce-only at mark 61.87",
                btc.slot
            ),
            format!(
                "g1 step done @{0}: done: every position on the trader is closed",
                btc.slot
            ),
        ]
    );
}

/// A trader account that changes between reads, as a real one does when its owner trades.
struct Changing {
    info: std::cell::RefCell<TraderInfo>,
}

impl Shadow for Changing {
    async fn trader(&self, _: Pubkey) -> anyhow::Result<TraderInfo> {
        Ok(self.info.borrow().clone())
    }

    async fn simulate(&self, _: &TraderInfo, tx: &Tx) -> SimResult {
        match tx {
            Tx::PlaceStop { trigger, .. } => SimResult {
                ok: true,
                stop_after: Some(*trigger),
                ..SimResult::default()
            },
            _ => SimResult::default(),
        }
    }
}

#[tokio::test]
async fn auto_protect_picks_up_a_position_opened_after_arming_when_polled() {
    let shadow = Rc::new(Changing {
        info: Fake::new(true).info,
    });
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let mut world = World::new(
        shadow.clone(),
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store: None,
        },
        "p",
    );
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::AutoProtect {
                    trail_bps: 30,
                    symbols: None,
                },
            },
            0,
        )
        .await
        .unwrap();
    assert_eq!(world.symbols(), ["SOL".to_string()].into());
    shadow
        .info
        .borrow_mut()
        .positions
        .insert("BTC".to_string(), -3);
    assert!(world.poll_protected().await.is_empty());
    assert_eq!(
        world.symbols(),
        ["BTC".to_string(), "SOL".to_string()].into()
    );
    let btc = tape().into_iter().find(|(_, t)| t.symbol == "BTC").unwrap();
    world.on_tick(&btc.1, btc.0).await;
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    let lines = render(&out);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("p1 step guarding") && l.contains("BTC Short")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("BTC: native stop at")),
        "{lines:#?}"
    );
}

/// Closes that each fill only 100 of the 482 lots still make progress, so the guard keeps
/// closing (482, 382, 282, 182, 82) until the position is flat. Only closes that leave the
/// position where it was count toward the 3-try cap.
#[tokio::test]
async fn partial_closes_that_make_progress_dont_use_up_the_guards_tries() {
    let mut fake = Fake::new(true);
    fake.max_fill = Some(100);
    let (lines, sims) = run_guard_world_with(fake).await;
    let lots: Vec<u64> = sims
        .iter()
        .map(|tx| match tx {
            Tx::Close { base_lots, .. } => *base_lots,
            other => panic!("not a close: {other:?}"),
        })
        .collect();
    assert_eq!(lots, [482, 382, 282, 182, 82]);
    assert_eq!(
        lines.last().map(String::as_str),
        Some("g1 order Done: done: every position on the trader is closed")
    );
}

fn live_world(fake: Rc<Fake>) -> (World<Fake>, broadcast::Receiver<Published>) {
    stored_world(fake, None)
}

/// [`live_world`], keeping its orders in `store`.
fn stored_world(
    fake: Rc<Fake>,
    store: Option<std::sync::Arc<crate::persist::Store>>,
) -> (World<Fake>, broadcast::Receiver<Published>) {
    let (tx, rx) = broadcast::channel(1 << 16);
    let world = World::new(
        fake,
        metadata(),
        Publisher {
            tx,
            session: None,
            views: None,
            store,
        },
        "o",
    );
    (world, rx)
}

fn drain(rx: &mut broadcast::Receiver<Published>) -> Vec<String> {
    let mut events = Vec::new();
    while let Ok(p) = rx.try_recv() {
        events.push(p);
    }
    render(&events)
}

/// A live stop placement that is refused leaves nothing on Phoenix: the order says it isn't
/// placed, ends, and tries nothing else; the refusal is published as the order's transaction.
#[tokio::test]
async fn a_refused_live_placement_says_not_placed_and_ends_the_order() {
    let fake = Rc::new(Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: None,
            refused: Some("the shadow simulation failed: custom program error: 0x1".into()),
            error: None,
            retry: false,
        }),
        live: true,
        ..Fake::new(true)
    });
    let (mut world, mut rx) = live_world(fake.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    for (arrived, tick) in &tape() {
        world.on_tick(tick, *arrived).await;
    }
    let lines = drain(&mut rx);
    assert!(
        lines.contains(&"o1 sim ok=false fill=None stop_after=None error=Some(\"Live: not sent: the shadow simulation failed: custom program error: 0x1\")".to_string()),
        "{lines:#?}"
    );
    let orders: Vec<&String> = lines.iter().filter(|l| l.starts_with("o1 order")).collect();
    assert_eq!(
        orders.last().unwrap().as_str(),
        "o1 order NotPlaced: not placed: the shadow simulation failed: custom program error: 0x1",
        "{lines:#?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("o1 order Armed: native stop at")),
        "{lines:#?}"
    );
    assert_eq!(fake.sims.borrow().len(), 1, "one placement, then nothing");
}

/// While a live placement lands, the order waits for the chain instead of naming a stop;
/// once it lands, the stop shows.
#[tokio::test]
async fn a_live_placement_names_its_stop_only_once_it_lands() {
    let fake = Rc::new(Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: Some(super::chain::SENDING.into()),
            refused: None,
            error: None,
            retry: false,
        }),
        ..Fake::new(true)
    });
    let (mut world, mut rx) = live_world(fake);
    world.add(trailing("SOL"), 0).await.unwrap();
    let tape = tape();
    world.on_tick(&tape[0].1, tape[0].0).await;
    let lines = drain(&mut rx);
    assert_eq!(
        lines
            .iter()
            .rfind(|l| l.starts_with("o1 order"))
            .unwrap()
            .as_str(),
        "o1 order Armed: sending to Phoenix, waiting for the chain to confirm",
        "{lines:#?}"
    );
    world
        .on_landed(Landing {
            trader: DEMO_TRADER.parse().unwrap(),
            sim: SimResult {
                ok: true,
                stop_after: Some(6168),
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("confirmed".into()),
                    refused: None,
                    error: None,
                    retry: false,
                }),
                ..SimResult::default()
            },
        })
        .await;
    let lines = drain(&mut rx);
    let last = lines.iter().rfind(|l| l.starts_with("o1 order"));
    assert!(
        last.is_some_and(|l| l.starts_with("o1 order Armed: native stop at ")),
        "{lines:#?}"
    );
}

/// A failed landing is not placed either.
#[tokio::test]
async fn a_live_placement_that_fails_to_land_says_not_placed() {
    let fake = Rc::new(Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: Some(super::chain::SENDING.into()),
            refused: None,
            error: None,
            retry: false,
        }),
        live: true,
        ..Fake::new(true)
    });
    let (mut world, mut rx) = live_world(fake);
    world.add(trailing("SOL"), 0).await.unwrap();
    let tape = tape();
    world.on_tick(&tape[0].1, tape[0].0).await;
    drain(&mut rx);
    world
        .on_landed(Landing {
            trader: DEMO_TRADER.parse().unwrap(),
            sim: SimResult {
                ok: false,
                error: Some("Live: the RPC refused it: BlockhashNotFound".into()),
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("failed".into()),
                    refused: None,
                    error: Some("the RPC refused it: BlockhashNotFound".into()),
                    retry: false,
                }),
                ..SimResult::default()
            },
        })
        .await;
    let lines = drain(&mut rx);
    assert_eq!(
        lines
            .iter()
            .rfind(|l| l.starts_with("o1 order"))
            .unwrap()
            .as_str(),
        "o1 order NotPlaced: not placed: the RPC refused it: BlockhashNotFound",
        "{lines:#?}"
    );
}

/// Two orders trailing one position's Phoenix stop would replace each other's: the second
/// is refused, whichever comes first, until the first ends.
#[tokio::test]
async fn a_second_trail_on_one_position_is_refused() {
    let (mut world, _rx) = live_world(Rc::new(Fake::new(true)));
    let protect = |symbols: Option<Vec<String>>| NewOrder {
        simulate: false,
        trader: DEMO_TRADER.into(),
        symbol: "SOL".into(),
        spec: OrderSpec::AutoProtect {
            trail_bps: 150,
            symbols,
        },
    };
    world.add(protect(None), 0).await.unwrap();
    assert_eq!(
        world.add(trailing("SOL"), 0).await.unwrap_err(),
        "This SOL position already has a trailing stop from Auto-protect (o1). Cancel it first: two orders moving one stop on Phoenix would undo each other."
    );
    assert_eq!(
        world.add(protect(None), 0).await.unwrap_err(),
        "This account already has a trailing stop from Auto-protect (o1). Cancel it first: two orders moving one stop on Phoenix would undo each other."
    );
    // Orders that don't move the stop still arm next to it.
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::TimeExit {
                    at_unix_ms: TAPE_START_MS + 60_000,
                    close_pct: 50.0,
                },
            },
            0,
        )
        .await
        .unwrap();
    world.cancel("o1").unwrap();
    assert_eq!(world.add(trailing("SOL"), 0).await.unwrap(), "o3");
    assert_eq!(
        world
            .add(protect(Some(vec!["SOL".into()])), 0)
            .await
            .unwrap_err(),
        "This SOL position already has a trailing stop (o3). Cancel it first: two orders moving one stop on Phoenix would undo each other."
    );
    // A BTC-only protect doesn't touch the SOL stop.
    assert_eq!(
        world.add(protect(Some(vec!["BTC".into()])), 0).await,
        Ok("o4".into())
    );
}

#[tokio::test]
async fn breakeven_and_a_cross_stop_count_as_driving_the_stop() {
    let mut fake = Fake::new(true);
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    let (mut world, _rx) = live_world(Rc::new(fake));
    let order = |spec| NewOrder {
        simulate: false,
        trader: DEMO_TRADER.into(),
        symbol: "SOL".into(),
        spec,
    };
    let breakeven = || {
        order(OrderSpec::Breakeven {
            trigger_profit_pct: 2.0,
        })
    };
    let cross = |action| {
        order(OrderSpec::Cross {
            ref_symbol: "BTC".into(),
            direction: super::Direction::Below,
            level: 1.0,
            action,
        })
    };
    assert_eq!(world.add(trailing("SOL"), 0).await.unwrap(), "o1");
    assert_eq!(
        world.add(breakeven(), 0).await.unwrap_err(),
        "This SOL position already has a trailing stop (o1). Cancel it first: two orders moving one stop on Phoenix would undo each other."
    );
    assert_eq!(
        world
            .add(cross(super::CrossAction::Stop { stop_price: 1.0 }), 0)
            .await
            .unwrap_err(),
        "This SOL position already has a trailing stop (o1). Cancel it first: two orders moving one stop on Phoenix would undo each other."
    );
    // Orders that only close or take profit arm next to it.
    world
        .add(cross(super::CrossAction::Close { close_pct: 50.0 }), 0)
        .await
        .unwrap();
    world
        .add(
            order(OrderSpec::LiquidationBuffer {
                min_margin_ratio: 1.5,
                trim_pct: 25.0,
            }),
            0,
        )
        .await
        .unwrap();

    world.cancel("o1").unwrap();
    let be = world.add(breakeven(), 0).await.unwrap();
    assert_eq!(
        world.add(trailing("SOL"), 0).await.unwrap_err(),
        format!(
            "This SOL position already has a breakeven order that moves its stop ({be}). Cancel it first: two orders moving one stop on Phoenix would undo each other."
        )
    );
}

/// Live mode: each ratchet replaces the stop the last one landed, not the stop the trader had
/// when the order was armed (here none, so every ratchet would have stacked a new stop).
#[tokio::test]
async fn a_live_ratchet_replaces_the_stop_the_last_placement_landed() {
    let mut fake = Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: Some(super::chain::SENDING.into()),
            refused: None,
            error: None,
            retry: false,
        }),
        ..Fake::new(true)
    };
    fake.info.get_mut().stops.clear();
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -482)]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = live_world(fake.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    let tape = tape();
    let placements = || {
        fake.sims
            .borrow()
            .iter()
            .filter_map(|tx| match tx {
                Tx::PlaceStop {
                    trigger, replace, ..
                } => Some((*trigger, *replace)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut landed = 0;
    for (slot, tick) in &tape {
        world.on_tick(tick, *slot).await;
        let p = placements();
        if p.len() > landed {
            let (trigger, _) = p[landed];
            landed += 1;
            fake.info.borrow_mut().stops =
                BTreeMap::from([("SOL".to_string(), vec![(2 + landed as u8, trigger)])]);
            world
                .on_landed(Landing {
                    trader: DEMO_TRADER.parse().unwrap(),
                    sim: SimResult {
                        ok: true,
                        live: Some(crate::live::Outcome {
                            signature: Some("5ig".into()),
                            status: Some("confirmed".into()),
                            refused: None,
                            error: None,
                            retry: false,
                        }),
                        ..SimResult::default()
                    },
                })
                .await;
        }
        if landed == 3 {
            break;
        }
    }
    let replaces: Vec<Option<u8>> = placements().iter().map(|(_, r)| *r).collect();
    assert_eq!(replaces, vec![None, Some(3), Some(4)]);
}

/// A take-profit placement that was sent but not confirmed may still land: the scale-out
/// must not treat it as refused and switch to taking profit with its own IOCs.
#[tokio::test]
async fn a_scale_out_whose_legs_may_still_land_keeps_them() {
    let mut fake = Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: Some(super::chain::SENDING.into()),
            refused: None,
            error: None,
            retry: false,
        }),
        ..Fake::new(true)
    };
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -482)]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::ScaleOut {
                    levels: vec![super::ScaleLevel {
                        price: 50.0,
                        pct: 50,
                    }],
                },
            },
            0,
        )
        .await
        .unwrap();
    let tape = tape();
    world.on_tick(&tape[0].1, tape[0].0).await;
    assert!(matches!(
        fake.sims.borrow()[..],
        [Tx::PlaceTakeProfits { .. }]
    ));
    world
        .on_landed(Landing {
            trader: DEMO_TRADER.parse().unwrap(),
            sim: SimResult {
                ok: false,
                error: Some("Live: sent, not confirmed".into()),
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("sent".into()),
                    refused: None,
                    error: Some("5ig has no status yet and may still land".into()),
                    retry: false,
                }),
                ..SimResult::default()
            },
        })
        .await;
    let lines = drain(&mut rx);
    assert!(
        !lines.iter().any(|l| l.contains("legs_refused")),
        "{lines:#?}"
    );
    assert_eq!(
        lines
            .iter()
            .rfind(|l| l.starts_with("o1 order"))
            .map(String::as_str),
        Some("o1 order Armed: sent, not confirmed yet: 5ig has no status yet and may still land")
    );
}

/// Phoenix's keeper fills a live trader's stop or take-profit leg without telling us: the
/// world reads the trader again every 2 s, so a backstop doesn't close it a second time.
#[tokio::test]
async fn a_live_traders_position_is_read_again_while_it_has_orders() {
    let fake = Rc::new(Fake {
        live: true,
        ..Fake::new(true)
    });
    let (mut world, _rx) = live_world(fake.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    let trader: Pubkey = DEMO_TRADER.parse().unwrap();
    let tape = tape();
    let (t0, tick) = &tape[0];
    fake.info.borrow_mut().positions.insert("SOL".into(), 241);
    world.on_tick(tick, *t0).await;
    assert_eq!(world.position(&trader, "SOL"), Some(241));
    fake.info.borrow_mut().positions.insert("SOL".into(), 100);
    let later = |ms: u64| tape.iter().find(|(t, _)| *t >= t0 + ms).unwrap();
    let (t, tick) = later(1_000);
    world.on_tick(tick, *t).await;
    assert_eq!(
        world.position(&trader, "SOL"),
        Some(241),
        "not again within 2 s"
    );
    let (t, tick) = later(2_000);
    world.on_tick(tick, *t).await;
    assert_eq!(world.position(&trader, "SOL"), Some(100));
}

/// A live trader's close that wasn't sent (here: simulated only) leaves the position as the
/// chain has it; a simulated fill must not be counted as closed.
#[tokio::test]
async fn a_live_traders_unsent_close_doesnt_count_as_closed() {
    let fake = Rc::new(Fake {
        live: true,
        ..Fake::new(true)
    });
    let (mut world, _rx) = live_world(fake.clone());
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::TimeExit {
                    at_unix_ms: 1,
                    close_pct: 50.0,
                },
            },
            0,
        )
        .await
        .unwrap();
    let tape = tape();
    world.on_tick(&tape[0].1, tape[0].0).await;
    assert!(
        fake.sims
            .borrow()
            .iter()
            .any(|tx| matches!(tx, Tx::Close { .. })),
        "{:?}",
        fake.sims.borrow()
    );
    let trader: Pubkey = DEMO_TRADER.parse().unwrap();
    assert_eq!(world.position(&trader, "SOL"), Some(482));
}

/// A ratchet's placement came back "sent, may still land" and then landed: the next ratchet
/// replaces the stop it placed, rather than leaving it on Phoenix next to a new one.
#[tokio::test]
async fn a_placement_that_lands_late_is_the_stop_the_next_ratchet_replaces() {
    let mut fake = Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: Some(super::chain::SENDING.into()),
            refused: None,
            error: None,
            retry: false,
        }),
        live: true,
        ..Fake::new(true)
    };
    fake.info.get_mut().stops.clear();
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -482)]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = live_world(fake.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    let placements = || {
        fake.sims
            .borrow()
            .iter()
            .filter_map(|tx| match tx {
                Tx::PlaceStop {
                    trigger, replace, ..
                } => Some((*trigger, *replace)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let tape = tape();
    let mut ticks = tape.iter();
    for (slot, tick) in ticks.by_ref() {
        world.on_tick(tick, *slot).await;
        if !placements().is_empty() {
            break;
        }
    }
    let (trigger, _) = placements()[0];
    world
        .on_landed(Landing {
            trader: DEMO_TRADER.parse().unwrap(),
            sim: SimResult {
                ok: false,
                error: Some("Live: sent, not confirmed".into()),
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("sent".into()),
                    refused: None,
                    error: Some("5ig has no status yet and may still land".into()),
                    retry: false,
                }),
                ..SimResult::default()
            },
        })
        .await;
    // It lands: the chain shows it at index 3.
    fake.info.borrow_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, trigger)])]);
    *fake.resolved.borrow_mut() = Some(true);
    for (slot, tick) in ticks {
        world.on_tick(tick, *slot).await;
        if placements().len() > 1 {
            break;
        }
    }
    assert_eq!(placements()[1].1, Some(3), "{:?}", placements());
}

/// The read after a stop landed failed: the order waits for a read that finds the stop
/// before it ratchets, and then replaces that stop, never cancelling by the index from before.
#[tokio::test]
async fn a_failed_read_after_a_landing_is_retried_before_the_next_ratchet() {
    let mut fake = Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: Some(super::chain::SENDING.into()),
            refused: None,
            error: None,
            retry: false,
        }),
        ..Fake::new(true)
    };
    fake.info.get_mut().stops.clear();
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -482)]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = live_world(fake.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    let placements = || {
        fake.sims
            .borrow()
            .iter()
            .filter_map(|tx| match tx {
                Tx::PlaceStop {
                    trigger, replace, ..
                } => Some((*trigger, *replace)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let tape = tape();
    let mut ticks = tape.iter();
    for (slot, tick) in ticks.by_ref() {
        world.on_tick(tick, *slot).await;
        if !placements().is_empty() {
            break;
        }
    }
    let (trigger, _) = placements()[0];
    fake.info.borrow_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, trigger)])]);
    fake.failing_reads.set(1);
    world
        .on_landed(Landing {
            trader: DEMO_TRADER.parse().unwrap(),
            sim: SimResult {
                ok: true,
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("confirmed".into()),
                    refused: None,
                    error: None,
                    retry: false,
                }),
                ..SimResult::default()
            },
        })
        .await;
    for (slot, tick) in ticks {
        world.on_tick(tick, *slot).await;
        if placements().len() > 1 {
            break;
        }
    }
    assert_eq!(
        placements().get(1).map(|p| p.1),
        Some(Some(3)),
        "{:?}",
        placements()
    );
}

/// A simulated order on a live trader is built and simulated like a live one and never sent:
/// nothing goes through `execute`, and each transaction says it was simulated.
#[tokio::test]
async fn a_simulated_order_on_a_live_trader_never_sends() {
    let fake = Rc::new(Fake {
        placed: Some(crate::live::Outcome {
            signature: Some("5ig".into()),
            status: Some("confirmed".into()),
            refused: None,
            error: None,
            retry: false,
        }),
        ..Fake::new(true)
    });
    let (mut world, mut rx) = live_world(fake.clone());
    world
        .add(
            NewOrder {
                simulate: true,
                ..trailing("SOL")
            },
            0,
        )
        .await
        .unwrap();
    for (arrived, tick) in &tape() {
        world.on_tick(tick, *arrived).await;
    }
    assert_eq!(*fake.executes.borrow(), 0, "nothing was sent");
    assert!(!fake.sims.borrow().is_empty(), "it was simulated");
    let mut sims = 0;
    while let Ok(p) = rx.try_recv() {
        match p.event {
            Event::Sim { live, .. } => {
                sims += 1;
                assert_eq!(
                    live,
                    LiveView {
                        simulated: true,
                        ..LiveView::default()
                    }
                );
            }
            Event::Order { order } => assert!(order.simulate),
            _ => {}
        }
    }
    assert!(sims > 0);
}

mod restart {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::*;
    use crate::persist::{PendingSend, Store};

    fn trailing() -> NewOrder {
        let [trail, _] = demo_orders(DEMO_TRADER, 46_100.0).try_into().unwrap();
        trail
    }

    fn time_exit() -> NewOrder {
        NewOrder {
            simulate: false,
            trader: DEMO_TRADER.into(),
            symbol: "SOL".into(),
            spec: OrderSpec::TimeExit {
                at_unix_ms: i64::MAX,
                close_pct: 100.0,
            },
        }
    }

    /// `rt`'s orders once they are restored and none is still resuming.
    async fn resumed(rt: &Runtime) -> Vec<OrderView> {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let orders = rt.list_orders(None);
                if !orders.is_empty() && orders.iter().all(|o| !o.detail.starts_with("resuming")) {
                    return orders;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("orders should resume")
    }

    /// Drops `rt` and waits for its thread to let go of the store.
    async fn stop(rt: Runtime) {
        drop(rt);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    #[tokio::test]
    async fn a_restart_keeps_armed_and_finished_orders_and_arms_them_again() {
        let dir = crate::persist::test_dir("restart");
        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let trail = rt.add_order(trailing()).await.unwrap();
        let exit = rt.add_order(time_exit()).await.unwrap();
        rt.cancel_order(&exit).await.unwrap();
        let before = rt.list_orders(None);
        stop(rt).await;

        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let after = resumed(&rt).await;
        assert_eq!(
            after
                .iter()
                .map(|o| (o.order_id.as_str(), o.state, o.created_ms))
                .collect::<Vec<_>>(),
            vec![
                (trail.as_str(), OrderState::Armed, before[0].created_ms),
                (exit.as_str(), OrderState::Cancelled, before[1].created_ms),
            ]
        );
        assert_eq!((trail.as_str(), exit.as_str()), ("ord-1", "ord-2"));
        assert_eq!(after[0].spec, trailing().spec);
        assert_eq!(
            after[0].detail,
            "waiting for the first SOL mark; will ratchet native stop #1 (now at 58.93)"
        );
        // A trail is armed on SOL again: a second one is refused, and new ids don't reuse old ones.
        assert!(rt.add_order(trailing()).await.is_err());
        assert_eq!(rt.add_order(time_exit()).await.unwrap(), "ord-3");
    }

    #[tokio::test]
    async fn a_restart_arms_auto_protect_again() {
        let dir = crate::persist::test_dir("restart-protect");
        let protect = NewOrder {
            simulate: false,
            trader: DEMO_TRADER.into(),
            symbol: "SOL".into(),
            spec: OrderSpec::AutoProtect {
                trail_bps: 150,
                symbols: None,
            },
        };
        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let id = rt.add_order(protect.clone()).await.unwrap();
        stop(rt).await;

        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let after = resumed(&rt).await;
        assert_eq!(
            after
                .iter()
                .map(|o| (o.order_id.as_str(), o.state, &o.spec))
                .collect::<Vec<_>>(),
            vec![(id.as_str(), OrderState::Armed, &protect.spec)]
        );
        assert_eq!(
            rt.add_order(protect).await.unwrap_err(),
            format!(
                "This account already has a trailing stop from Auto-protect ({id}). Cancel it first: two orders moving one stop on Phoenix would undo each other."
            )
        );
    }

    #[tokio::test]
    async fn a_send_left_pending_is_settled_before_its_traders_orders_resume() {
        let dir = crate::persist::test_dir("pending");
        {
            let s = Store::open(&dir).unwrap();
            s.put_order(&OrderView {
                simulate: false,
                order_id: "ord-7".into(),
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: trailing().spec,
                state: OrderState::Armed,
                detail: "ratcheted to 60.1".into(),
                created_ms: 5,
            });
            s.put_pending(
                DEMO_TRADER,
                PendingSend {
                    signature: "5pending".into(),
                    last_valid_block_height: 300,
                },
            )
            .unwrap();
        }
        let store = Arc::new(Store::open(&dir).unwrap());
        let restart = Restart::default();
        restart.holds.lock().unwrap().push(trader());
        let (rt, subscribed) = spawn_stored(store.clone(), restart.clone());
        let mut events = rt.subscribe(Filter::Trader(DEMO_TRADER.into()));
        let (symbols, feed) = subscribed.recv().unwrap();
        assert_eq!(symbols, vec!["SOL".to_string()]);
        for (slot, mark_price) in [(10, 61.87), (100, 62.5), (200, 55.0)] {
            feed.send(MarkTick {
                symbol: "SOL".into(),
                slot,
                slot_index: 0,
                mark_price,
            })
            .await
            .unwrap();
        }
        tokio::time::sleep(world::RESUME_EVERY + Duration::from_millis(500)).await;
        let o = &rt.list_orders(None)[0];
        assert_eq!(
            (o.order_id.as_str(), o.state, o.detail.as_str()),
            (
                "ord-7",
                OrderState::Armed,
                "resuming after a restart: waiting for an earlier live send 5pending to show on chain or expire"
            )
        );
        while let Ok(Ok(Some(e))) = tokio::time::timeout(Duration::from_millis(50), async {
            Ok::<_, ()>(events.recv().await)
        })
        .await
        {
            assert!(
                !matches!(e, Event::Sim { .. } | Event::Step { .. }),
                "nothing may run while the send is pending: {e:?}"
            );
        }
        assert_eq!(store.runtime().pending.len(), 1);

        restart.settled.store(true, Ordering::SeqCst);
        let step = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Event::Step { order_id, step, .. }) = events.recv().await
                    && step == "resumed"
                {
                    return order_id;
                }
            }
        })
        .await
        .expect("the order should resume once the send settles");
        assert_eq!(step, "ord-7");
        // Only the live gate clears a record, once the chain settles it: the world never
        // drops one (a restart in shadow mode, with the kill switch on, must keep it).
        assert_eq!(store.runtime().pending.len(), 1);
        assert_eq!(resumed(&rt).await[0].state, OrderState::Armed);
        assert_eq!(rt.add_order(time_exit()).await.unwrap(), "ord-8");
    }

    #[tokio::test]
    async fn a_corrupt_file_starts_the_runtime_with_nothing_armed() {
        let dir = crate::persist::test_dir("corrupt-runtime");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("runtime.json"), b"not json").unwrap();
        let store = Arc::new(Store::open(&dir).unwrap());
        assert_eq!(store.problems().len(), 1);
        let (rt, _feeds) = spawn_stored(store, Restart::default());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(rt.list_orders(None), Vec::<OrderView>::new());
        assert_eq!(rt.add_order(time_exit()).await.unwrap(), "ord-1");
    }

    #[tokio::test]
    async fn an_order_that_had_fired_is_not_armed_again_after_a_restart() {
        let dir = crate::persist::test_dir("fired");
        {
            let s = Store::open(&dir).unwrap();
            s.put_order(&OrderView {
                simulate: false,
                order_id: "ord-1".into(),
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::TimeExit {
                    at_unix_ms: 5,
                    close_pct: 50.0,
                },
                state: OrderState::Fired,
                detail: "closing 50%".into(),
                created_ms: 5,
            });
        }
        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let o = &resumed(&rt).await[0];
        assert_eq!(o.state, OrderState::Error);
        assert!(
            o.detail
                .starts_with("not resumed after the server restarted: it had already fired"),
            "{}",
            o.detail
        );
    }

    /// Two trails on one position, both saved before the one-order-per-stop rule: the older
    /// one is armed again, the newer waits, naming it, until it is cancelled.
    #[tokio::test]
    async fn a_second_order_moving_the_same_stop_waits_after_a_restart_until_it_can() {
        let dir = crate::persist::test_dir("two-drivers");
        {
            let s = Store::open(&dir).unwrap();
            for (id, spec, created_ms) in
                [("ord-1", trailing().spec, 5), ("ord-2", trailing().spec, 6)]
            {
                s.put_order(&OrderView {
                    simulate: false,
                    order_id: id.into(),
                    trader: DEMO_TRADER.into(),
                    symbol: "SOL".into(),
                    spec,
                    state: OrderState::Armed,
                    detail: String::new(),
                    created_ms,
                });
            }
        }
        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let waiting = "resuming after a restart: This SOL position already has a trailing stop \
                       (ord-1). Cancel it first: two orders moving one stop on Phoenix would \
                       undo each other.; trying again";
        let orders = until(&rt, |o| {
            o[0].state == OrderState::Armed && o[1].detail == waiting
        })
        .await;
        assert!(
            !orders[0].detail.starts_with("resuming"),
            "{}",
            orders[0].detail
        );
        assert_eq!(orders[1].state, OrderState::Armed);
        rt.cancel_order("ord-1").await.unwrap();
        let orders = until(&rt, |o| !o[1].detail.starts_with("resuming")).await;
        assert_eq!(
            (orders[1].state, orders[1].detail.as_str()),
            (
                OrderState::Armed,
                "waiting for the first SOL mark; will ratchet native stop #1 (now at 58.93)"
            )
        );
    }

    /// The orders once `done` holds for them.
    async fn until(rt: &Runtime, done: impl Fn(&[OrderView]) -> bool) -> Vec<OrderView> {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let orders = rt.list_orders(None);
                if orders.len() > 1 && done(&orders) {
                    return orders;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("orders should get there")
    }

    #[tokio::test]
    async fn a_scale_out_is_not_armed_again_after_a_restart() {
        let dir = crate::persist::test_dir("scale-out");
        {
            let s = Store::open(&dir).unwrap();
            s.put_order(&OrderView {
                simulate: false,
                order_id: "ord-1".into(),
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::ScaleOut {
                    levels: vec![ScaleLevel {
                        price: 70.0,
                        pct: 50,
                    }],
                },
                state: OrderState::Armed,
                detail: "take profit placed".into(),
                created_ms: 5,
            });
        }
        let (rt, _feeds) = spawn_stored(Arc::new(Store::open(&dir).unwrap()), Restart::default());
        let o = &resumed(&rt).await[0];
        assert_eq!(o.state, OrderState::Error);
        assert!(
            o.detail
                .starts_with("not resumed after the server restarted"),
            "{}",
            o.detail
        );
    }
}

fn sending() -> Option<crate::live::Outcome> {
    Some(crate::live::Outcome {
        signature: None,
        status: Some(super::chain::SENDING.into()),
        refused: None,
        error: None,
        retry: false,
    })
}

fn landing(status: &str, error: Option<&str>) -> Landing {
    Landing {
        trader: DEMO_TRADER.parse().unwrap(),
        sim: SimResult {
            ok: error.is_none(),
            stop_after: error.is_none().then_some(6168),
            error: error.map(|e| format!("Live: {e}")),
            live: Some(crate::live::Outcome {
                signature: Some("5ig".into()),
                status: Some(status.into()),
                refused: None,
                error: error.map(str::to_string),
                retry: false,
            }),
            ..SimResult::default()
        },
    }
}

fn order_lines(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| l.starts_with("o1 order"))
        .cloned()
        .collect()
}

/// A live order whose first send is refused never opens: it is placing, then not placed, and
/// leaves the order list; the attempt is its transaction.
#[tokio::test]
async fn a_refused_first_send_never_opens_the_order() {
    let fake = Rc::new(Fake {
        placed: Some(crate::live::Outcome {
            signature: None,
            status: None,
            refused: Some("the shadow simulation failed: the fee payer has no SOL account".into()),
            error: None,
            retry: false,
        }),
        live: true,
        ..Fake::new(true)
    });
    let (tx, mut rx) = broadcast::channel(1 << 16);
    let views: Views = Arc::default();
    let mut world = World::new(
        fake,
        metadata(),
        Publisher {
            tx,
            session: None,
            views: Some(views.clone()),
            store: None,
        },
        "o",
    );
    world.add(trailing("SOL"), 0).await.unwrap();
    assert_eq!(views.lock().unwrap()["o1"].state, OrderState::Placing);
    let tape = tape();
    world.on_tick(&tape[0].1, tape[0].0).await;
    let lines = drain(&mut rx);
    assert_eq!(
        order_lines(&lines),
        [
            "o1 order Placing: placing on Phoenix",
            "o1 order NotPlaced: not placed: the shadow simulation failed: the fee payer has no SOL account"
        ],
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("o1 sim ok=false")),
        "{lines:#?}"
    );
    assert!(views.lock().unwrap().is_empty());
}

/// The order opens once its first send lands; a later send that fails stops it with a state
/// that says so, not "armed" and not "not placed".
#[tokio::test]
async fn a_landed_first_send_opens_the_order_and_a_later_failure_stops_it() {
    let mut fake = Fake {
        placed: sending(),
        live: true,
        ..Fake::new(true)
    };
    fake.info.get_mut().stops.clear();
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -482)]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    world.add(trailing("SOL"), 0).await.unwrap();
    let placements = || {
        fake.sims
            .borrow()
            .iter()
            .filter_map(|tx| match tx {
                Tx::PlaceStop { trigger, .. } => Some(*trigger),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut lines = Vec::new();
    for (slot, tick) in &tape() {
        world.on_tick(tick, *slot).await;
        lines.extend(order_lines(&drain(&mut rx)));
        let p = placements();
        if p.len() == 1 && lines.iter().all(|l| !l.contains("Armed")) {
            assert_eq!(
                lines,
                [
                    "o1 order Placing: placing on Phoenix",
                    "o1 order Placing: sending to Phoenix, waiting for the chain to confirm"
                ]
            );
            fake.info.borrow_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, p[0])])]);
            world.on_landed(landing("confirmed", None)).await;
            lines.extend(order_lines(&drain(&mut rx)));
            assert!(
                lines
                    .last()
                    .is_some_and(|l| l.starts_with("o1 order Armed: native stop at ")),
                "{lines:#?}"
            );
        } else if p.len() == 2 {
            world
                .on_landed(landing(
                    "failed",
                    Some("the RPC refused it: BlockhashNotFound"),
                ))
                .await;
            lines.extend(order_lines(&drain(&mut rx)));
            break;
        }
    }
    assert_eq!(
        lines.last().map(String::as_str),
        Some(
            "o1 order Error: stopped: a later send wasn't placed: the RPC refused it: BlockhashNotFound. What it placed before stays on Phoenix"
        ),
        "{lines:#?}"
    );
}

/// A live order with nothing to send yet (a time exit) opens after a few quiet ticks.
#[tokio::test]
async fn a_live_order_with_nothing_to_send_opens_after_a_few_ticks() {
    let fake = Rc::new(Fake {
        live: true,
        ..Fake::new(true)
    });
    let (mut world, mut rx) = live_world(fake);
    world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::TimeExit {
                    at_unix_ms: i64::MAX / 2,
                    close_pct: 100.0,
                },
            },
            0,
        )
        .await
        .unwrap();
    let tape = tape();
    for (arrived, tick) in &tape[..40] {
        world.on_tick(tick, *arrived).await;
    }
    let lines = order_lines(&drain(&mut rx));
    assert_eq!(
        lines.first().map(String::as_str),
        Some("o1 order Placing: placing on Phoenix")
    );
    assert!(
        lines
            .last()
            .is_some_and(|l| l.starts_with("o1 order Armed")),
        "{lines:#?}"
    );
}

/// A simulated order on a live trader opens at once: nothing will be sent.
#[tokio::test]
async fn a_simulated_order_on_a_live_trader_opens_at_once() {
    let fake = Rc::new(Fake {
        placed: sending(),
        live: true,
        ..Fake::new(true)
    });
    let (mut world, mut rx) = live_world(fake);
    world
        .add(
            NewOrder {
                simulate: true,
                ..trailing("SOL")
            },
            0,
        )
        .await
        .unwrap();
    let lines = order_lines(&drain(&mut rx));
    assert!(lines[0].starts_with("o1 order Armed"), "{lines:#?}");
}

/// A simulation of a live trader's order that is sent for real is only the check before
/// sending: no "simulated" transaction for it. An order armed with Simulate still has its own.
#[tokio::test]
async fn a_live_orders_pre_send_check_is_not_a_transaction() {
    for simulate in [false, true] {
        let fake = Rc::new(Fake {
            live: true,
            ..Fake::new(true)
        });
        let (mut world, mut rx) = live_world(fake);
        world
            .add(
                NewOrder {
                    simulate,
                    ..trailing("SOL")
                },
                0,
            )
            .await
            .unwrap();
        for (slot, tick) in &tape()[..20] {
            world.on_tick(tick, *slot).await;
        }
        let sims = drain(&mut rx)
            .into_iter()
            .filter(|l| l.starts_with("o1 sim"))
            .count();
        assert_eq!(sims > 0, simulate, "simulate={simulate}");
    }
}

/// A ratchet the network kept from sending (a blockhash the node didn't know) doesn't stop
/// the trail: it stays armed and places the same stop again after its backoff.
#[tokio::test]
async fn a_ratchet_the_network_failed_to_send_is_tried_again() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(crate::live::Outcome {
        signature: Some("5ig".into()),
        status: Some("confirmed".into()),
        refused: None,
        error: None,
        retry: false,
    });
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::Trailing {
                    trail_bps: 80,
                    min_step_ticks: 5,
                    min_interval_slots: 25,
                    backstop_slots: 20,
                },
            },
            0,
        )
        .await
        .unwrap();
    let tick = |slot: u64, mark_price: f64| MarkTick {
        symbol: "SOL".into(),
        slot,
        slot_index: 0,
        mark_price,
    };
    // Arms over the stop at 60.06: the trail's first stop is no tighter.
    world.on_tick(&tick(1_000, 59.60), 1_000).await;
    fake.unreached
        .borrow_mut()
        .push("the simulation failed: the network didn't recognise the recent blockhash".into());
    world.on_tick(&tick(1_100, 59.40), 1_100).await;
    let mut last = || {
        let mut order = None;
        while let Ok(p) = rx.try_recv() {
            if let Event::Order { order: o } = p.event
                && o.order_id == id
            {
                order = Some(o);
            }
        }
        order.unwrap()
    };
    let order = last();
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
    assert_eq!(
        order.detail,
        "the stop wasn't moved, the network failed: the simulation failed: the network didn't \
         recognise the recent blockhash. Trying again"
    );
    // Backoff: 25 slots doubled once. Not yet at 1,149; at 1,150 it places 59.88 again,
    // the mark unchanged. Placed, the interval is back to 25 slots: 59.67 at 1,175.
    world.on_tick(&tick(1_149, 59.40), 1_149).await;
    assert_eq!(fake.sims.borrow().len(), 1, "still backing off");
    world.on_tick(&tick(1_150, 59.40), 1_150).await;
    world.on_tick(&tick(1_175, 59.19), 1_175).await;
    let placed: Vec<_> = fake
        .sims
        .borrow()
        .iter()
        .filter_map(|tx| match tx {
            Tx::PlaceStop {
                trigger, replace, ..
            } => Some((*trigger, *replace)),
            _ => None,
        })
        .collect();
    assert_eq!(
        placed,
        vec![(5988, Some(3)), (5988, Some(3)), (5967, Some(3))]
    );
    let order = last();
    assert_eq!(
        (order.state, order.detail.as_str()),
        (OrderState::Armed, "native stop at 59.67")
    );
}

/// A ratchet the mark on chain held back (the mark came back toward the stop by signing)
/// doesn't stop an open trail: it stays armed and places the same stop again after its
/// backoff.
#[tokio::test]
async fn a_ratchet_the_mark_held_back_is_tried_again() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(crate::live::Outcome {
        signature: Some("5ig".into()),
        status: Some("confirmed".into()),
        refused: None,
        error: None,
        retry: false,
    });
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::Trailing {
                trail_bps: 80,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            }),
            0,
        )
        .await
        .unwrap();
    // Arms over the stop at 60.06 and opens after five ticks with nothing to send.
    for slot in 1_000..1_005 {
        world.on_tick(&sol(slot, 59.60), slot).await;
    }
    assert_eq!(last_view(&mut rx, &id).state, OrderState::Armed);
    fake.unreached.borrow_mut().push(format!(
        "{}refused to sign the final transaction: a short's stop must sit at least 0.10% above \
         the mark: its trigger is 5988 ticks, the mark 5984 (0.06% above)",
        crate::live::MARK_HELD
    ));
    world.on_tick(&sol(1_100, 59.40), 1_100).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Armed,
            "the stop wasn't moved, held back by the mark on chain: refused to sign the final \
             transaction: a short's stop must sit at least 0.10% above the mark: its trigger is \
             5988 ticks, the mark 5984 (0.06% above). Trying again"
        )
    );
    world.on_tick(&sol(1_149, 59.40), 1_149).await;
    assert_eq!(fake.sims.borrow().len(), 1, "still backing off");
    world.on_tick(&sol(1_150, 59.40), 1_150).await;
    let placed: Vec<_> = fake
        .sims
        .borrow()
        .iter()
        .filter_map(|tx| match tx {
            Tx::PlaceStop { trigger, .. } => Some(*trigger),
            _ => None,
        })
        .collect();
    assert_eq!(placed, vec![5988, 5988]);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (OrderState::Armed, "native stop at 59.88")
    );
}

/// An order's first send the mark on chain held back is refused, not held: arming says why
/// at once.
#[tokio::test]
async fn a_first_send_the_mark_held_back_is_not_placed() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    let why = format!(
        "{}the mark on chain is 51 slots old (at most 50): too stale to check the order's \
         triggers against",
        crate::live::MARK_HELD
    );
    fake.unreached = std::cell::RefCell::new(vec![why.clone()]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::Breakeven {
                trigger_profit_pct: 2.0,
            }),
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 63.30), 1_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail),
        (OrderState::NotPlaced, format!("not placed: {why}"))
    );
    world.on_tick(&sol(1_100, 63.30), 1_100).await;
    assert_eq!(fake.sims.borrow().len(), 1, "not sent again");
}

/// A position with two stops on Phoenix: an order that moves its stop isn't armed, since it
/// would move one and leave the other. Orders that don't move it still arm.
#[tokio::test]
async fn an_order_is_not_armed_to_move_one_of_two_stops_on_phoenix() {
    let mut fake = Fake::new(true);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(1, 5893), (4, 5850)])]);
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    let (mut world, _rx) = live_world(Rc::new(fake));
    let refused = "This SOL position has 2 stops on Phoenix (#1 at 58.93, #4 at 58.5), placed in \
                   Phoenix's UI or by another app. Cancel all but one of them first: Ratchet \
                   would move one and leave the others";
    assert_eq!(world.add(trailing("SOL"), 0).await.unwrap_err(), refused);
    assert_eq!(
        world
            .add(
                live_order(OrderSpec::Breakeven {
                    trigger_profit_pct: 2.0,
                }),
                0,
            )
            .await
            .unwrap_err(),
        refused
    );
    let protect = |symbols| {
        live_order(OrderSpec::AutoProtect {
            trail_bps: 150,
            symbols,
        })
    };
    assert_eq!(world.add(protect(None), 0).await.unwrap_err(), refused);
    world
        .add(protect(Some(vec!["BTC".into()])), 0)
        .await
        .unwrap();
    world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: TAPE_START_MS + 60_000,
                close_pct: 50.0,
            }),
            0,
        )
        .await
        .unwrap();
}

/// After a restart, an order whose position has a second stop on Phoenix waits, and is armed
/// again once that stop is gone.
#[tokio::test]
async fn a_resumed_order_waits_while_another_app_has_a_stop_on_its_position() {
    let mut fake = Fake::new(true);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(1, 5893), (4, 5850)])]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let view = OrderView {
        simulate: false,
        order_id: "ord-1".into(),
        trader: DEMO_TRADER.into(),
        symbol: "SOL".into(),
        spec: trailing("SOL").spec,
        state: OrderState::Armed,
        detail: String::new(),
        created_ms: 5,
    };
    world.restore(crate::persist::RuntimeState {
        orders: BTreeMap::from([("ord-1".to_string(), view)]),
        memory: BTreeMap::new(),
        pending: BTreeMap::new(),
        held: BTreeMap::new(),
    });
    assert!(world.resume_ready().await, "still waiting");
    let order = last_view(&mut rx, "ord-1");
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Armed,
            "resuming after a restart: This SOL position has 2 stops on Phoenix (#1 at 58.93, #4 \
             at 58.5), placed in Phoenix's UI or by another app. Cancel all but one of them \
             first: Ratchet would move one and leave the others; trying again"
        )
    );
    fake.info.borrow_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(1, 5893)])]);
    assert!(!world.resume_ready().await, "resumed");
    let order = last_view(&mut rx, "ord-1");
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Armed,
            "waiting for the first SOL mark; will ratchet native stop #1 (now at 58.93)"
        )
    );
}

/// The order's last published view, from the events since the last call.
fn last_view(rx: &mut broadcast::Receiver<Published>, id: &str) -> OrderView {
    let mut order = None;
    while let Ok(p) = rx.try_recv() {
        if let Event::Order { order: o } = p.event
            && o.order_id == id
        {
            order = Some(o);
        }
    }
    order.expect("an order event")
}

fn sol(slot: u64, mark_price: f64) -> MarkTick {
    MarkTick {
        symbol: "SOL".into(),
        slot,
        slot_index: 0,
        mark_price,
    }
}

fn live_order(spec: OrderSpec) -> NewOrder {
    NewOrder {
        simulate: false,
        trader: DEMO_TRADER.into(),
        symbol: "SOL".into(),
        spec,
    }
}

const DOWN: &str = "couldn't read a blockhash: 503 from the RPC";

/// A breakeven whose stop the network kept from going out holds it and sends it again after
/// the backoff, instead of stopping. Its first send not out yet, it is still placing.
#[tokio::test]
async fn a_breakeven_stop_the_network_failed_to_send_goes_again() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(crate::live::Outcome {
        signature: Some("5ig".into()),
        status: Some("confirmed".into()),
        refused: None,
        error: None,
        retry: false,
    });
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::Breakeven {
                trigger_profit_pct: 2.0,
            }),
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 63.30), 1_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Placing,
            "not sent, the network failed: couldn't read a blockhash: 503 from the RPC. Trying again"
        )
    );
    world.on_tick(&sol(1_049, 63.30), 1_049).await;
    assert_eq!(fake.sims.borrow().len(), 1, "still backing off");
    world.on_tick(&sol(1_050, 63.30), 1_050).await;
    let stop = Tx::PlaceStop {
        symbol: "SOL".into(),
        side: PositionSide::Long,
        trigger: 6200,
        replace: Some(1),
    };
    assert_eq!(*fake.sims.borrow(), vec![stop.clone(), stop]);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (OrderState::Done, "native stop at entry 62")
    );
}

/// A time exit's close the network kept from going out isn't one of its three tries: it goes
/// again after a backoff that doubles each time, at the mark then, until it is sent.
#[tokio::test]
async fn a_close_the_network_failed_to_send_goes_again_at_the_mark_then() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.chain_after = Some(0);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into(); 4]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: 1_000,
                close_pct: 100.0,
            }),
            0,
        )
        .await
        .unwrap();
    // Fails at 1,000, 1,050, 1,150 and 1,350; sent at 1,750 (50, 100, 200, 400 slots apart).
    for (slot, price) in [
        (1_000, 60.00),
        (1_049, 60.10),
        (1_050, 60.20),
        (1_149, 60.30),
        (1_150, 60.40),
        (1_350, 60.50),
        (1_749, 60.60),
        (1_750, 60.70),
    ] {
        world.on_tick(&sol(slot, price), slot).await;
        if slot == 1_350 {
            let order = last_view(&mut rx, &id);
            assert_eq!(
                (order.state, order.detail.as_str()),
                (
                    OrderState::Placing,
                    "not sent, the network failed: couldn't read a blockhash: 503 from the RPC. Trying again"
                )
            );
        }
    }
    let closes: Vec<_> = fake
        .sims
        .borrow()
        .iter()
        .map(|tx| match tx {
            Tx::Close {
                base_lots, mark, ..
            } => (*base_lots, *mark),
            tx => panic!("{tx:?}"),
        })
        .collect();
    assert_eq!(
        closes,
        vec![
            (482, 6000),
            (482, 6020),
            (482, 6040),
            (482, 6050),
            (482, 6070)
        ]
    );
    world.on_tick(&sol(1_751, 60.70), 4_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (OrderState::Done, "done: closed 100%")
    );
}

/// A close held while the network was down isn't sent from the older size once the position
/// has shrunk: the order sizes it again from the position now.
#[tokio::test]
async fn a_held_close_is_sized_again_when_the_position_shrank() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.chain_after = Some(0);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = live_world(fake.clone());
    world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: 1_000,
                close_pct: 100.0,
            }),
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 60.00), 1_000).await;
    // The keeper fills 282 lots meanwhile; the next read shows it.
    fake.info.borrow_mut().positions.insert("SOL".into(), 200);
    world.on_tick(&sol(1_050, 60.20), 10_000).await;
    world.on_tick(&sol(1_051, 60.20), 10_001).await;
    let sizes: Vec<_> = fake
        .sims
        .borrow()
        .iter()
        .filter_map(|tx| match tx {
            Tx::Close { base_lots, .. } => Some(*base_lots),
            _ => None,
        })
        .collect();
    assert_eq!(sizes, vec![482, 200]);
}

/// Auto-protect hands a stop the network kept from going out to the trailing stop that asked
/// for it, which places its trail again itself.
#[tokio::test]
async fn auto_protect_lets_its_trailing_stop_retry_an_unsent_placement() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(crate::live::Outcome {
        signature: Some("5ig".into()),
        status: Some("confirmed".into()),
        refused: None,
        error: None,
        retry: false,
    });
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::AutoProtect {
                trail_bps: 80,
                symbols: None,
            }),
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 60.00), 1_000).await;
    world.on_tick(&sol(1_001, 60.00), 1_001).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Armed,
            "SOL: the stop wasn't moved, the network failed: couldn't read a blockhash: 503 from \
             the RPC. Trying again"
        )
    );
}

/// After 30 minutes of network failures in a row an order stops, and says where its stop on
/// Phoenix still is, instead of trying forever.
#[tokio::test]
async fn an_order_stops_after_thirty_minutes_of_network_failures() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(crate::live::Outcome {
        signature: Some("5ig".into()),
        status: Some("confirmed".into()),
        refused: None,
        error: None,
        retry: false,
    });
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into(); 100]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::Trailing {
                trail_bps: 80,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            }),
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 59.60), 1_000).await;
    // The first failure at 1 s, then one every five minutes, each past its backoff.
    for k in 0..=5u64 {
        world
            .on_tick(&sol(1_100 + 2_000 * k, 59.40), 1_000 + 300_000 * k)
            .await;
    }
    let order = last_view(&mut rx, &id);
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
    assert_eq!(fake.sims.borrow().len(), 6);
    world.on_tick(&sol(13_100, 59.40), 1_000 + 1_800_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "stopped after 30 minutes of network failures; the stop on Phoenix is still at 60.06"
        )
    );
    world.on_tick(&sol(20_000, 59.40), 1_000 + 2_400_000).await;
    assert_eq!(fake.sims.borrow().len(), 7, "nothing more once stopped");
}

/// Sends the mark on chain keeps holding back stop the order after 30 minutes too, saying
/// what held the last one back.
#[tokio::test]
async fn an_order_stops_after_thirty_minutes_of_sends_the_mark_held_back() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    let held = format!(
        "{}the mark on chain is 51 slots old (at most 50): too stale to check the order's \
         triggers against",
        crate::live::MARK_HELD
    );
    fake.unreached = std::cell::RefCell::new(vec![held; 100]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            live_order(OrderSpec::Trailing {
                trail_bps: 80,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            }),
            0,
        )
        .await
        .unwrap();
    for slot in 1_000..1_005 {
        world.on_tick(&sol(slot, 59.60), 1_000).await;
    }
    for k in 0..=5u64 {
        world
            .on_tick(&sol(1_100 + 2_000 * k, 59.40), 1_000 + 300_000 * k)
            .await;
    }
    let order = last_view(&mut rx, &id);
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
    world.on_tick(&sol(13_100, 59.40), 1_000 + 1_800_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "stopped after 30 minutes of trying again, the last time held back by the mark on \
             chain: the mark on chain is 51 slots old (at most 50): too stale to check the \
             order's triggers against; the stop on Phoenix is still at 60.06"
        )
    );
}

/// A trail resumed after a restart over the stop it landed itself names it as its own stop,
/// not the trader's.
#[test]
fn a_trail_resumed_over_its_own_stop_says_so() {
    let mut info = Fake::new(true).info.into_inner();
    info.positions = BTreeMap::from([("SOL".to_string(), -16)]);
    info.stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    let spec = OrderSpec::Trailing {
        trail_bps: 80,
        min_step_ticks: 5,
        min_interval_slots: 25,
        backstop_slots: 20,
    };
    let build = || super::machine::build(&spec, "SOL", &info, metadata(), "o1", None).unwrap();
    let marks = BTreeMap::from([("SOL".to_string(), 5960)]);
    let ctx = super::machine::Ctx {
        metadata: metadata(),
        marks: &marks,
        positions: &info.positions,
        take_profits: &info.take_profits,
        resting: &info.resting,
        sequences: &info.sequences,
        health: None,
        now_ms: 0,
    };
    let landed = SimResult {
        ok: true,
        live: Some(crate::live::Outcome {
            signature: Some("5ig".into()),
            status: Some("confirmed".into()),
            refused: None,
            error: None,
            retry: false,
        }),
        ..SimResult::default()
    };
    let mut before = build();
    before.on_sim(
        &ctx,
        &Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 6006,
            replace: Some(3),
        },
        &landed,
    );
    let memory = before.memory().unwrap();
    let detail = |recall: Option<&serde_json::Value>| {
        let mut m = build();
        if let Some(memory) = recall {
            m.recall(memory);
        }
        m.on_mark(&ctx, &sol(1_000, 59.60), 5960);
        m.state()
    };
    assert_eq!(
        detail(Some(&memory)),
        (OrderState::Armed, "native stop at 60.06".into())
    );
    assert_eq!(
        detail(None),
        (
            OrderState::Armed,
            "native stop at 60.06 (the trader's own)".into()
        )
    );
}

/// A held close that comes due while another send of its trader is still landing waits for
/// the next mark instead of being skipped and lost.
#[tokio::test]
async fn a_held_close_waits_while_another_send_of_its_trader_lands() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = sending();
    fake.chain_after = Some(0);
    fake.info.get_mut().entries = BTreeMap::from([("SOL".to_string(), (482, -298_840_000))]);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = live_world(fake.clone());
    world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: 1_000,
                close_pct: 100.0,
            }),
            0,
        )
        .await
        .unwrap();
    world
        .add(
            live_order(OrderSpec::Breakeven {
                trigger_profit_pct: 2.0,
            }),
            0,
        )
        .await
        .unwrap();
    // The close fails on the network; then the breakeven's stop goes out and is landing
    // when the close comes due.
    world.on_tick(&sol(1_000, 60.00), 1_000).await;
    world.on_tick(&sol(1_010, 63.30), 1_010).await;
    world.on_tick(&sol(1_050, 63.30), 1_050).await;
    world.on_landed(landing("confirmed", None)).await;
    world.on_tick(&sol(1_051, 63.30), 1_051).await;
    let closes = fake
        .sims
        .borrow()
        .iter()
        .filter(|tx| matches!(tx, Tx::Close { .. }))
        .count();
    assert_eq!(closes, 2);
}

fn confirmed() -> crate::live::Outcome {
    crate::live::Outcome {
        signature: Some("5ig".into()),
        status: Some("confirmed".into()),
        refused: None,
        error: None,
        retry: false,
    }
}

fn newer_view(rx: &mut broadcast::Receiver<Published>, id: &str) -> Option<OrderView> {
    let mut order = None;
    while let Ok(p) = rx.try_recv() {
        if let Event::Order { order: o } = p.event
            && o.order_id == id
        {
            order = Some(o);
        }
    }
    order
}

/// A live trailing stop over the trader's stop #3 at 60.06 on a 16-lot SOL short. It arms
/// over it at 59.60 (nothing placed) and opens; then the chain shows `position` lots and the next read
/// hands it to the order at the same mark. Returns what it sent and its last state.
async fn trailing_after(position: i64, placed: crate::live::Outcome) -> (Vec<Tx>, OrderView) {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(placed);
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::Trailing {
                    trail_bps: 80,
                    min_step_ticks: 5,
                    min_interval_slots: 25,
                    backstop_slots: 20,
                },
            },
            0,
        )
        .await
        .unwrap();
    for k in 0..5 {
        world.on_tick(&sol(1_000 + k, 59.60), 1_000).await;
    }
    assert!(
        fake.sims.borrow().is_empty(),
        "armed over the trader's stop"
    );
    let armed = last_view(&mut rx, &id);
    assert_eq!(armed.state, OrderState::Armed);
    fake.info
        .borrow_mut()
        .positions
        .insert("SOL".into(), position);
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    let sims = fake.sims.borrow().clone();
    (sims, newer_view(&mut rx, &id).unwrap_or(armed))
}

#[tokio::test]
async fn a_trailing_stop_is_placed_again_for_the_lots_a_position_grew_by() {
    let (sims, order) = trailing_after(-24, confirmed()).await;
    assert_eq!(
        sims,
        vec![Tx::PlaceStop {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            trigger: 6006,
            replace: Some(3),
        }]
    );
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
}

#[tokio::test]
async fn a_trailing_stop_whose_grown_position_is_over_the_cap_stops_and_says_why() {
    let (sims, order) = trailing_after(
        -24,
        crate::live::Outcome::refused(
            "notional cap: could fill 15.42 USDC, the cap is 15.00".into(),
        ),
    )
    .await;
    assert_eq!(sims.len(), 1);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "stopped: a later send wasn't placed: notional cap: could fill 15.42 USDC, the cap \
             is 15.00. What it placed before stays on Phoenix"
        )
    );
}

#[tokio::test]
async fn a_trailing_stop_leaves_its_stop_alone_when_the_position_shrinks() {
    let (sims, order) = trailing_after(-8, confirmed()).await;
    assert_eq!(sims, vec![]);
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
}

#[tokio::test]
async fn a_trailing_stop_on_a_closed_position_is_done_and_says_its_stop_stays() {
    let (sims, order) = trailing_after(0, confirmed()).await;
    assert_eq!(sims, vec![]);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Done,
            "the SOL position is closed: nothing left to protect. Its stop at 60.06 stays on \
             Phoenix: cancel it there, or it acts on the next SOL position"
        )
    );
}

#[tokio::test]
async fn a_trailing_stop_on_a_flipped_position_stops_with_an_error() {
    let (sims, order) = trailing_after(5, confirmed()).await;
    assert_eq!(sims, vec![]);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "the SOL position flipped to 5 lots: this stop was for the other side and stops. \
             Its stop at 60.06 stays on Phoenix: cancel it there"
        )
    );
}

/// A live take-profit ladder on the 482-lot SOL long: half at 62, half at 64, placed as two
/// legs at the first mark. Returns the fake, the world, its events and the order id.
async fn live_ladder() -> (
    Rc<Fake>,
    World<Fake>,
    broadcast::Receiver<Published>,
    String,
) {
    live_ladder_in(None).await
}

/// [`live_ladder`], keeping its orders in `store`.
async fn live_ladder_in(
    store: Option<std::sync::Arc<crate::persist::Store>>,
) -> (
    Rc<Fake>,
    World<Fake>,
    broadcast::Receiver<Published>,
    String,
) {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(confirmed());
    let fake = Rc::new(fake);
    let (mut world, rx) = stored_world(fake.clone(), store);
    let id = world
        .add(
            NewOrder {
                simulate: false,
                trader: DEMO_TRADER.into(),
                symbol: "SOL".into(),
                spec: OrderSpec::ScaleOut {
                    levels: vec![
                        ScaleLevel {
                            price: 62.0,
                            pct: 50,
                        },
                        ScaleLevel {
                            price: 64.0,
                            pct: 50,
                        },
                    ],
                },
            },
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 59.60), 1_000).await;
    assert_eq!(
        *fake.sims.borrow(),
        vec![Tx::PlaceTakeProfits {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            legs: vec![(6200, 241), (6400, 241)],
            cancel: vec![],
        }]
    );
    (fake, world, rx, id)
}

#[tokio::test]
async fn take_profit_legs_are_cancelled_and_placed_again_scaled_to_a_shrunk_position() {
    let (fake, mut world, mut rx, id) = live_ladder().await;
    {
        let mut info = fake.info.borrow_mut();
        info.positions.insert("SOL".into(), 200);
        info.take_profits
            .insert("SOL".into(), vec![(2, 6200, Some(241))]);
    }
    // One leg isn't on chain in this read: nothing is re-placed until both are seen.
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    assert_eq!(fake.sims.borrow().len(), 1);
    fake.info.borrow_mut().take_profits.insert(
        "SOL".into(),
        vec![(2, 6200, Some(241)), (4, 6400, Some(241))],
    );
    world.on_tick(&sol(1_020, 59.60), 5_000).await;
    assert_eq!(
        fake.sims.borrow()[1..],
        [Tx::PlaceTakeProfits {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            legs: vec![(6200, 100), (6400, 100)],
            cancel: vec![2, 4],
        }]
    );
    // Placed: the ladder carries on with the smaller legs, and doesn't re-place them again.
    fake.info.borrow_mut().take_profits.insert(
        "SOL".into(),
        vec![(5, 6200, Some(100)), (6, 6400, Some(100))],
    );
    world.on_tick(&sol(1_030, 59.60), 7_000).await;
    assert_eq!(fake.sims.borrow().len(), 2);
    let order = last_view(&mut rx, &id);
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
}

#[tokio::test]
async fn take_profit_legs_stay_when_the_position_grows() {
    let (fake, mut world, mut rx, id) = live_ladder().await;
    {
        let mut info = fake.info.borrow_mut();
        info.positions.insert("SOL".into(), 600);
        info.take_profits.insert(
            "SOL".into(),
            vec![(2, 6200, Some(241)), (4, 6400, Some(241))],
        );
    }
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    assert_eq!(fake.sims.borrow().len(), 1);
    let order = last_view(&mut rx, &id);
    assert_eq!(order.state, OrderState::Armed, "{}", order.detail);
}

#[tokio::test]
async fn a_take_profit_ladder_on_a_closed_position_is_done_and_says_its_legs_stay() {
    let (fake, mut world, mut rx, id) = live_ladder().await;
    fake.info.borrow_mut().positions.insert("SOL".into(), 0);
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    assert_eq!(fake.sims.borrow().len(), 1);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Done,
            "the SOL position is closed: the take-profit ladder stops. Its legs stay on \
             Phoenix: cancel them there, or they act on the next SOL position"
        )
    );
}

#[tokio::test]
async fn a_take_profit_ladder_on_a_flipped_position_stops_with_an_error() {
    let (fake, mut world, mut rx, id) = live_ladder().await;
    fake.info.borrow_mut().positions.insert("SOL".into(), -30);
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    assert_eq!(fake.sims.borrow().len(), 1);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "the SOL position flipped to -30 lots: the take-profit ladder was for the other \
             side and stops. Its legs stay on Phoenix: cancel them there"
        )
    );
}

/// A scale-out whose legs were scaled down to a shrunk position keeps the smaller chunks
/// across a restart: a level that fires after it closes its share of what is left, not of
/// the position it was armed on.
#[tokio::test]
async fn a_scale_out_keeps_its_scaled_down_chunks_across_a_restart() {
    let store = std::sync::Arc::new(
        crate::persist::Store::open(crate::persist::test_dir("scaled")).unwrap(),
    );
    let (fake, mut world, _rx, _) = live_ladder_in(Some(store.clone())).await;
    {
        let mut info = fake.info.borrow_mut();
        info.positions.insert("SOL".into(), 200);
        info.take_profits.insert(
            "SOL".into(),
            vec![(2, 6200, Some(241)), (4, 6400, Some(241))],
        );
    }
    world.on_tick(&sol(1_020, 59.60), 5_000).await;
    fake.info.borrow_mut().take_profits.insert(
        "SOL".into(),
        vec![(5, 6200, Some(100)), (6, 6400, Some(100))],
    );
    world.on_tick(&sol(1_030, 59.60), 7_000).await;
    assert_eq!(fake.sims.borrow().len(), 2);
    drop(world);

    let (mut world, mut rx) = stored_world(fake.clone(), Some(store.clone()));
    world.restore(store.runtime());
    assert!(!world.resume_ready().await);
    fake.sims.borrow_mut().clear();
    // Level 1 crosses; the keeper fills nothing here, so the backstop closes the level's lots.
    world.on_tick(&sol(1_040, 62.10), 9_000).await;
    let due = 1_040 + crate::trailing::DEFAULT_BACKSTOP_SLOTS;
    world.on_tick(&sol(due, 62.10), 11_000).await;
    let closes: Vec<u64> = fake
        .sims
        .borrow()
        .iter()
        .filter_map(|tx| match tx {
            Tx::Close { base_lots, .. } => Some(*base_lots),
            _ => None,
        })
        .collect();
    // The fake's position doesn't move, so the order closes again; the first is the point.
    assert_eq!(closes.first(), Some(&100), "{:?}", drain(&mut rx));
}

/// A fired order whose close the network kept from going out sends it after a restart, once
/// its backoff has passed, at the mark then, and isn't armed again.
#[tokio::test]
async fn a_close_held_at_a_restart_is_sent_after_it() {
    let store =
        std::sync::Arc::new(crate::persist::Store::open(crate::persist::test_dir("held")).unwrap());
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.chain_after = Some(0);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = stored_world(fake.clone(), Some(store.clone()));
    let id = world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: 10_000,
                close_pct: 100.0,
            }),
            0,
        )
        .await
        .unwrap();
    for slot in 1_000..1_006 {
        world.on_tick(&sol(slot, 60.00), slot).await;
    }
    // Fires and its close fails on the network: due again at 1,010 + 50.
    world.on_tick(&sol(1_010, 60.00), 10_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Fired,
            "not sent, the network failed: couldn't read a blockhash: 503 from the RPC. Trying again"
        )
    );
    assert_eq!(fake.sims.borrow().len(), 1);
    drop(world);

    let mut fresh = Fake::new(true);
    fresh.live = true;
    fresh.chain_after = Some(0);
    let fresh = Rc::new(fresh);
    let (mut world, mut rx) = stored_world(fresh.clone(), Some(store.clone()));
    world.restore(store.runtime());
    assert!(!world.resume_ready().await);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Fired,
            "resumed after a restart only to send the close the network held: 482 lots of the SOL position"
        )
    );
    // Past its backoff, but no SOL mark since the restart: it waits rather than go at none.
    let btc = MarkTick {
        symbol: "BTC".into(),
        ..sol(1_070, 46_000.0)
    };
    world.on_tick(&btc, 20_000).await;
    assert!(fresh.sims.borrow().is_empty(), "not before a SOL mark");
    world.on_tick(&sol(1_059, 60.40), 20_001).await;
    assert!(fresh.sims.borrow().is_empty(), "not before its backoff");
    world.on_tick(&sol(1_060, 60.50), 20_002).await;
    let closes: Vec<_> = fresh
        .sims
        .borrow()
        .iter()
        .map(|tx| match tx {
            Tx::Close {
                base_lots, mark, ..
            } => (*base_lots, *mark),
            tx => panic!("{tx:?}"),
        })
        .collect();
    assert_eq!(closes, vec![(482, 6050)]);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Done,
            "done after a restart: the SOL position is closed"
        )
    );
    // Finished, it holds nothing for the next run.
    assert!(store.runtime().held.is_empty());
}

/// A live time exit closing `close_pct`, fired at 10,000 ms (slot 1,010) with its close held
/// by a network failure, kept in a new store. Returns the store and the order id.
async fn fired_with_a_held_close(
    close_pct: f64,
) -> (std::sync::Arc<crate::persist::Store>, String) {
    let store =
        std::sync::Arc::new(crate::persist::Store::open(crate::persist::test_dir("held")).unwrap());
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.chain_after = Some(0);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = stored_world(fake.clone(), Some(store.clone()));
    let id = world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: 10_000,
                close_pct,
            }),
            0,
        )
        .await
        .unwrap();
    for slot in 1_000..1_006 {
        world.on_tick(&sol(slot, 60.00), slot).await;
    }
    world.on_tick(&sol(1_010, 60.00), 10_000).await;
    (store, id)
}

/// A whole-position close held at a restart closes what is left if the keeper or the trader
/// shrank the position meanwhile. A partial one isn't sent from an older read: the order
/// stops and says why.
#[tokio::test]
async fn a_close_held_at_a_restart_is_sized_from_the_position_after_it() {
    for (pct, closes, state, detail) in [
        (
            100.0,
            vec![200],
            OrderState::Done,
            "done after a restart: the SOL position is closed",
        ),
        (
            50.0,
            vec![],
            OrderState::Error,
            "not sent after the restart: the SOL position changed while the close was held. \
             Check it and arm the order again",
        ),
    ] {
        let (store, id) = fired_with_a_held_close(pct).await;
        let mut fresh = Fake::new(true);
        fresh.live = true;
        fresh.chain_after = Some(0);
        fresh.info.borrow_mut().positions.insert("SOL".into(), 200);
        let fresh = Rc::new(fresh);
        let (mut world, mut rx) = stored_world(fresh.clone(), Some(store.clone()));
        world.restore(store.runtime());
        assert!(!world.resume_ready().await);
        world.on_tick(&sol(1_060, 60.50), 20_000).await;
        let sent: Vec<u64> = fresh
            .sims
            .borrow()
            .iter()
            .filter_map(|tx| match tx {
                Tx::Close { base_lots, .. } => Some(*base_lots),
                _ => None,
            })
            .collect();
        assert_eq!(sent, closes, "{pct}%");
        let order = last_view(&mut rx, &id);
        assert_eq!((order.state, order.detail.as_str()), (state, detail));
    }
}

/// The 30-minute limit on network failures counts from the first failure, across a restart:
/// an order built again after it doesn't start a new run of failures.
#[tokio::test]
async fn thirty_minutes_of_network_failures_count_across_a_restart() {
    let store = std::sync::Arc::new(
        crate::persist::Store::open(crate::persist::test_dir("limit")).unwrap(),
    );
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.chain_after = Some(0);
    fake.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fake = Rc::new(fake);
    let (mut world, _rx) = stored_world(fake.clone(), Some(store.clone()));
    let id = world
        .add(
            live_order(OrderSpec::TimeExit {
                at_unix_ms: 1_000,
                close_pct: 100.0,
            }),
            0,
        )
        .await
        .unwrap();
    // Fires at once and its close fails: still placing, so it is built again after a restart.
    world.on_tick(&sol(1_000, 60.00), 1_000).await;
    drop(world);

    let mut fresh = Fake::new(true);
    fresh.live = true;
    fresh.unreached = std::cell::RefCell::new(vec![DOWN.into()]);
    let fresh = Rc::new(fresh);
    let (mut world, mut rx) = stored_world(fresh.clone(), Some(store.clone()));
    world.restore(store.runtime());
    assert!(!world.resume_ready().await);
    world.on_tick(&sol(1_100, 60.00), 1_000 + 30 * 60_000).await;
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "stopped after 30 minutes of network failures; the stop on Phoenix is still at 58.93"
        )
    );
}

/// A live trailing stop over the trader's stop #3 at 60.06 on a 16-lot SOL short (position
/// sequence 4) crosses at 60.06. Before the backstop is due the chain shows a 7-lot short with
/// sequence `sequence`. Returns the closes it sent and the steps after the crossing.
async fn backstop_after_a_crossing(sequence: u8) -> (Vec<Tx>, Vec<String>) {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(confirmed());
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    fake.info.get_mut().sequences = BTreeMap::from([("SOL".to_string(), 4)]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    world
        .add(
            live_order(OrderSpec::Trailing {
                trail_bps: 80,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            }),
            0,
        )
        .await
        .unwrap();
    world.on_tick(&sol(1_000, 59.60), 1_000).await;
    world.on_tick(&sol(1_001, 60.06), 1_100).await;
    while rx.try_recv().is_ok() {}
    {
        let mut info = fake.info.borrow_mut();
        info.positions.insert("SOL".into(), -7);
        info.stops.clear();
        info.sequences.insert("SOL".into(), sequence);
    }
    world.on_tick(&sol(1_021, 60.10), 5_000).await;
    let mut steps = Vec::new();
    while let Ok(p) = rx.try_recv() {
        if let Event::Step { step, detail, .. } = p.event {
            steps.push(format!("{step}: {detail}"));
        }
    }
    let closes = fake
        .sims
        .borrow()
        .iter()
        .filter(|t| matches!(t, Tx::Close { .. }))
        .cloned()
        .collect();
    (closes, steps)
}

/// The keeper's fill closed the 16-lot short and the trader opened a 7-lot short at once:
/// Phoenix's position sequence moved on, so the backstop leaves the new short alone.
#[tokio::test]
async fn the_backstop_never_closes_a_position_opened_after_its_stop_filled() {
    let (closes, steps) = backstop_after_a_crossing(5).await;
    assert_eq!(closes, vec![]);
    assert_eq!(
        steps,
        vec![
            "closed: the SOL position the stop protected was closed and another opened since: \
             the backstop leaves the new one alone"
        ]
    );
}

/// The same 7 lots, but the keeper filled 9 of the 16 (same sequence): the backstop closes
/// them.
#[tokio::test]
async fn the_backstop_closes_what_the_keeper_left_of_its_own_position() {
    let (closes, _) = backstop_after_a_crossing(4).await;
    assert_eq!(
        closes,
        vec![Tx::Close {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            base_lots: 7,
            mark: 6010,
            client_order_id: 1_021,
        }]
    );
}

/// Level 1 of the live ladder (241 lots at 62) fires with its leg on chain as index 2. The
/// backstop finds the leg still there: it cancels it, in a transaction of its own, and only
/// closes once that has landed, from the read after it.
#[tokio::test]
async fn a_scale_out_backstop_cancels_its_fired_leg_before_it_closes() {
    let (fake, mut world, _rx, _id) = live_ladder().await;
    fake.info.borrow_mut().take_profits.insert(
        "SOL".into(),
        vec![(2, 6200, Some(241)), (4, 6400, Some(241))],
    );
    world.on_tick(&sol(1_100, 62.00), 3_000).await;
    assert_eq!(fake.sims.borrow().len(), 1, "the keeper's turn");
    world.on_tick(&sol(1_120, 62.00), 6_000).await;
    let sims = fake.sims.borrow().clone();
    let Some(&Tx::Close {
        client_order_id, ..
    }) = sims.get(2)
    else {
        panic!("{sims:?}");
    };
    // The fake's closes leave the chain as it was, so the ladder tries again: the first two
    // sends are the point.
    assert_eq!(
        sims[1..3],
        [
            Tx::PlaceTakeProfits {
                symbol: "SOL".into(),
                side: PositionSide::Long,
                legs: vec![],
                cancel: vec![2],
            },
            Tx::Close {
                symbol: "SOL".into(),
                side: PositionSide::Long,
                base_lots: 241,
                mark: 6200,
                client_order_id,
            },
        ]
    );
}

/// The keeper filled the leg, but the conditional-orders read the backstop sees still shows
/// it: the cancel goes, and the read after it shows the keeper's 241 lots gone, so nothing is
/// closed on top.
#[tokio::test]
async fn a_scale_out_backstop_closes_nothing_on_top_of_the_keepers_fill() {
    let (fake, mut world, mut rx, id) = live_ladder().await;
    fake.info.borrow_mut().take_profits.insert(
        "SOL".into(),
        vec![(2, 6200, Some(241)), (4, 6400, Some(241))],
    );
    world.on_tick(&sol(1_100, 62.00), 3_000).await;
    fake.info.borrow_mut().positions.insert("SOL".into(), 241);
    world.on_tick(&sol(1_120, 62.00), 6_000).await;
    assert_eq!(
        fake.sims.borrow()[1..],
        [Tx::PlaceTakeProfits {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            legs: vec![],
            cancel: vec![2],
        }]
    );
    let order = last_view(&mut rx, &id);
    assert_eq!(order.state, OrderState::Fired, "{}", order.detail);
    assert_eq!(
        order.detail,
        "level taken; 1 level(s) left; 241 SOL lots open"
    );
}

/// A live order on a 16-lot SOL short with no stop on chain. Its stop placed at the first mark
/// lands as #4. Returns the fake, the world, its events, the order id and the stop's trigger.
async fn live_short_with_its_own_stop(
    spec: OrderSpec,
) -> (
    Rc<Fake>,
    World<Fake>,
    broadcast::Receiver<Published>,
    String,
    u64,
) {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = sending();
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::new();
    let fake = Rc::new(fake);
    let (mut world, rx) = live_world(fake.clone());
    let id = world.add(live_order(spec), 0).await.unwrap();
    world.on_tick(&sol(1_000, 59.60), 1_000).await;
    world.on_tick(&sol(1_001, 59.60), 1_100).await;
    let trigger = match fake.sims.borrow()[..] {
        [
            Tx::PlaceStop {
                trigger,
                replace: None,
                ..
            },
        ] => trigger,
        ref sims => panic!("{sims:?}"),
    };
    {
        let mut info = fake.info.borrow_mut();
        info.stops.insert("SOL".into(), vec![(4, trigger)]);
        info.resting
            .insert("SOL".into(), vec![own_short_stop(trigger)]);
    }
    world.on_landed(landing("confirmed", None)).await;
    (fake, world, rx, id, trigger)
}

fn own_short_stop(trigger: u64) -> Resting {
    Resting {
        index: 4,
        less: None,
        greater: Some(trigger),
        lots: Some(16),
    }
}

fn trailing_spec() -> OrderSpec {
    OrderSpec::Trailing {
        trail_bps: 80,
        min_step_ticks: 5,
        min_interval_slots: 25,
        backstop_slots: 20,
    }
}

/// The position goes to `position` lots; the order cancels its stop, the cancel lands and the
/// next read no longer shows the stop. Returns what was sent after the stop, the state while
/// cancelling and the last state.
async fn after_its_stop_is_cancelled(
    spec: OrderSpec,
    position: i64,
) -> (Vec<Tx>, OrderView, OrderView, u64) {
    let (fake, mut world, mut rx, id, trigger) = live_short_with_its_own_stop(spec).await;
    fake.info
        .borrow_mut()
        .positions
        .insert("SOL".into(), position);
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    let cancelling = last_view(&mut rx, &id);
    {
        let mut info = fake.info.borrow_mut();
        info.stops.clear();
        info.resting.clear();
    }
    world.on_landed(landing("confirmed", None)).await;
    world.on_tick(&sol(1_020, 59.60), 5_000).await;
    let sims = fake.sims.borrow()[1..].to_vec();
    (sims, cancelling, last_view(&mut rx, &id), trigger)
}

#[tokio::test]
async fn a_trailing_stop_cancels_the_stop_it_placed_when_the_position_closes() {
    let (sims, cancelling, done, trigger) = after_its_stop_is_cancelled(trailing_spec(), 0).await;
    assert_eq!(trigger, 6008);
    assert_eq!(
        sims,
        vec![Tx::Cancel {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            orders: vec![own_short_stop(6008)],
        }]
    );
    assert_eq!(
        (cancelling.state, cancelling.detail.as_str()),
        (
            OrderState::Armed,
            "sending to Phoenix, waiting for the chain to confirm"
        )
    );
    assert_eq!(
        (done.state, done.detail.as_str()),
        (
            OrderState::Done,
            "the SOL position is closed: nothing left to protect. Its stop at 60.08 is cancelled"
        )
    );
}

#[tokio::test]
async fn a_trailing_stop_cancels_the_stop_it_placed_when_the_position_flips() {
    let (sims, _, done, _) = after_its_stop_is_cancelled(trailing_spec(), 5).await;
    assert!(matches!(sims[..], [Tx::Cancel { .. }]), "{sims:?}");
    assert_eq!(
        (done.state, done.detail.as_str()),
        (
            OrderState::Error,
            "the SOL position flipped to 5 lots: this stop was for the other side and stops. \
             Its stop at 60.08 is cancelled"
        )
    );
}

#[tokio::test]
async fn auto_protect_cancels_the_stop_its_trailing_stop_placed_when_the_position_closes() {
    let (sims, _, _, _) = after_its_stop_is_cancelled(
        OrderSpec::AutoProtect {
            trail_bps: 80,
            symbols: None,
        },
        0,
    )
    .await;
    assert_eq!(
        sims,
        vec![Tx::Cancel {
            symbol: "SOL".into(),
            side: PositionSide::Short,
            orders: vec![own_short_stop(6008)],
        }]
    );
}

#[tokio::test]
async fn a_trailing_stop_whose_cancel_fails_stops_and_says_its_stop_stays() {
    let (fake, mut world, mut rx, id, _) = live_short_with_its_own_stop(trailing_spec()).await;
    fake.info.borrow_mut().positions.insert("SOL".into(), 0);
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    world
        .on_landed(landing("failed", Some("blockhash expired")))
        .await;
    world.on_tick(&sol(1_100, 59.60), 5_000).await;
    assert_eq!(fake.sims.borrow().len(), 2);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Error,
            "stopped: a later send wasn't placed: blockhash expired. What it placed before stays \
             on Phoenix"
        )
    );
}

#[tokio::test]
async fn a_trailing_stop_never_cancels_the_traders_stop_it_took_over() {
    let mut fake = Fake::new(true);
    fake.live = true;
    fake.placed = Some(confirmed());
    fake.info.get_mut().positions = BTreeMap::from([("SOL".to_string(), -16)]);
    fake.info.get_mut().stops = BTreeMap::from([("SOL".to_string(), vec![(3, 6006)])]);
    fake.info.get_mut().resting = BTreeMap::from([(
        "SOL".to_string(),
        vec![Resting {
            index: 3,
            less: None,
            greater: Some(6006),
            lots: None,
        }],
    )]);
    let fake = Rc::new(fake);
    let (mut world, mut rx) = live_world(fake.clone());
    let id = world.add(live_order(trailing_spec()), 0).await.unwrap();
    for k in 0..5 {
        world.on_tick(&sol(1_000 + k, 59.60), 1_000).await;
    }
    fake.info.borrow_mut().positions.insert("SOL".into(), 0);
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    assert_eq!(*fake.sims.borrow(), vec![]);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Done,
            "the SOL position is closed: nothing left to protect. Its stop at 60.06 stays on \
             Phoenix: cancel it there, or it acts on the next SOL position"
        )
    );
}

fn long_leg(index: u8, trigger: u64, lots: u64) -> Resting {
    Resting {
        index,
        less: None,
        greater: Some(trigger),
        lots: Some(lots),
    }
}

#[tokio::test]
async fn a_take_profit_ladder_cancels_its_legs_when_the_position_closes() {
    let (fake, mut world, mut rx, id) = live_ladder().await;
    {
        let mut info = fake.info.borrow_mut();
        info.positions.insert("SOL".into(), 0);
        info.resting.insert(
            "SOL".into(),
            vec![
                long_leg(2, 6200, 241),
                // The trader's own take-profit at the same price, another size: not the ladder's.
                long_leg(3, 6400, 50),
                long_leg(4, 6400, 241),
            ],
        );
    }
    world.on_tick(&sol(1_010, 59.60), 3_000).await;
    assert_eq!(
        fake.sims.borrow()[1..],
        [Tx::Cancel {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            orders: vec![long_leg(2, 6200, 241), long_leg(4, 6400, 241)],
        }]
    );
    let cancelling = last_view(&mut rx, &id);
    assert_eq!(cancelling.state, OrderState::Armed, "{}", cancelling.detail);
    fake.info
        .borrow_mut()
        .resting
        .insert("SOL".into(), vec![long_leg(3, 6400, 50)]);
    world.on_tick(&sol(1_020, 59.60), 5_000).await;
    assert_eq!(fake.sims.borrow().len(), 2);
    let order = last_view(&mut rx, &id);
    assert_eq!(
        (order.state, order.detail.as_str()),
        (
            OrderState::Done,
            "the SOL position is closed: the take-profit ladder stops. Its legs are cancelled"
        )
    );
}
