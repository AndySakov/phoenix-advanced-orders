use std::collections::VecDeque;

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::super::types::{Fill, OrderSpec};
use super::*;

const TRADER: &str = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";

fn trader() -> Topic {
    Topic::Trader(TRADER.into())
}

fn order(id: &str, state: OrderState) -> Event {
    let spec: OrderSpec =
        serde_json::from_value(json!({ "kind": "trailing", "params": { "trail_bps": 100 } }))
            .unwrap();
    Event::Order {
        order: OrderView {
            simulate: false,
            order_id: id.into(),
            trader: TRADER.into(),
            symbol: "SOL".into(),
            spec,
            state,
            detail: "d".into(),
            created_ms: 1,
        },
    }
}

#[test]
fn order_events_alert_once_per_state_and_carry_symbol_and_kind() {
    let mut d = Deriver::default();
    let a = d
        .derive(&trader(), &order("o1", OrderState::Armed))
        .unwrap();
    assert_eq!(a.event, AlertEvent::Armed);
    assert_eq!(a.title, "SOL trailing stop armed");
    assert_eq!(a.order_id.as_deref(), Some("o1"));
    assert_eq!(a.symbol.as_deref(), Some("SOL"));
    assert_eq!(a.kind.as_deref(), Some("trailing"));
    assert_eq!(a.trader.as_deref(), Some(TRADER));
    assert_eq!(a.mode, "shadow");
    assert_eq!(d.derive(&trader(), &order("o1", OrderState::Armed)), None);

    let step = Event::Step {
        order_id: "o1".into(),
        kind: "trailing".into(),
        step: "ratcheted".into(),
        slot: 5,
        detail: "61.20 → 61.35".into(),
    };
    let a = d.derive(&trader(), &step).unwrap();
    assert_eq!(a.event, AlertEvent::Ratcheted);
    assert_eq!(a.title, "SOL stop ratcheted");
    assert_eq!(a.detail, "61.20 → 61.35");

    let other_step = Event::Step {
        order_id: "o1".into(),
        kind: "trailing".into(),
        step: "armed".into(),
        slot: 5,
        detail: String::new(),
    };
    assert_eq!(d.derive(&trader(), &other_step), None);

    let failed = Event::Sim {
        order_id: "o1".into(),
        ok: false,
        units: None,
        error: Some("custom program error: 0x1".into()),
        fill: None,
        stop_after: None,
        live: Default::default(),
    };
    let a = d.derive(&trader(), &failed).unwrap();
    assert_eq!(a.event, AlertEvent::Error);
    assert_eq!(a.detail, "custom program error: 0x1");

    let fill = Event::Sim {
        order_id: "o1".into(),
        ok: true,
        units: Some(1),
        error: None,
        fill: Some(Fill {
            lots: 120,
            avg_price: 61.3,
            quote_usdc: 7.356,
            phoenix_fee_usdc: 0.003678,
            builder_fee_usdc: 0.000736,
        }),
        stop_after: None,
        live: Default::default(),
    };
    let a = d.derive(&trader(), &fill).unwrap();
    assert_eq!(a.event, AlertEvent::Filled);
    assert_eq!(
        a.detail,
        "120 lots at 61.3, 7.36 USDC, Phoenix fee 0.003678, builder fee 0.000736 (simulated, not sent)"
    );

    let a = d.derive(&trader(), &order("o1", OrderState::Done)).unwrap();
    assert_eq!(a.event, AlertEvent::Closed);
    assert_eq!(a.title, "SOL trailing stop done");

    let mark = Event::Mark {
        symbol: "SOL".into(),
        price: 1.0,
        slot: 1,
        ts: 1,
    };
    assert_eq!(d.derive(&trader(), &mark), None);
}

#[test]
fn webhook_urls_must_be_https_and_public() {
    for bad in [
        "http://example.com/hook",
        "https://127.0.0.1/hook",
        "https://10.0.0.5/hook",
        "https://169.254.169.254/latest/meta-data",
        "https://[::1]/hook",
        "https://[fd00::1]/hook",
        "https://localhost/hook",
        "https://user:pw@example.com/hook",
        "ftp://example.com/hook",
        "not a url",
    ] {
        assert!(parse_webhook(bad, false).is_err(), "{bad} accepted");
    }
    assert_eq!(
        parse_webhook(" https://example.com/hook?x=1 ", false)
            .unwrap()
            .as_str(),
        "https://example.com/hook?x=1"
    );
    assert!(parse_webhook("http://127.0.0.1:9/hook", true).is_ok());
}

