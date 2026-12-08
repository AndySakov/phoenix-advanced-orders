use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use solana_signer::Signer as _;

use super::*;

/// The fake runtime's trader: a SOL long (`runtime::testing`).
const TRADER: &str = crate::runtime::DEMO_TRADER;
const PUBLIC: &str = "ratchet-app.teminife.com";
const APP_KEY: &str = "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8";

fn app() -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth()),
        std::path::Path::new("/nonexistent"),
    )
}

/// The fake trader's owner.
fn owner() -> solana_keypair::Keypair {
    solana_keypair::Keypair::new_from_array([7; 32])
}

/// A session of [`TRADER`]'s owner that [`call_with`] sends unless told otherwise.
const SESSION: &str = "owner-session";

/// [`TRADER`] is owned by [`owner`]; the clock reads `clock` (Unix ms).
fn auth_at(clock: Arc<std::sync::atomic::AtomicU64>) -> Arc<auth::Auth> {
    let owner = owner().pubkey();
    Arc::new(auth::Auth::new(
        Arc::new(move |t| Box::pin(async move { Ok((t.to_string() == TRADER).then_some(owner)) })),
        Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst)),
    ))
}

fn test_auth() -> Arc<auth::Auth> {
    let auth = auth_at(Arc::new(1_800_000_000_000u64.into()));
    auth.insert_session(SESSION, owner().pubkey(), TRADER.parse().unwrap());
    auth.insert_session(
        "unread-session",
        owner().pubkey(),
        "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU"
            .parse()
            .unwrap(),
    );
    auth
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    call_with(app, method, uri, body, &[]).await
}

async fn call_with(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if !headers.iter().any(|(k, _)| *k == "host") {
        req = req.header("host", "127.0.0.1:8400");
    }
    // An empty session header means none.
    if !headers.iter().any(|(k, _)| *k == auth::SESSION_HEADER) {
        req = req.header(auth::SESSION_HEADER, SESSION);
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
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

#[tokio::test]
async fn health_says_shadow_mode_and_lists_stubs() {
    let (status, body) = call(&app(), "GET", "/api/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["mode"], "shadow");
    assert_eq!(body["app_key"], APP_KEY);
    assert_eq!(
        body["builder"],
        "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8"
    );
    assert_eq!(body["builder_onboarded"], false);
    assert_eq!(body["stubs"], json!([]));
    assert_eq!(body["live_traders"], json!([]));
}

fn live_app() -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth())
        .with_live(crate::live::LiveConfig::from_vars(None, Some(TRADER), None).unwrap()),
        std::path::Path::new("/nonexistent"),
    )
}

#[tokio::test]
async fn health_says_live_and_lists_the_live_traders_when_live_mode_is_on() {
    let (status, body) = call(&live_app(), "GET", "/api/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "live");
    assert_eq!(body["live_traders"], json!([TRADER]));
}

#[tokio::test]
async fn arming_an_order_says_whether_it_sends_for_real() {
    let order = json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } });
    let (status, body) = call(&live_app(), "POST", "/api/orders", Some(order.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["live"], true);
    let (status, body) = call(&app(), "POST", "/api/orders", Some(order)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["live"], false);
}

#[tokio::test]
async fn a_bad_address_is_a_400_with_the_reason() {
    let (status, body) = call(&app(), "GET", "/api/trader/not-a-key", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "trader is not a Solana address: not-a-key");
}

#[tokio::test]
async fn delegate_refuses_a_bad_address_before_reading_the_chain() {
    let (status, body) = call(
        &app(),
        "POST",
        "/api/delegate",
        Some(json!({ "owner": "nope", "trader": TRADER })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "owner is not a Solana address: nope");
    let (status, body) = call(
        &app(),
        "POST",
        "/api/delegate/verify",
        Some(json!({ "owner": APP_KEY, "trader": TRADER, "action": "steal", "signature": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "action is delegate or revoke, not steal");
}

#[tokio::test]
async fn an_order_is_created_listed_and_cancelled() {
    let app = app();
    let (status, body) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "sol", "kind": "trailing", "params": { "trail_bps": 80 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["order_id"], "ord-1");

    let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
    let o = &list[0];
    assert_eq!(o["order_id"], "ord-1");
    assert_eq!(o["symbol"], "SOL");
    assert_eq!(o["kind"], "trailing");
    assert_eq!(
        o["params"],
        json!({ "trail_bps": 80, "min_step_ticks": 5, "min_interval_slots": 25, "backstop_slots": 20 })
    );
    assert_eq!(o["state"], "armed");

    let (status, o) = call(&app, "DELETE", "/api/orders/ord-1", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(o["state"], "cancelled");
    // Cancelling twice changes nothing.
    let (status, o) = call(&app, "DELETE", "/api/orders/ord-1", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(o["state"], "cancelled");
    let (status, _) = call(&app, "DELETE", "/api/orders/ord-9", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_order_the_runtime_cant_run_is_a_422_with_the_reason() {
    let app = app();
    let (status, body) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "BTC", "kind": "trailing", "params": { "trail_bps": 80 } })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], format!("{TRADER} has no BTC position"));
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU", "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })),
        &[(auth::SESSION_HEADER, "unread-session")],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("couldn't read trader EqnDH7"),
        "{body}"
    );
}