#[test]
fn public_addresses() {
    for (ip, public) in [
        ("1.1.1.1", true),
        ("104.16.0.1", true),
        ("2606:4700::1111", true),
        ("127.0.0.1", false),
        ("10.1.2.3", false),
        ("172.16.0.1", false),
        ("192.168.1.1", false),
        ("169.254.169.254", false),
        ("100.64.0.1", false),
        ("0.0.0.0", false),
        ("::1", false),
        ("::ffff:127.0.0.1", false),
        ("fe80::1", false),
        ("fc00::1", false),
    ] {
        assert_eq!(is_public(ip.parse().unwrap()), public, "{ip}");
    }
}

/// A local webhook receiver answering each request with the next scripted status (200 after).
async fn receiver(script: Vec<u16>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let got: Arc<Mutex<Vec<Value>>> = Arc::default();
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let g = got.clone();
    let app = Router::new().route(
        "/hook",
        post(move |Json(v): Json<Value>| {
            let g = g.clone();
            let script = script.clone();
            async move {
                g.lock().unwrap().push(v);
                let code = script.lock().unwrap().pop_front().unwrap_or(200);
                StatusCode::from_u16(code).unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/hook"), got)
}

const SESSION: &str = "owner-session";

/// Auth with a live owner session for [`TRADER`] under [`SESSION`], which every call sends.
const ORIGIN: &str = "http://127.0.0.1:8400";

fn owner_session() -> Arc<super::super::auth::Auth> {
    let owner: solana_pubkey::Pubkey = TRADER.parse().unwrap();
    let auth = super::super::auth::Auth::new(
        Arc::new(move |_| Box::pin(async move { Ok(Some(owner)) })),
        Arc::new(move |_| Box::pin(async move { Ok(vec![owner]) })),
        Arc::new(|| 0),
    );
    auth.insert_session(SESSION, owner, ORIGIN, &[TRADER]);
    Arc::new(auth)
}

fn local_policy() -> Policy {
    Policy {
        allow_local: true,
        telegram_token: None,
        telegram_api: "http://127.0.0.1:9".into(),
    }
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    call_with(app, method, uri, body, None).await
}

async fn call_with(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(
            "cookie",
            format!("{}={SESSION}", super::super::auth::COOKIE),
        )
        .header("origin", ORIGIN);
    if let Some(t) = token {
        req = req.header(TOKEN_HEADER, t);
    }
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn wait_for(got: &Arc<Mutex<Vec<Value>>>, n: usize) -> Vec<Value> {
    for _ in 0..100 {
        if got.lock().unwrap().len() >= n {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    got.lock().unwrap().clone()
}

#[tokio::test]
async fn order_events_reach_the_registered_webhook_in_order() {
    let (url, got) = receiver(vec![]).await;
    let (events, _) = broadcast::channel::<Published>(64);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": url })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["webhook_url"], url);
    let token = body["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 48);

    let live = |trader: &str, event| Published {
        trader: Some(trader.into()),
        session: None,
        event,
    };
    events
        .send(live(TRADER, order("o7", OrderState::Armed)))
        .unwrap();
    events
        .send(live("other", order("o8", OrderState::Armed)))
        .unwrap();
    events
        .send(live(TRADER, order("o7", OrderState::Fired)))
        .unwrap();

    let got = wait_for(&got, 2).await;
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0]["event"], "armed");
    assert_eq!(got[0]["order_id"], "o7");
    assert_eq!(got[0]["source"], "ratchet");
    assert_eq!(got[0]["mode"], "shadow");
    assert_eq!(got[1]["event"], "fired");
    assert_eq!(got[1]["title"], "SOL trailing stop fired");

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mine = format!("/api/alerts?trader={TRADER}");
    let (_, body) = call_with(&app, "GET", &mine, None, Some(&token)).await;
    assert_eq!(body["webhook"]["delivered"], 2);
    assert_eq!(body["webhook"]["failed"], 0);
    assert_eq!(body.get("token"), None);

    let (_, body) = call_with(&app, "DELETE", &mine, None, Some(&token)).await;
    assert_eq!(body["removed"], true);
    let (_, body) = call(&app, "GET", &format!("/api/alerts?trader={TRADER}"), None).await;
    assert_eq!(body, Value::Null);
}

#[tokio::test]
async fn only_the_token_holder_can_read_or_test_fire_a_webhook() {
    let (url, got) = receiver(vec![]).await;
    let (events, _) = broadcast::channel::<Published>(64);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    let (_, reg) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": url })),
    )
    .await;
    let forbidden = "alerts here were set up from another browser: give its token";
    let token = reg["token"].as_str().unwrap();
    let uri = format!("/api/alerts?trader={TRADER}");
    let in_url = format!("/api/alerts?trader={TRADER}&token={token}");
    for (method, uri, header) in [
        ("GET", &uri, None),
        ("GET", &uri, Some("wrong")),
        ("GET", &in_url, None),
    ] {
        let (status, body) = call_with(&app, method, uri, None, header).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(body["error"], forbidden);
    }
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts/test",
        Some(json!({ "trader": TRADER })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["webhook"], Value::Null);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(got.lock().unwrap().len(), 0);

    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": url, "token": reg["token"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(body["token"], reg["token"]);
}

/// A token can be lost; the trader's owner, proven on chain, needs none to replace or remove
/// its registration. A demo session's registration still needs its token.
#[tokio::test]
async fn the_traders_owner_can_replace_or_remove_its_registration_without_the_token() {
    let (events, _) = broadcast::channel::<Published>(64);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    let register = |body: Value| call(&app, "POST", "/api/alerts", Some(body));
    let (_, first) =
        register(json!({ "trader": TRADER, "webhook_url": "http://127.0.0.1:9/a" })).await;
    let (status, second) =
        register(json!({ "trader": TRADER, "webhook_url": "http://127.0.0.1:9/b" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(second["token"], first["token"]);
    let uri = format!("/api/alerts?trader={TRADER}");
    let (_, body) = call_with(&app, "GET", &uri, None, second["token"].as_str()).await;
    assert_eq!(body["webhook_url"], "http://127.0.0.1:9/b");
    let (_, body) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(body["removed"], true);

    let session = json!({ "session": "visitor-1", "webhook_url": "http://127.0.0.1:9/a" });
    register(session.clone()).await;
    let (status, _) = register(session).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, "DELETE", "/api/alerts?session=visitor-1", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_alert_retries_server_errors_and_reports_the_outcome() {
    let (url, got) = receiver(vec![500, 503]).await;
    let (events, _) = broadcast::channel::<Published>(64);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    let (_, reg) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": url })),
    )
    .await;
    let test = json!({ "trader": TRADER, "token": reg["token"] });
    let (status, body) = call(&app, "POST", "/api/alerts/test", Some(test.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["alert"]["event"], "test");
    assert_eq!(body["webhook"]["ok"], true);
    assert_eq!(body["webhook"]["attempts"], 3);
    assert_eq!(body["webhook"]["status"], 200);
    assert_eq!(body["telegram"], Value::Null);
    assert_eq!(got.lock().unwrap().len(), 3);

    let (status, _) = call(&app, "POST", "/api/alerts/test", Some(test)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_client_error_is_not_retried() {
    let (url, got) = receiver(vec![404]).await;
    let (events, _) = broadcast::channel::<Published>(64);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    let (_, reg) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "session": "s123", "webhook_url": url })),
    )
    .await;
    let (_, body) = call(
        &app,
        "POST",
        "/api/alerts/test",
        Some(json!({ "session": "s123", "token": reg["token"] })),
    )
    .await;
    assert_eq!(body["webhook"]["ok"], false);
    assert_eq!(body["webhook"]["attempts"], 1);
    assert_eq!(body["webhook"]["status"], 404);
    assert_eq!(body["webhook"]["error"], "answered 404 Not Found");
    assert_eq!(got.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn registration_refuses_private_targets_and_telegram_without_a_token() {
    let (events, _) = broadcast::channel::<Published>(64);
    let strict = Policy {
        allow_local: false,
        ..local_policy()
    };
    let app: Router = router(events.subscribe(), strict, owner_session());
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": "https://169.254.169.254/x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "webhook_url points at 169.254.169.254, which is not a public address"
    );
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "telegram_chat_id": "12345" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "Telegram isn't set up on this server (no TELEGRAM_BOT_TOKEN); use a webhook"
    );
    let (status, _) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": "nope", "webhook_url": "https://example.com/x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_test_alert_without_a_webhook_still_reaches_the_browser_stream() {
    let alerts = Alerts {
        regs: Arc::default(),
        out: broadcast::channel(16).0,
        policy: local_policy(),
        auth: owner_session(),
        store: None,
    };
    let mut rx = alerts.out.subscribe();
    let app: Router = Router::new()
        .route("/api/alerts/test", post(test_alert))
        .with_state(alerts);
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts/test",
        Some(json!({ "trader": TRADER })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["webhook"], Value::Null);
    let a = rx.recv().await.unwrap();
    assert_eq!(a.event, AlertEvent::Test);
    assert_eq!(a.trader.as_deref(), Some(TRADER));
}

#[tokio::test]
async fn demo_sessions_cant_fill_the_traders_registrations() {
    let (events, _) = broadcast::channel(16);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    for n in 0..MAX_SESSION_REGISTRATIONS {
        let body = json!({ "session": format!("demo-{n}") });
        assert_eq!(
            call(&app, "POST", "/api/alerts", Some(body)).await.0,
            StatusCode::OK
        );
    }
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "session": "demo-one-more" })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (status, body) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_traders_alerts_change_only_with_its_owners_session() {
    let (events, _) = broadcast::channel(16);
    let app: Router = router(events.subscribe(), local_policy(), owner_session());
    for (method, uri, body) in [
        (
            "POST",
            "/api/alerts".to_string(),
            Some(json!({ "trader": TRADER })),
        ),
        (
            "POST",
            "/api/alerts/test".to_string(),
            Some(json!({ "trader": TRADER })),
        ),
        ("DELETE", format!("/api/alerts?trader={TRADER}"), None),
    ] {
        let mut req = Request::builder().method(method).uri(&uri);
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
    // A demo session's alerts stay open.
    let (status, _) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "session": "demo-1" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_restart_keeps_a_traders_webhook_and_its_token() {
    let dir = crate::persist::test_dir("alerts");
    let (url, got) = receiver(vec![]).await;
    let (events, _) = broadcast::channel::<Published>(64);
    let store = || Some(Arc::new(crate::persist::Store::open(&dir).unwrap()));
    let app: Router = router_stored(events.subscribe(), local_policy(), owner_session(), store());
    let (_, reg) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": url })),
    )
    .await;
    let token = reg["token"].as_str().unwrap().to_string();
    drop(app);

    let app: Router = router_stored(events.subscribe(), local_policy(), owner_session(), store());
    let mine = format!("/api/alerts?trader={TRADER}");
    let (status, _) = call(&app, "GET", &mine, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, body) = call_with(&app, "GET", &mine, None, Some(&token)).await;
    assert_eq!(body["webhook_url"], url);
    events
        .send(Published {
            trader: Some(TRADER.into()),
            session: None,
            event: order("o9", OrderState::Armed),
        })
        .unwrap();
    let got = wait_for(&got, 1).await;
    assert_eq!(got[0]["order_id"], "o9");

    let (_, body) = call_with(&app, "DELETE", &mine, None, Some(&token)).await;
    assert_eq!(body["removed"], true);
    let app: Router = router_stored(events.subscribe(), local_policy(), owner_session(), store());
    let (_, body) = call(&app, "GET", &mine, None).await;
    assert_eq!(body, Value::Null);
}

#[tokio::test]
async fn registrations_saved_before_owner_auth_are_dropped_once_on_restart() {
    const SQUATTED: &str = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF";
    let dir = crate::persist::test_dir("alerts-unowned");
    let store = || Some(Arc::new(crate::persist::Store::open(&dir).unwrap()));
    let saved = |trader: &str, owner: Option<&str>| crate::persist::SavedAlert {
        trader: trader.into(),
        token_sha256: String::new(),
        token: Some(format!("token-{trader}")),
        webhook_url: Some("http://127.0.0.1:9/hook".into()),
        telegram_chat_id: None,
        owner: owner.map(str::to_string),
    };
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("alerts.json"),
        serde_json::to_vec(&json!([
            { "trader": SQUATTED, "token": format!("token-{SQUATTED}"), "webhook_url": "http://127.0.0.1:9/hook" },
            { "trader": TRADER, "token": format!("token-{TRADER}"), "webhook_url": "http://127.0.0.1:9/hook", "owner": TRADER },
        ]))
        .unwrap(),
    )
    .unwrap();

    let (events, _) = broadcast::channel::<Published>(64);
    let opened = store();
    let app: Router = router_stored(
        events.subscribe(),
        local_policy(),
        owner_session(),
        opened.clone(),
    );
    assert_eq!(
        opened.unwrap().problems(),
        ["dropped 1 alert registration(s) saved before owner auth (no owner recorded)"]
    );
    let token = format!("token-{TRADER}");
    let (_, body) = call_with(
        &app,
        "GET",
        &format!("/api/alerts?trader={TRADER}"),
        None,
        Some(&token),
    )
    .await;
    assert_eq!(body["trader"], TRADER);
    let (_, body) = call(&app, "GET", &format!("/api/alerts?trader={SQUATTED}"), None).await;
    assert_eq!(body, Value::Null);
    assert_eq!(
        store().unwrap().alerts(),
        vec![crate::persist::SavedAlert {
            token_sha256: hash_token(&token),
            token: None,
            ..saved(TRADER, Some(TRADER))
        }]
    );
}

#[tokio::test]
async fn tokens_are_stored_only_as_their_hash() {
    let dir = crate::persist::test_dir("alerts-hashed");
    let (events, _) = broadcast::channel::<Published>(64);
    let store = Some(Arc::new(crate::persist::Store::open(&dir).unwrap()));
    let app: Router = router_stored(events.subscribe(), local_policy(), owner_session(), store);
    let (_, reg) = call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": "http://127.0.0.1:9/hook" })),
    )
    .await;
    let token = reg["token"].as_str().unwrap();
    let mut bytes = Vec::new();
    for f in ["ratchet.db", "ratchet.db-wal"] {
        bytes.extend(std::fs::read(dir.join(f)).unwrap_or_default());
    }
    let has = |s: &str| bytes.windows(s.len()).any(|w| w == s.as_bytes());
    assert!(!has(token));
    assert!(has(&hash_token(token)));
}

#[tokio::test]
async fn a_registration_whose_trader_changed_owner_is_dropped_on_restart() {
    const FORMER: &str = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF";
    let dir = crate::persist::test_dir("alerts-owner-changed");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("alerts.json"),
        serde_json::to_vec(&json!([
            { "trader": TRADER, "token_sha256": hash_token("t"), "webhook_url": "http://127.0.0.1:9/hook", "owner": FORMER },
        ]))
        .unwrap(),
    )
    .unwrap();
    let store = Arc::new(crate::persist::Store::open(&dir).unwrap());
    let (events, _) = broadcast::channel::<Published>(64);
    let _app: Router = router_stored(
        events.subscribe(),
        local_policy(),
        owner_session(),
        Some(store.clone()),
    );
    for _ in 0..100 {
        if store.alerts().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(store.alerts(), vec![]);
    assert_eq!(
        store.problems(),
        [format!(
            "dropped the alerts of 1 trader(s) whose owner changed since they registered: {TRADER}"
        )]
    );
}

#[tokio::test]
async fn a_restart_does_not_alert_again_for_orders_it_resumes() {
    let dir = crate::persist::test_dir("alerts-resumed");
    let store = Arc::new(crate::persist::Store::open(&dir).unwrap());
    let Event::Order { order: armed } = order("o7", OrderState::Armed) else {
        unreachable!()
    };
    store.put_order(&armed);
    let (url, got) = receiver(vec![]).await;
    let (events, _) = broadcast::channel::<Published>(64);
    let app: Router = router_stored(
        events.subscribe(),
        local_policy(),
        owner_session(),
        Some(store),
    );
    call(
        &app,
        "POST",
        "/api/alerts",
        Some(json!({ "trader": TRADER, "webhook_url": url })),
    )
    .await;
    for state in [OrderState::Armed, OrderState::Fired] {
        events
            .send(Published {
                trader: Some(TRADER.into()),
                session: None,
                event: order("o7", state),
            })
            .unwrap();
    }
    let got = wait_for(&got, 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["event"], "fired");
}