#[tokio::test]
async fn every_order_kind_parses_with_its_defaults() {
    let app = app();
    for (kind, params, echoed) in [
        (
            "cross",
            json!({ "ref_symbol": "BTC", "direction": "below", "level": 46000.0, "action": { "close_pct": 50.0 } }),
            json!({ "ref_symbol": "BTC", "direction": "below", "level": 46000.0, "action": { "close_pct": 50.0 } }),
        ),
        (
            "cross",
            json!({ "ref_symbol": "BTC", "direction": "above", "level": 46200.0, "action": { "stop_price": 61.5 } }),
            json!({ "ref_symbol": "BTC", "direction": "above", "level": 46200.0, "action": { "stop_price": 61.5 } }),
        ),
        (
            "liquidation_buffer",
            json!({ "min_margin_ratio": 1.5, "trim_pct": 25.0 }),
            json!({ "min_margin_ratio": 1.5, "trim_pct": 25.0 }),
        ),
        (
            "funding_guard",
            json!({ "max_funding_bps_per_hour": 1.0, "sustain_minutes": 30.0, "close_pct": 50.0 }),
            json!({ "max_funding_bps_per_hour": 1.0, "sustain_minutes": 30.0, "close_pct": 50.0 }),
        ),
        (
            "auto_protect",
            json!({ "trail_bps": 150 }),
            json!({ "trail_bps": 150 }),
        ),
        (
            "auto_protect",
            json!({ "trail_bps": 75, "symbols": ["SOL", "BTC"] }),
            json!({ "trail_bps": 75, "symbols": ["SOL", "BTC"] }),
        ),
        (
            "bracket",
            json!({ "trail_bps": 50, "take_profit_price": 63.0 }),
            json!({ "trail_bps": 50, "take_profit_price": 63.0 }),
        ),
        (
            "time_exit",
            json!({ "at_unix_ms": 1_765_000_000_000u64 }),
            json!({ "at_unix_ms": 1_765_000_000_000u64, "close_pct": 100.0 }),
        ),
        (
            "drawdown_guard",
            json!({ "max_loss_usdc": 25.0 }),
            json!({ "max_loss_usdc": 25.0 }),
        ),
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/orders",
            Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": kind, "params": params })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {body}");
        let id = body["order_id"].as_str().unwrap().to_string();
        let (_, list) = call(&app, "GET", "/api/orders", None).await;
        let o = list
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["order_id"] == id)
            .unwrap();
        assert_eq!(o["kind"], kind);
        assert_eq!(o["params"], echoed);
        // One trail per position: make room for the next.
        let (status, _) = call(&app, "DELETE", &format!("/api/orders/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
    }
}

#[tokio::test]
async fn impossible_order_params_are_refused() {
    let app = app();
    let (status, body) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 0 } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "trail_bps must be 1..=5000");
    let (status, _) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "moonshot", "params": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_liquidation_floor_at_or_under_phoenix_liquidation_and_a_bad_funding_guard_are_refused() {
    let app = app();
    for (kind, params, error) in [
        (
            "liquidation_buffer",
            json!({ "min_margin_ratio": 1.0, "trim_pct": 25.0 }),
            "min_margin_ratio must be over 1.0 (Phoenix liquidates under 1.0) and at most 100",
        ),
        (
            "liquidation_buffer",
            json!({ "min_margin_ratio": 1.5, "trim_pct": 0.0 }),
            "trim_pct must be in (0, 100]",
        ),
        (
            "funding_guard",
            json!({ "max_funding_bps_per_hour": 0.0, "sustain_minutes": 30.0, "close_pct": 50.0 }),
            "max_funding_bps_per_hour must be positive",
        ),
        (
            "funding_guard",
            json!({ "max_funding_bps_per_hour": 1.0, "sustain_minutes": -1.0, "close_pct": 50.0 }),
            "sustain_minutes must be 0 to 10080 (a week)",
        ),
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/orders",
            Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": kind, "params": params })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind} {params}");
        assert_eq!(body["error"], error);
    }
}

#[tokio::test]
async fn health_refuses_a_trader_that_is_not_an_address() {
    let (status, body) = call(&app(), "GET", "/api/trader/notakey/health", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "trader is not a Solana address: notakey");
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let big = "x".repeat(MAX_BODY + 1);
    let (status, _) = call(
        &app(),
        "POST",
        "/api/delegate",
        Some(json!({ "owner": big, "trader": TRADER })),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn cors_allows_the_sites_and_localhost_only() {
    let a = Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]);
    assert!(a.origin_ok("https://andysakov.github.io"));
    assert!(a.origin_ok("https://ratchet.teminife.com"));
    assert!(a.origin_ok("https://ratchet-app.teminife.com"));
    assert!(a.origin_ok("http://127.0.0.1:8400"));
    assert!(a.origin_ok("http://localhost:5173"));
    assert!(!a.origin_ok("http://ratchet-app.teminife.com"));
    assert!(!a.origin_ok("https://evil-ratchet-app.teminife.com"));
    assert!(!a.origin_ok("http://127.0.0.1.evil.com:80"));
    assert!(!a.origin_ok("https://evil.example"));
    let strict = Access::new([127, 0, 0, 1].into(), 8400, &[]);
    assert!(!strict.host_ok(PUBLIC));
    assert!(!strict.origin_ok("https://ratchet-app.teminife.com"));
    let res = app()
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .header("host", "127.0.0.1:8400")
                .header("origin", "https://andysakov.github.io")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.headers()["access-control-allow-origin"],
        "https://andysakov.github.io"
    );
}

#[tokio::test]
async fn the_stream_needs_one_topic() {
    let (status, body) = call(&app(), "GET", "/api/stream", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "give one of trader= or session=");
}

#[tokio::test]
async fn the_root_explains_when_the_ui_is_missing() {
    let res = app()
        .oneshot(
            Request::builder()
                .uri("/")
                .header("host", "localhost:8400")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn impossible_scale_out_ladders_are_refused() {
    let app = app();
    for (levels, error) in [
        (json!([]), "levels must name at least one level"),
        (
            json!([{ "price": 63.0, "pct": 60 }, { "price": 65.0, "pct": 50 }]),
            "the levels' pct add up to more than 100",
        ),
        (
            json!([{ "price": 63.0, "pct": 10 }, { "price": 63.0, "pct": 10 }]),
            "two levels have the same price",
        ),
        (
            json!([{ "price": 0.0, "pct": 10 }]),
            "every level's price must be positive",
        ),
        (
            json!([{ "price": 63.0, "pct": 0 }]),
            "every level's pct must be 1..=100",
        ),
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/orders",
            Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "scale_out", "params": { "levels": levels } })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{levels}");
        assert_eq!(body["error"], error);
    }
}

#[tokio::test]
async fn a_request_for_another_host_is_refused() {
    for host in ["evil.example:8400", "127.0.0.1:8401", "127.0.0.1"] {
        let (status, body) = call_with(&app(), "GET", "/api/health", None, &[("host", host)]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
        assert_eq!(body["error"], "forbidden host: open http://127.0.0.1:8400");
    }
    let (status, _) = call_with(
        &app(),
        "GET",
        "/api/health",
        None,
        &[("host", "127.0.0.1:8400"), ("host", "evil.example")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_foreign_page_cant_change_anything() {
    let order = json!({ "trader": TRADER, "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 1_765_000_000_000u64 } });
    let app = app();
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order.clone()),
        &[("origin", "https://evil.example")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden origin");
    let (_, list) = call(&app, "GET", "/api/orders", None).await;
    assert_eq!(list, json!([]));
    for origin in ["https://andysakov.github.io", "http://127.0.0.1:8400"] {
        let (status, _) = call_with(
            &app,
            "POST",
            "/api/orders",
            Some(order.clone()),
            &[("origin", origin)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{origin}");
    }
}

#[tokio::test]
async fn a_demo_needs_a_json_body_and_runs_one_per_client_four_in_all() {
    let app = app();
    let (status, _) = call(&app, "POST", "/api/demo", None).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let ip = |i: u8| format!("203.0.113.{i}");
    for i in 1..=4 {
        let (status, body) = call_with(
            &app,
            "POST",
            "/api/demo",
            Some(json!({})),
            &[("cf-connecting-ip", &ip(i))],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["session_id"], format!("demo-{i}"));
    }
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/demo",
        Some(json!({})),
        &[("cf-connecting-ip", &ip(1))],
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body["error"],
        "your demo is still running: watch it or wait for it to end"
    );
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/demo",
        Some(json!({})),
        &[("cf-connecting-ip", &ip(5))],
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body["error"],
        "4 demos are already running: wait for one to finish"
    );
}

#[test]
fn a_server_answers_to_loopback_names_its_own_address_and_public_hosts() {
    assert_eq!(
        Access::new([127, 0, 0, 1].into(), 8400, &[]).hosts,
        vec!["127.0.0.1:8400", "localhost:8400"]
    );
    assert_eq!(
        Access::new([192, 168, 1, 5].into(), 8400, &[PUBLIC.into()]).hosts,
        vec![
            "127.0.0.1:8400",
            "localhost:8400",
            "192.168.1.5:8400",
            "ratchet-app.teminife.com"
        ]
    );
}

#[test]
fn a_public_host_is_a_bare_name() {
    assert_eq!(public_host(" Ratchet-App.Teminife.com ").unwrap(), PUBLIC);
    for bad in [
        "https://ratchet-app.teminife.com",
        "ratchet-app.teminife.com/",
        "localhost",
        "a..b",
        "",
        "*.teminife.com",
    ] {
        assert!(public_host(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn the_tunnel_host_is_served() {
    let (status, body) = call_with(&app(), "GET", "/api/health", None, &[("host", PUBLIC)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "shadow");
}

#[tokio::test]
async fn a_public_client_over_its_rate_is_told_when_to_retry() {
    let app = app();
    let from = |ip| [("host", PUBLIC), ("cf-connecting-ip", ip)];
    for _ in 0..20 {
        let (status, _) = call_with(&app, "GET", "/api/stream", None, &from("203.0.113.7")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/stream")
                .header("host", PUBLIC)
                .header("cf-connecting-ip", "203.0.113.7")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers()["retry-after"], "1");
    let (status, _) = call_with(&app, "GET", "/api/stream", None, &from("203.0.113.8")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call_with(&app, "GET", "/api/health", None, &from("203.0.113.7")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_client_holds_at_most_twenty_live_orders() {
    let app = app();
    let order = json!({ "trader": TRADER, "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 1_765_000_000_000u64 } });
    let me = [("cf-connecting-ip", "198.51.100.1")];
    for _ in 0..20 {
        let (status, _) = call_with(&app, "POST", "/api/orders", Some(order.clone()), &me).await;
        assert_eq!(status, StatusCode::OK);
    }
    // The rate limit's burst is spent too: wait for a token so the cap is what refuses.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    let (status, body) = call_with(&app, "POST", "/api/orders", Some(order.clone()), &me).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body["error"],
        "you have 20 live orders: cancel one to arm another"
    );
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    let (status, _) = call_with(&app, "DELETE", "/api/orders/ord-1", None, &me).await;
    assert_eq!(status, StatusCode::OK);
    // Someone else can still arm on the same trader.
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order),
        &[("cf-connecting-ip", "198.51.100.2")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn templates_lists_the_presets() {
    let (status, body) = call(&app(), "GET", "/api/templates", None).await;
    assert_eq!(status, StatusCode::OK);
    let first = &body[0];
    assert_eq!(first["id"], "protect-my-gains");
    assert_eq!(first["kind"], "auto_protect");
    assert_eq!(first["scope"], "account");
    assert_eq!(first["params"]["trail_bps"], 150);
    assert_eq!(body.as_array().unwrap().len(), 7);
}

#[test]
fn every_template_parses_and_validates_as_an_order() {
    for t in crate::templates::templates() {
        let spec: OrderSpec =
            serde_json::from_value(json!({ "kind": t.kind, "params": t.params })).unwrap();
        assert_eq!(validate(&spec), Ok(()), "{}", t.id);
    }
}

#[tokio::test]
async fn breakeven_is_refused_without_an_entry_price() {
    // The fake trader account carries no entry cost.
    let (status, body) = call(
        &app(),
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "breakeven", "params": { "trigger_profit_pct": 2.0 } })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["error"],
        "the SOL position has no entry price to move the stop to"
    );
}

#[tokio::test]
async fn bad_protect_and_breakeven_params_are_refused() {
    let app = app();
    for (kind, params, error) in [
        (
            "breakeven",
            json!({ "trigger_profit_pct": 0.0 }),
            "trigger_profit_pct must be over 0 and under 100",
        ),
        (
            "auto_protect",
            json!({ "trail_bps": 150, "symbols": [] }),
            "symbols, if given, must name at least one market",
        ),
        (
            "auto_protect",
            json!({ "trail_bps": 6000 }),
            "trail_bps must be 1..=5000",
        ),
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/orders",
            Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": kind, "params": params })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}");
        assert_eq!(body["error"], error);
    }
}
fn fees_state() -> AppState {
    let state = AppState::new(
        APP_KEY.parse().unwrap(),
        Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
        crate::runtime::testing::spawn_runtime().0,
    )
    .with_auth(test_auth());
    let snapshot = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/exchange/snapshot.json"
    ))
    .unwrap();
    AppState {
        taker_fees: Arc::new(crate::fees::taker_fee_rates(&snapshot).unwrap()),
        ..state
    }
}

#[test]
fn a_published_fill_is_recorded_with_its_order_s_symbol() {
    let mut ledger = crate::fees::Ledger::default();
    let mut symbols = BTreeMap::new();
    let order: OrderView = serde_json::from_value(json!({
        "order_id": "o1", "trader": TRADER, "symbol": "SOL", "kind": "trailing",
        "params": { "trail_bps": 50 }, "state": "armed", "detail": "", "created_ms": 1
    }))
    .unwrap();
    let published =
        |trader: Option<&str>, session: Option<&str>, event| crate::runtime::Published {
            trader: trader.map(str::to_string),
            session: session.map(str::to_string),
            event,
        };
    let sim = |order: &str, fill: Option<Fill>| Event::Sim {
        order_id: order.into(),
        ok: true,
        units: Some(1),
        error: None,
        fill,
        stop_after: None,
        live: Default::default(),
    };
    let fill = Fill {
        lots: 1_811,
        avg_price: 57.56,
        quote_usdc: 1042.4116,
        phoenix_fee_usdc: 0.32836,
        builder_fee_usdc: 0.521041,
    };
    record_fill(
        &mut ledger,
        &mut symbols,
        published(Some(TRADER), None, Event::Order { order }),
    );
    record_fill(
        &mut ledger,
        &mut symbols,
        published(Some(TRADER), None, sim("o1", Some(fill.clone()))),
    );
    record_fill(
        &mut ledger,
        &mut symbols,
        published(Some(TRADER), None, sim("o1", None)),
    );
    record_fill(
        &mut ledger,
        &mut symbols,
        published(None, Some("demo-0"), sim("d1", Some(fill))),
    );

    assert_eq!(ledger.fills(), 2);
    assert_eq!(ledger.simulated_builder_fees_usdc(), 1.042082);
    let e: Vec<_> = ledger.entries().collect();
    assert_eq!(
        (e[0].symbol.as_str(), e[0].trader.as_str()),
        ("SOL", TRADER)
    );
    assert_eq!(e[0].session, None);
    assert_eq!(
        (e[1].symbol.as_str(), e[1].session.as_deref()),
        ("", Some("demo-0"))
    );
    assert_eq!(e[1].fill.lots, 1_811);
}

#[tokio::test]
async fn fees_serve_the_ledger_and_an_estimate_at_the_listed_taker_fee() {
    let app = router(fees_state(), std::path::Path::new("/nonexistent"));
    let (status, body) = call(&app, "GET", "/api/fees", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["fills"], 0);
    assert_eq!(body["onboarded"], false);
    assert_eq!(body["builder"], APP_KEY);
    assert!(body.get("estimate").is_none());

    let (status, body) = call(&app, "GET", "/api/fees?volume=1000000", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["estimate"]["phoenix_fee_usdc"], 350.0);
    assert_eq!(body["estimate"]["builder_fee_bps"], 5);
    assert!((body["estimate"]["builder_fee_usdc"].as_f64().unwrap() - 499.825).abs() < 1e-9);
    let (_, fx) = call(&app, "GET", "/api/fees?volume=50000&symbol=eurusd", None).await;
    assert!((fx["estimate"]["phoenix_taker_fee_bps"].as_f64().unwrap() - 0.35).abs() < 1e-9);

    let (status, body) = call(&app, "GET", "/api/fees?volume=10&symbol=NOPE", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "no listed taker fee for NOPE");
    let (status, _) = call(&app, "GET", "/api/fees?volume=-1", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_demo_s_simulated_closes_land_in_the_fees_ledger() {
    let app = router(fees_state(), std::path::Path::new("/nonexistent"));
    let (status, _) = call(&app, "POST", "/api/demo", Some(json!({ "speed": 64 }))).await;
    assert_eq!(status, StatusCode::OK);
    for _ in 0..200 {
        let (_, body) = call(&app, "GET", "/api/fees", None).await;
        if body["fills"].as_u64().unwrap_or(0) > 0 {
            let entry = &body["entries"][0];
            assert_eq!(entry["trader"], TRADER);
            assert!(entry["session"].is_string());
            assert_eq!(entry["symbol"], "SOL");
            assert!(entry["fill"]["lots"].as_u64().unwrap() > 0);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no fill reached the ledger within 10 s");
}

#[tokio::test]
async fn health_says_which_delegate_signer_is_on() {
    let (_, body) = call(&app(), "GET", "/api/health", None).await;
    assert_eq!(body["delegate_signer"], "local");

    let f = crate::privy::fake::Fake::new("app-test", "secret-test");
    let url = f.spawn().await.unwrap();
    let dir = std::env::temp_dir().join(format!("pao-app-privy-{}", std::process::id()));
    let privy = crate::privy::Privy::new(
        crate::privy::Config::new("app-test".into(), "secret-test".into(), url),
        &dir,
    )
    .unwrap();
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth())
        .with_privy(Some(privy)),
        std::path::Path::new("/nonexistent"),
    );
    let (_, body) = call(&app, "GET", "/api/health", None).await;
    assert_eq!(body["delegate_signer"], "privy");
}

#[tokio::test]
async fn the_ui_is_served_for_revalidation_so_a_cdn_never_mixes_versions() {
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth()),
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web"),
    );
    for uri in ["/", "/app.js", "/app.css"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("host", "127.0.0.1:8400")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{uri}");
        assert_eq!(
            res.headers()
                .get("cache-control")
                .map(|v| v.to_str().unwrap()),
            Some("no-cache"),
            "{uri}"
        );
    }
}

#[tokio::test]
async fn a_second_trailing_stop_on_a_position_is_a_422_that_names_the_first() {
    let app = app();
    let (status, _) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "auto_protect", "params": { "trail_bps": 150 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["error"],
        "This SOL position already has a trailing stop from Auto-protect (ord-1). Cancel it first: two orders moving one stop on Phoenix would undo each other."
    );
}

#[tokio::test]
async fn a_traders_events_are_kept_for_a_page_that_loads_later() {
    let app = app();
    let (status, _) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut events = Value::Null;
    for _ in 0..50 {
        let (status, body) = call(&app, "GET", &format!("/api/events?trader={TRADER}"), None).await;
        assert_eq!(status, StatusCode::OK);
        events = body;
        if events.as_array().is_some_and(|a| !a.is_empty()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let e = &events[0];
    assert_eq!(e["type"], "order");
    assert_eq!(e["order"]["order_id"], "ord-1");
    assert_eq!(e["order"]["state"], "armed");
    assert!(
        e["at_ms"].as_u64().is_some_and(|t| t > 1_700_000_000_000),
        "{e}"
    );

    let (status, body) = call(
        &app,
        "GET",
        "/api/events?trader=EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU",
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let (status, body) = call(&app, "GET", "/api/events?trader=nope", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "trader is not a Solana address: nope");
}

/// An app whose clock the test moves, and no sessions.
fn signed_app() -> (Router, Arc<std::sync::atomic::AtomicU64>) {
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(auth_at(clock.clone())),
        std::path::Path::new("/nonexistent"),
    );
    (app, clock)
}

const NO_SESSION: (&str, &str) = (auth::SESSION_HEADER, "");

async fn challenge(app: &Router, owner: &str) -> (StatusCode, Value) {
    call_with(
        app,
        "POST",
        "/api/auth/challenge",
        Some(json!({ "owner": owner, "trader": TRADER })),
        &[NO_SESSION],
    )
    .await
}

async fn sign_in(app: &Router, signer: &solana_keypair::Keypair, c: &Value) -> (StatusCode, Value) {
    let sig = signer.sign_message(c["message"].as_str().unwrap().as_bytes());
    call_with(
        app,
        "POST",
        "/api/auth/session",
        Some(json!({ "nonce": c["nonce"], "signature": sig.to_string() })),
        &[NO_SESSION],
    )
    .await
}

fn order_json() -> Value {
    json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })
}

#[tokio::test]
async fn an_unsigned_arm_or_cancel_is_refused() {
    let (app, _) = signed_app();
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[NO_SESSION],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        "sign in with this trader's owner wallet to arm, cancel or change its orders and alerts"
    );
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[(auth::SESSION_HEADER, "made-up")],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, list) = call(&app, "GET", "/api/orders", None).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn the_owner_signs_in_and_arms() {
    let (app, _) = signed_app();
    let (status, c) = challenge(&app, &owner().pubkey().to_string()).await;
    assert_eq!(status, StatusCode::OK);
    let msg = c["message"].as_str().unwrap();
    assert!(
        msg.starts_with(&format!(
            "127.0.0.1:8400 wants you to sign in with your Solana account:\n{}\n",
            owner().pubkey()
        )),
        "{msg}"
    );
    assert!(msg.contains(&format!("\nTrader: {TRADER}\n")), "{msg}");
    assert!(
        msg.contains(&format!("\nNonce: {}\n", c["nonce"].as_str().unwrap())),
        "{msg}"
    );
    assert!(
        msg.ends_with("Expiration Time: 2027-01-15T08:05:00.000Z"),
        "{msg}"
    );
    let (status, s) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["trader"], TRADER);
    assert_eq!(s["expires_ms"], 1_800_000_000_000u64 + 30 * 60_000);
    let token = s["token"].as_str().unwrap();
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[(auth::SESSION_HEADER, token)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Signed out, the token no longer works.
    call_with(
        &app,
        "DELETE",
        "/api/auth/session",
        None,
        &[(auth::SESSION_HEADER, token)],
    )
    .await;
    let (status, _) = call_with(
        &app,
        "DELETE",
        "/api/orders/ord-1",
        None,
        &[(auth::SESSION_HEADER, token)],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_wallet_that_isnt_the_owner_is_refused() {
    let (app, _) = signed_app();
    let mallory = solana_keypair::Keypair::new_from_array([9; 32]);
    // It can't ask to sign in for the trader...
    let (status, body) = challenge(&app, &mallory.pubkey().to_string()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        format!(
            "{} doesn't own trader {TRADER}; its owner {} must sign",
            mallory.pubkey(),
            owner().pubkey()
        )
    );
    // ...nor sign the owner's challenge.
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (status, body) = sign_in(&app, &mallory, &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        format!(
            "the signature isn't {}'s over the sign-in message",
            owner().pubkey()
        )
    );
}

#[tokio::test]
async fn a_used_nonce_is_refused() {
    let (app, _) = signed_app();
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (status, _) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        "this sign-in request is unknown or already used: start again"
    );
    // A failed attempt uses the nonce up too.
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (status, _) = sign_in(&app, &solana_keypair::Keypair::new_from_array([9; 32]), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_expired_challenge_or_session_is_refused() {
    let (app, clock) = signed_app();
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    clock.fetch_add(auth::CHALLENGE_TTL_MS, std::sync::atomic::Ordering::SeqCst);
    let (status, body) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "this sign-in request expired: start again");

    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (_, s) = sign_in(&app, &owner(), &c).await;
    let token = s["token"].as_str().unwrap().to_string();
    clock.fetch_add(auth::SESSION_TTL_MS, std::sync::atomic::Ordering::SeqCst);
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[(auth::SESSION_HEADER, token.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "your sign-in expired: sign in again");
}

#[tokio::test]
async fn the_owner_cancels_from_a_second_client_and_nobody_else_can() {
    let (app, _) = signed_app();
    let phone = [("cf-connecting-ip", "198.51.100.1")];
    let laptop = [("cf-connecting-ip", "198.51.100.2")];
    let mut tokens = Vec::new();
    for client in [phone, laptop] {
        let (_, c) = call_with(
            &app,
            "POST",
            "/api/auth/challenge",
            Some(json!({ "owner": owner().pubkey().to_string(), "trader": TRADER })),
            &[client[0], NO_SESSION],
        )
        .await;
        let (status, s) = sign_in(&app, &owner(), &c).await;
        assert_eq!(status, StatusCode::OK);
        tokens.push(s["token"].as_str().unwrap().to_string());
    }
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[phone[0], (auth::SESSION_HEADER, tokens[0].as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Someone else, with no session, can't.
    let (status, _) = call_with(
        &app,
        "DELETE",
        "/api/orders/ord-1",
        None,
        &[("cf-connecting-ip", "198.51.100.66"), NO_SESSION],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = call_with(
        &app,
        "DELETE",
        "/api/orders/ord-1",
        None,
        &[laptop[0], (auth::SESSION_HEADER, tokens[1].as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cancelled");
}

#[tokio::test]
async fn a_session_for_one_trader_doesnt_reach_another() {
    let (app, _) = signed_app();
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (_, s) = sign_in(&app, &owner(), &c).await;
    let other = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": other, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })),
        &[(auth::SESSION_HEADER, s["token"].as_str().unwrap())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        format!("you signed in for trader {TRADER}, not {other}: sign in for this one")
    );
}

fn app_with_live(live: Option<crate::live::LiveConfig>) -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth())
        .with_live(live),
        std::path::Path::new("/nonexistent"),
    )
}

async fn arm(app: &Router, simulate: bool) -> Value {
    let (status, body) = call(
        app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 1_765_000_000_000u64 }, "simulate": simulate })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn a_trader_outside_live_mode_is_always_simulated() {
    let app = app_with_live(None);
    let body = arm(&app, false).await;
    assert_eq!(
        (&body["live"], &body["simulate"]),
        (&json!(false), &json!(true))
    );
    let (_, list) = call(&app, "GET", "/api/orders", None).await;
    assert_eq!(list[0]["simulate"], true);
    // Listed traders aren't enough when this one isn't on the list.
    let other = crate::live::LiveConfig::from_vars(
        None,
        Some("EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU"),
        None,
    )
    .unwrap();
    let body = arm(&app_with_live(other), false).await;
    assert_eq!(body["simulate"], true);
}

#[tokio::test]
async fn a_listed_trader_is_live_unless_the_order_is_simulated() {
    let app = app_with_live(crate::live::LiveConfig::from_vars(None, Some(TRADER), None).unwrap());
    let body = arm(&app, false).await;
    assert_eq!(
        (&body["live"], &body["simulate"]),
        (&json!(true), &json!(false))
    );
    let body = arm(&app, true).await;
    assert_eq!(
        (&body["live"], &body["simulate"]),
        (&json!(false), &json!(true))
    );
}

#[tokio::test]
async fn live_all_makes_owners_live_and_the_kill_switch_overrides_it() {
    let all = crate::live::LiveConfig::from_vars_all(None, None, None, Some("1")).unwrap();
    let app = app_with_live(all);
    let (_, health) = call(&app, "GET", "/api/health", None).await;
    assert_eq!(health["live_all"], true);
    assert_eq!(arm(&app, false).await["live"], true);
    let killed =
        crate::live::LiveConfig::from_vars_all(Some("0"), Some(TRADER), None, Some("1")).unwrap();
    let app = app_with_live(killed);
    let (_, health) = call(&app, "GET", "/api/health", None).await;
    assert_eq!(
        (&health["mode"], &health["live_all"]),
        (&json!("shadow"), &json!(false))
    );
    assert_eq!(arm(&app, false).await["simulate"], true);
}

#[tokio::test]
async fn another_client_cant_void_the_owners_challenge() {
    let (app, _) = signed_app();
    let ask = |ip: &'static str| {
        let app = app.clone();
        async move {
            call_with(
                &app,
                "POST",
                "/api/auth/challenge",
                Some(json!({ "owner": owner().pubkey().to_string(), "trader": TRADER })),
                &[("cf-connecting-ip", ip), NO_SESSION],
            )
            .await
        }
    };
    let (_, owners) = ask("198.51.100.1").await;
    // Someone else asks over and over: the owner's challenge stands, and theirs stop at 8.
    let mut refused = 0;
    for i in 0..20 {
        let ip: &'static str = Box::leak(format!("203.0.113.{i}").into_boxed_str());
        let (status, _) = ask(ip).await;
        refused += usize::from(status == StatusCode::TOO_MANY_REQUESTS);
    }
    assert_eq!(refused, 13);
    let (status, body) = sign_in(&app, &owner(), &owners).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The same client asking again replaces its own last challenge.
    let (_, first) = ask("198.51.100.1").await;
    let (_, second) = ask("198.51.100.1").await;
    assert_eq!(
        sign_in(&app, &owner(), &first).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(sign_in(&app, &owner(), &second).await.0, StatusCode::OK);
}
