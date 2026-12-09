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

/// A session of the owner's that [`call_with`] sends unless told otherwise.
const SESSION: &str = "owner-session";
/// The page the test requests come from, and where [`SESSION`] signed in.
const ORIGIN: &str = "http://127.0.0.1:8400";
/// Another trader of the owner's that the fake runtime can't read.
const UNREAD: &str = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";
/// The trader the stranger's wallet (`[9; 32]`) owns.
const STRANGERS: &str = "SysvarRent111111111111111111111111111111111";

/// [`TRADER`] and [`UNREAD`] are owned by `owner_now`; the clock reads `clock` (Unix ms).
fn auth_with(
    clock: Arc<std::sync::atomic::AtomicU64>,
    owner_now: Arc<Mutex<solana_pubkey::Pubkey>>,
    lookups: Arc<std::sync::atomic::AtomicUsize>,
) -> Arc<auth::Auth> {
    Arc::new(auth_keyed(clock, owner_now, lookups))
}

fn auth_keyed(
    clock: Arc<std::sync::atomic::AtomicU64>,
    owner_now: Arc<Mutex<solana_pubkey::Pubkey>>,
    lookups: Arc<std::sync::atomic::AtomicUsize>,
) -> auth::Auth {
    let wallets = owner_now.clone();
    auth::Auth::new(
        Arc::new(move |t| {
            lookups.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let o = *owner_now.lock().unwrap();
            Box::pin(async move {
                Ok([TRADER, UNREAD]
                    .contains(&t.to_string().as_str())
                    .then_some(o))
            })
        }),
        Arc::new(move |w| {
            let owner = *wallets.lock().unwrap();
            let stranger = solana_keypair::Keypair::new_from_array([9; 32]).pubkey();
            Box::pin(async move {
                Ok(if w == owner {
                    vec![TRADER.parse()?, UNREAD.parse()?]
                } else if w == stranger {
                    vec![STRANGERS.parse()?]
                } else {
                    vec![]
                })
            })
        }),
        Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst)),
    )
}

fn test_auth() -> Arc<auth::Auth> {
    let auth = auth_with(
        Arc::new(1_800_000_000_000u64.into()),
        Arc::new(Mutex::new(owner().pubkey())),
        Arc::default(),
    );
    auth.insert_session(SESSION, owner().pubkey(), ORIGIN, &[TRADER, UNREAD]);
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
    let (status, _, body) = call_full(app, method, uri, body, headers).await;
    (status, body)
}

/// A request from [`ORIGIN`] carrying [`SESSION`]'s cookie unless `headers` say otherwise; an
/// empty header value means none.
async fn call_full(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let session = format!("{}={SESSION}", auth::COOKIE);
    for (k, v) in [
        ("host", "127.0.0.1:8400"),
        ("cookie", session.as_str()),
        ("origin", ORIGIN),
    ] {
        if !headers.iter().any(|(h, _)| *h == k) {
            req = req.header(k, v);
        }
    }
    for (k, v) in headers {
        if !v.is_empty() {
            req = req.header(*k, *v);
        }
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
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        headers,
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
        .with_live(crate::live::LiveConfig::from_vars(None, Some(TRADER), None).unwrap())
        .with_fee_wallet(wallet_holding(1_000_000_000)),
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
        &[],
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
        let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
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
    assert_eq!(
        body["error"],
        "trail_bps must be 10..=5000: a live stop must sit at least 0.1% from the mark"
    );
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
    assert!(!a.origin_ok("https://andysakov.github.io"));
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
                .header("origin", "https://ratchet.teminife.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.headers()["access-control-allow-origin"],
        "https://ratchet.teminife.com"
    );
}

#[tokio::test]
async fn the_stream_needs_one_topic() {
    let (status, body) = call(&app(), "GET", "/api/stream", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "give one of trader= or session=");
}

#[tokio::test]
async fn the_page_runs_only_this_origin_s_scripts_and_is_never_framed() {
    let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth()),
        &web,
    );
    for uri in ["/", "/app.js"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("host", "localhost:8400")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{uri}");
        let csp = res.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        for directive in [
            "default-src 'self'",
            "script-src 'self';",
            "style-src 'self';",
            "frame-ancestors 'none'",
            "object-src 'none'",
            "base-uri 'none'",
        ] {
            assert!(csp.contains(directive), "{uri}: {directive} in {csp}");
        }
        assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }
    // Nothing the policy would block: no inline script or style in the page.
    let html = std::fs::read_to_string(web.join("index.html")).unwrap();
    assert!(
        !html.contains("<script>") && !html.contains("<style"),
        "{html}"
    );
    assert!(
        !html.contains(" style=") && !html.contains(" onclick="),
        "{html}"
    );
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
    let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
    assert_eq!(list, json!([]));
    for origin in ["http://127.0.0.1:8400"] {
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
        assert!(body["session_id"].as_str().unwrap().starts_with("demo-"));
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
            "trail_bps must be 10..=5000: a live stop must sit at least 0.1% from the mark",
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
/// A trail puts its stop that far from the best mark: under 0.1%, nearer than a live stop may
/// sit, so it isn't armed. 0.1% is.
#[test]
fn a_trail_under_a_tenth_of_a_percent_is_refused_at_arming() {
    for (spec, ok) in [
        (
            OrderSpec::Trailing {
                trail_bps: 9,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            },
            false,
        ),
        (
            OrderSpec::Trailing {
                trail_bps: 10,
                min_step_ticks: 5,
                min_interval_slots: 25,
                backstop_slots: 20,
            },
            true,
        ),
        (
            OrderSpec::Bracket {
                trail_bps: 9,
                take_profit_price: 70.0,
            },
            false,
        ),
        (
            OrderSpec::Bracket {
                trail_bps: 10,
                take_profit_price: 70.0,
            },
            true,
        ),
        (
            OrderSpec::AutoProtect {
                trail_bps: 9,
                symbols: None,
            },
            false,
        ),
        (
            OrderSpec::AutoProtect {
                trail_bps: 10,
                symbols: None,
            },
            true,
        ),
    ] {
        let want = if ok {
            Ok(())
        } else {
            Err(
                "trail_bps must be 10..=5000: a live stop must sit at least 0.1% from the mark"
                    .to_string(),
            )
        };
        assert_eq!(super::types::validate(&spec), want, "{spec:?}");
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

/// An app whose clock and whose trader's owner the test moves, and no sessions.
fn signed_app() -> (
    Router,
    Arc<std::sync::atomic::AtomicU64>,
    Arc<Mutex<solana_pubkey::Pubkey>>,
) {
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let owner_now = Arc::new(Mutex::new(owner().pubkey()));
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(auth_with(clock.clone(), owner_now.clone(), Arc::default())),
        std::path::Path::new("/nonexistent"),
    );
    (app, clock, owner_now)
}

const NO_SESSION: (&str, &str) = ("cookie", "");

fn with_cookie(token: &str) -> String {
    format!("{}={token}", auth::COOKIE)
}

async fn challenge(app: &Router, owner: &str) -> (StatusCode, Value) {
    call_with(
        app,
        "POST",
        "/api/auth/challenge",
        Some(json!({ "owner": owner })),
        &[NO_SESSION],
    )
    .await
}

/// Signs `c`'s message with `signer` from [`ORIGIN`]; the session token from the cookie set.
async fn sign_in(
    app: &Router,
    signer: &solana_keypair::Keypair,
    c: &Value,
) -> (StatusCode, Value, Option<String>) {
    sign_in_from(app, signer, c, ORIGIN).await
}

async fn sign_in_from(
    app: &Router,
    signer: &solana_keypair::Keypair,
    c: &Value,
    origin: &str,
) -> (StatusCode, Value, Option<String>) {
    let sig = signer.sign_message(c["message"].as_str().unwrap().as_bytes());
    let (status, headers, body) = call_full(
        app,
        "POST",
        "/api/auth/session",
        Some(json!({ "message": c["message"], "mac": c["mac"], "signature": sig.to_string() })),
        &[NO_SESSION, ("origin", origin)],
    )
    .await;
    let token = headers
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix(&format!("{}=", auth::COOKIE)))
        .and_then(|v| v.split(';').next())
        .map(str::to_string);
    (status, body, token)
}

async fn signed_in(app: &Router) -> String {
    let (_, c) = challenge(app, &owner().pubkey().to_string()).await;
    let (status, body, token) = sign_in(app, &owner(), &c).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    token.unwrap()
}

fn order_json() -> Value {
    json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })
}

async fn arm_as(app: &Router, cookie: &str) -> (StatusCode, Value) {
    call_with(
        app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[("cookie", cookie)],
    )
    .await
}

#[tokio::test]
async fn an_unsigned_arm_or_cancel_is_refused() {
    let (app, _, _) = signed_app();
    let (status, body) = arm_as(&app, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        "sign in with this trader's owner wallet to arm, cancel or change its orders and alerts"
    );
    let (status, _) = arm_as(&app, &with_cookie("made-up")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let token = signed_in(&app).await;
    let (status, _) = arm_as(&app, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call_with(&app, "DELETE", "/api/orders/ord-1", None, &[NO_SESSION]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// (1) The token lives only in an httpOnly, Secure, SameSite=Strict cookie: the page never
/// sees it, and the old header doesn't carry a session.
#[tokio::test]
async fn the_session_is_an_http_only_cookie_the_page_never_sees() {
    let (app, _, _) = signed_app();
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let sig = owner().sign_message(c["message"].as_str().unwrap().as_bytes());
    let (status, headers, body) = call_full(
        &app,
        "POST",
        "/api/auth/session",
        Some(json!({ "message": c["message"], "mac": c["mac"], "signature": sig.to_string() })),
        &[NO_SESSION, ("origin", ORIGIN)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["expires_ms", "owner"]
    );
    let set = headers["set-cookie"].to_str().unwrap();
    let token = set
        .strip_prefix("ratchet_session=")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert!(token.contains('.'), "{token}");
    assert_eq!(
        set,
        format!(
            "ratchet_session={token}; Path=/; Max-Age=604800; HttpOnly; Secure; SameSite=Strict"
        )
    );
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[NO_SESSION, ("x-ratchet-session", token)],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, who) = call_with(
        &app,
        "GET",
        "/api/auth/session",
        None,
        &[("cookie", &with_cookie(token))],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(who["owner"], owner().pubkey().to_string());
    let (_, headers, _) = call_full(
        &app,
        "DELETE",
        "/api/auth/session",
        None,
        &[("cookie", &with_cookie(token))],
    )
    .await;
    assert!(
        headers["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(
        arm_as(&app, &with_cookie(token)).await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// (1) Credentialed CORS for the app, the landing page and local pages only.
#[tokio::test]
async fn cookies_cross_origin_only_from_the_app_and_landing_origins() {
    for (origin, allowed) in [
        ("https://ratchet-app.teminife.com", true),
        ("https://ratchet.teminife.com", true),
        ("http://127.0.0.1:5173", true),
        ("https://andysakov.github.io", false),
        ("https://evil.example", false),
    ] {
        let res = app()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri("/api/orders")
                    .header("host", "127.0.0.1:8400")
                    .header("origin", origin)
                    .header("access-control-request-method", "POST")
                    .header("access-control-request-headers", "content-type")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let h = res.headers();
        assert_eq!(
            h.get("access-control-allow-origin")
                .map(|v| v.to_str().unwrap()),
            allowed.then_some(origin),
            "{origin}"
        );
        // Credentials count only alongside a matching allow-origin.
        if allowed {
            assert_eq!(h["access-control-allow-credentials"], "true");
        }
    }
}

/// The GitHub Pages build is another site: the session cookie never reaches it, so it may read
/// the API and nothing else.
#[tokio::test]
async fn the_github_pages_build_reads_and_changes_nothing() {
    let allowed = |method: &str, path: &str, asks: Option<&str>| {
        let mut r = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8400")
            .header("origin", GH_PAGES_ORIGIN);
        if let Some(m) = asks {
            r = r.header("access-control-request-method", m);
        }
        let r = r.body(Body::empty()).unwrap();
        async move {
            let res = app().oneshot(r).await.unwrap();
            (
                res.status(),
                res.headers()
                    .get("access-control-allow-origin")
                    .map(|v| v.to_str().unwrap().to_string()),
            )
        }
    };
    let ours = Some(GH_PAGES_ORIGIN.to_string());
    assert_eq!(
        allowed("GET", "/api/health", None).await,
        (StatusCode::OK, ours.clone())
    );
    assert_eq!(
        allowed("OPTIONS", "/api/sample-traders", Some("GET"))
            .await
            .1,
        ours
    );
    assert_eq!(allowed("OPTIONS", "/api/demo", Some("POST")).await.1, None);
    assert_eq!(
        allowed("POST", "/api/demo", None).await,
        (StatusCode::FORBIDDEN, None)
    );
}

/// The app answers on two public names; a session is per name, so pages load on the first.
#[tokio::test]
async fn a_second_public_host_sends_page_loads_to_the_first() {
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new(
                [0, 0, 0, 0].into(),
                8080,
                &[PUBLIC.into(), "ratchet-app.fly.dev".into()],
            ),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth()),
        std::path::Path::new("/nonexistent"),
    );
    let get = |host: &'static str, uri: &'static str| {
        let app = app.clone();
        async move {
            let res = app
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("host", host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            (
                res.status(),
                res.headers()
                    .get("location")
                    .map(|v| v.to_str().unwrap().to_string()),
            )
        }
    };
    assert_eq!(
        get("ratchet-app.fly.dev", "/?api=x").await,
        (
            StatusCode::PERMANENT_REDIRECT,
            Some("https://ratchet-app.teminife.com/?api=x".into())
        )
    );
    assert_eq!(
        get("ratchet-app.fly.dev", "/api/health").await,
        (StatusCode::OK, None)
    );
    assert_eq!(get(PUBLIC, "/").await, (StatusCode::OK, None));
}

/// (3) A challenge is stateless: an HMAC over the message. A forged or edited one, a used
/// nonce, or a message for another host is refused; nothing caps how often the owner signs.
#[tokio::test]
async fn challenges_are_hmac_checked_single_use_and_uncapped() {
    let (app, _, _) = signed_app();
    let (status, c) = challenge(&app, &owner().pubkey().to_string()).await;
    assert_eq!(status, StatusCode::OK);
    let message = c["message"].as_str().unwrap();
    assert!(message.starts_with(&format!(
        "127.0.0.1:8400 wants you to sign in with your Solana account:\n{}\n\nSign in to Ratchet to arm, cancel and change orders and alerts on the Phoenix trader accounts this wallet owns.",
        owner().pubkey()
    )), "{message}");
    assert!(
        message.ends_with("Expiration Time: 2027-01-15T08:05:00.000Z"),
        "{message}"
    );
    let mut forged = c.clone();
    forged["mac"] = json!("00".repeat(32));
    let (status, body, _) = sign_in(&app, &owner(), &forged).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        "this sign-in request isn't one this server issued: start again"
    );
    let mut edited = c.clone();
    edited["message"] = json!(message.replace(
        "Expiration Time: 2027-01-15T08:05",
        "Expiration Time: 2099-01-15T08:05"
    ));
    assert_eq!(
        sign_in(&app, &owner(), &edited).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _, _) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body, _) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        "this sign-in request was already used: start again"
    );
    let (_, other_host) = call_with(
        &app,
        "POST",
        "/api/auth/challenge",
        Some(json!({ "owner": owner().pubkey().to_string() })),
        &[NO_SESSION, ("host", "localhost:8400")],
    )
    .await;
    let (status, body, _) = sign_in(&app, &owner(), &other_host).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        "this sign-in request was for localhost:8400, not 127.0.0.1:8400: start again"
    );
    // Strangers asking for challenges change nothing, and the owner signs in as often as they like.
    let (_, pending) = challenge(&app, &owner().pubkey().to_string()).await;
    for i in 0..50 {
        let ip = format!("203.0.113.{i}");
        call_with(
            &app,
            "POST",
            "/api/auth/challenge",
            Some(json!({ "owner": owner().pubkey().to_string() })),
            &[("cf-connecting-ip", &ip), NO_SESSION],
        )
        .await;
    }
    assert_eq!(sign_in(&app, &owner(), &pending).await.0, StatusCode::OK);
    // More sign-ins than the old per-trader cap (16), each from its own client so the general
    // rate limit doesn't apply.
    for i in 0..20 {
        let ip = format!("198.51.100.{i}");
        let (_, c) = call_with(
            &app,
            "POST",
            "/api/auth/challenge",
            Some(json!({ "owner": owner().pubkey().to_string() })),
            &[("cf-connecting-ip", &ip), NO_SESSION],
        )
        .await;
        let sig = owner().sign_message(c["message"].as_str().unwrap().as_bytes());
        let (status, body) = call_with(
            &app,
            "POST",
            "/api/auth/session",
            Some(json!({ "message": c["message"], "mac": c["mac"], "signature": sig.to_string() })),
            &[("cf-connecting-ip", &ip), NO_SESSION],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{i}: {body}");
    }
}

#[tokio::test]
async fn a_wallet_that_isnt_the_owner_is_refused() {
    let (app, _, _) = signed_app();
    let stranger = solana_keypair::Keypair::new_from_array([9; 32]);
    // Signing the owner's message with another key fails.
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (status, body, _) = sign_in(&app, &stranger, &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"],
        format!(
            "the signature isn't {}'s over the sign-in message",
            owner().pubkey()
        )
    );
    // Signing in as yourself (you own a trader) works, and reaches none of the owner's.
    let (_, c) = challenge(&app, &stranger.pubkey().to_string()).await;
    let (status, _, token) = sign_in(&app, &stranger, &c).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = arm_as(&app, &with_cookie(&token.unwrap())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        format!(
            "{} didn't own trader {TRADER} when it signed in: if it does now, sign in again",
            stranger.pubkey()
        )
    );
}

#[tokio::test]
async fn an_expired_challenge_or_session_is_refused() {
    let (app, clock, _) = signed_app();
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    clock.fetch_add(auth::CHALLENGE_TTL_MS, std::sync::atomic::Ordering::SeqCst);
    let (status, body, _) = sign_in(&app, &owner(), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "this sign-in request expired: start again");
    let token = signed_in(&app).await;
    clock.fetch_add(auth::SESSION_TTL_MS, std::sync::atomic::Ordering::SeqCst);
    let (status, body) = arm_as(&app, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "your sign-in expired: sign in again");
}

/// Only a wallet that owns a Phoenix trader account on chain gets a session.
#[tokio::test]
async fn a_wallet_that_owns_no_trader_gets_no_session() {
    let (app, _, _) = signed_app();
    let nobody = solana_keypair::Keypair::new_from_array([13; 32]);
    let (_, c) = challenge(&app, &nobody.pubkey().to_string()).await;
    let (status, body, token) = sign_in(&app, &nobody, &c).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        format!(
            "{} owns no Phoenix trader account: open one at Phoenix, then sign in",
            nobody.pubkey()
        )
    );
    assert_eq!(token, None);
}

/// A signed-in wallet makes the server read owners of its own traders only: asking about any
/// other address reads nothing from chain.
#[tokio::test]
async fn a_signed_in_wallet_cant_make_the_server_look_up_other_addresses() {
    let lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(auth_with(
            Arc::new(1_800_000_000_000u64.into()),
            Arc::new(Mutex::new(owner().pubkey())),
            lookups.clone(),
        )),
        std::path::Path::new("/nonexistent"),
    );
    let stranger = solana_keypair::Keypair::new_from_array([9; 32]);
    let (_, c) = challenge(&app, &stranger.pubkey().to_string()).await;
    let cookie = with_cookie(&sign_in(&app, &stranger, &c).await.2.unwrap());
    for i in 0..10u8 {
        let other = solana_pubkey::Pubkey::new_from_array([i + 100; 32]);
        for uri in [
            format!("/api/orders?trader={other}"),
            format!("/api/events?trader={other}"),
        ] {
            call_with(&app, "GET", &uri, None, &[("cookie", &cookie)]).await;
        }
    }
    assert_eq!(arm_as(&app, &cookie).await.0, StatusCode::FORBIDDEN);
    assert_eq!(lookups.load(std::sync::atomic::Ordering::SeqCst), 0);
    // Its own trader is read.
    call_with(
        &app,
        "GET",
        &format!("/api/orders?trader={STRANGERS}"),
        None,
        &[("cookie", &cookie)],
    )
    .await;
    assert_eq!(lookups.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// (2) The owner is read from chain again for every change, and at most 30 s ago for a
/// read: a new owner on chain ends the old one's write access at once, its reads within 30 s.
#[tokio::test]
async fn an_owner_change_on_chain_ends_writes_at_once_and_reads_within_30_s() {
    let (app, clock, owner_now) = signed_app();
    let token = signed_in(&app).await;
    assert_eq!(arm_as(&app, &with_cookie(&token)).await.0, StatusCode::OK);
    let buyer = solana_keypair::Keypair::new_from_array([11; 32]).pubkey();
    *owner_now.lock().unwrap() = buyer;
    clock.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // A read trusts the owner read at the arm.
    assert_eq!(orders_as(&app, &token).await, StatusCode::OK);
    let (status, body) = call_with(
        &app,
        "DELETE",
        "/api/orders/ord-1",
        None,
        &[("cookie", &with_cookie(&token))],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        format!(
            "{} doesn't own trader {TRADER}; its owner {buyer} must sign in",
            owner().pubkey()
        )
    );
    // That change read the new owner: reads end too.
    assert_eq!(orders_as(&app, &token).await, StatusCode::FORBIDDEN);
}

async fn orders_as(app: &Router, token: &str) -> StatusCode {
    let uri = format!("/api/orders?trader={TRADER}");
    call_with(app, "GET", &uri, None, &[("cookie", &with_cookie(token))])
        .await
        .0
}

/// A read's owner, cached, is read again after 30 s.
#[tokio::test]
async fn a_read_sees_an_owner_change_within_30_s() {
    let (app, clock, owner_now) = signed_app();
    let token = signed_in(&app).await;
    assert_eq!(orders_as(&app, &token).await, StatusCode::OK);
    *owner_now.lock().unwrap() = solana_keypair::Keypair::new_from_array([11; 32]).pubkey();
    assert_eq!(orders_as(&app, &token).await, StatusCode::OK);
    clock.fetch_add(auth::OWNER_TTL_MS, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(orders_as(&app, &token).await, StatusCode::FORBIDDEN);
}

/// (4) A session works only from the page origin that signed in.
#[tokio::test]
async fn a_session_works_only_from_the_origin_that_signed_in() {
    let (app, _, _) = signed_app();
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let (status, _, token) = sign_in_from(&app, &owner(), &c, "https://ratchet.teminife.com").await;
    assert_eq!(status, StatusCode::OK);
    let cookie = with_cookie(&token.unwrap());
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[("cookie", &cookie), ("origin", ORIGIN)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        "this sign-in was made on https://ratchet.teminife.com, not on this page: sign in again here"
    );
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[
            ("cookie", &cookie),
            ("origin", "https://ratchet.teminife.com"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // A same-origin GET carries no Origin: Sec-Fetch-Site and the host stand in for it.
    let token = signed_in(&app).await;
    let mine = format!("/api/orders?trader={TRADER}");
    let get = |extra: &'static [(&'static str, &'static str)]| {
        let app = app.clone();
        let cookie = with_cookie(&token);
        let mine = mine.clone();
        async move {
            let mut h: Vec<(&str, &str)> = vec![("cookie", &cookie), ("origin", "")];
            h.extend_from_slice(extra);
            call_with(&app, "GET", &mine, None, &h).await.1
        }
    };
    assert_eq!(
        get(&[("sec-fetch-site", "same-origin")])
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(get(&[("sec-fetch-site", "cross-site")]).await, json!([]));
    assert_eq!(get(&[]).await, json!([]));
    // Signing in needs an Origin.
    let (_, c) = challenge(&app, &owner().pubkey().to_string()).await;
    let sig = owner().sign_message(c["message"].as_str().unwrap().as_bytes());
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/auth/session",
        Some(json!({ "message": c["message"], "mac": c["mac"], "signature": sig.to_string() })),
        &[NO_SESSION, ("origin", "")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"],
        "sign in from the Ratchet app: this request has no Origin"
    );
}

/// (7) One sign-in covers every trader the wallet owns.
#[tokio::test]
async fn one_sign_in_covers_every_trader_the_wallet_owns() {
    let (app, _, _) = signed_app();
    let cookie = with_cookie(&signed_in(&app).await);
    assert_eq!(arm_as(&app, &cookie).await.0, StatusCode::OK);
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": UNREAD, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })),
        &[("cookie", &cookie)],
    )
    .await;
    // Past sign-in: the runtime's own refusal for a trader it can't read.
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}

#[tokio::test]
async fn the_owner_cancels_from_a_second_client_and_nobody_else_can() {
    let (app, _, _) = signed_app();
    let phone = signed_in(&app).await;
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/orders",
        Some(order_json()),
        &[
            ("cf-connecting-ip", "198.51.100.1"),
            ("cookie", &with_cookie(&phone)),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stranger = solana_keypair::Keypair::new_from_array([9; 32]);
    let (_, c) = challenge(&app, &stranger.pubkey().to_string()).await;
    let theirs = sign_in(&app, &stranger, &c).await.2.unwrap();
    let (status, _) = call_with(
        &app,
        "DELETE",
        "/api/orders/ord-1",
        None,
        &[
            ("cf-connecting-ip", "203.0.113.7"),
            ("cookie", &with_cookie(&theirs)),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let laptop = signed_in(&app).await;
    let (status, o) = call_with(
        &app,
        "DELETE",
        "/api/orders/ord-1",
        None,
        &[
            ("cf-connecting-ip", "198.51.100.2"),
            ("cookie", &with_cookie(&laptop)),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(o["state"], "cancelled");
}

/// (5) A trader's alert stream is its owner's alone.
#[tokio::test]
async fn a_traders_alert_stream_needs_its_owners_session() {
    let (app, _, _) = signed_app();
    let uri = format!("/api/alerts/stream?trader={TRADER}");
    let (status, _, _) = call_full(&app, "GET", &uri, None, &[NO_SESSION]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let cookie = with_cookie(&signed_in(&app).await);
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&uri)
                .header("host", "127.0.0.1:8400")
                .header("origin", ORIGIN)
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

/// Everything `uri`'s event stream sends within `ms`.
async fn stream_text(app: &Router, uri: &str, cookie: &str, ms: u64) -> String {
    use futures::StreamExt as _;
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", "127.0.0.1:8400")
                .header("origin", ORIGIN)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut body = res.into_body().into_data_stream();
    let mut text = String::new();
    let end = tokio::time::Instant::now() + std::time::Duration::from_millis(ms);
    while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(end, body.next()).await {
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    text
}

/// (5) Non-owners see a trader's marks only: no orders, order ids, trigger prices or
/// transactions, on the stream, in the history or in the order list.
#[tokio::test]
async fn non_owners_see_no_order_ids_or_trigger_prices() {
    let (app, _, _) = signed_app();
    let cookie = with_cookie(&signed_in(&app).await);
    let uri = format!("/api/stream?trader={TRADER}");
    let owner_view = tokio::spawn({
        let (app, uri, cookie) = (app.clone(), uri.clone(), cookie.clone());
        async move { stream_text(&app, &uri, &cookie, 600).await }
    });
    let public_view = tokio::spawn({
        let (app, uri) = (app.clone(), uri.clone());
        async move { stream_text(&app, &uri, "", 600).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(arm_as(&app, &cookie).await.0, StatusCode::OK);
    let (owner_view, public_view) = (owner_view.await.unwrap(), public_view.await.unwrap());
    assert!(
        owner_view.contains("\"order_id\":\"ord-1\""),
        "{owner_view}"
    );
    assert!(!public_view.contains("ord-1"), "{public_view}");
    assert!(!public_view.contains("\"type\":\"order\""), "{public_view}");
    assert!(!public_view.contains("\"type\":\"sim\""), "{public_view}");

    let events = format!("/api/events?trader={TRADER}");
    let (_, mine) = call_with(&app, "GET", &events, None, &[("cookie", &cookie)]).await;
    assert_eq!(mine[0]["order"]["order_id"], "ord-1");
    let (_, theirs) = call_with(&app, "GET", &events, None, &[NO_SESSION]).await;
    assert!(!theirs.to_string().contains("ord-1"), "{theirs}");
    let orders = format!("/api/orders?trader={TRADER}");
    let (_, mine) = call_with(&app, "GET", &orders, None, &[("cookie", &cookie)]).await;
    assert_eq!(mine[0]["order_id"], "ord-1");
    let (_, theirs) = call_with(&app, "GET", &orders, None, &[NO_SESSION]).await;
    assert_eq!(theirs, json!([]));
    let (status, _) = call_with(&app, "GET", "/api/orders", None, &[NO_SESSION]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// (5) An open stream stops showing orders once its viewer signs out.
#[tokio::test]
async fn an_open_stream_shows_orders_only_while_signed_in() {
    let (app, _, _) = signed_app();
    let viewer = with_cookie(&signed_in(&app).await);
    let other = with_cookie(&signed_in(&app).await);
    let uri = format!("/api/stream?trader={TRADER}");
    let seen = tokio::spawn({
        let (app, uri, viewer) = (app.clone(), uri.clone(), viewer.clone());
        async move { stream_text(&app, &uri, &viewer, 800).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(arm_as(&app, &other).await.0, StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    call_with(
        &app,
        "DELETE",
        "/api/auth/session",
        None,
        &[("cookie", &viewer)],
    )
    .await;
    assert_eq!(
        call_with(
            &app,
            "DELETE",
            "/api/orders/ord-1",
            None,
            &[("cookie", &other)]
        )
        .await
        .0,
        StatusCode::OK
    );
    let seen = seen.await.unwrap();
    assert!(seen.contains("\"state\":\"armed\""), "{seen}");
    assert!(!seen.contains("\"state\":\"cancelled\""), "{seen}");
}

#[test]
fn the_public_view_is_marks_only() {
    let sim = json!({ "type": "sim", "order_id": "ord-1", "ok": false, "units": 5, "error": "stop at 150.5", "fill": null, "stop_after": 150.5, "signature": "5ig" });
    assert_eq!(public_view(sim), None);
    let mark = json!({ "type": "mark", "symbol": "SOL", "price": 150.0, "slot": 1, "ts": 2 });
    assert_eq!(public_view(mark.clone()), Some(mark));
    assert_eq!(public_view(json!({ "type": "order", "order": {} })), None);
    assert_eq!(
        public_view(json!({ "type": "step", "order_id": "ord-1" })),
        None
    );
}

/// The order ids a subscription receives within 200 ms.
async fn orders_seen(sub: &mut crate::runtime::Subscription) -> Vec<String> {
    let mut ids = vec![];
    let end = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    while let Ok(Some(e)) = tokio::time::timeout_at(end, sub.recv()).await {
        if let Event::Order { order } = e {
            ids.push(order.order_id);
        }
    }
    ids
}

/// (6) A demo visitor arms their own simulated orders in their session; its id is
/// unguessable and no other subscriber sees them.
#[tokio::test]
async fn a_visitor_arms_in_their_own_demo_and_nobody_else_sees_it() {
    let rt = crate::runtime::testing::spawn_runtime().0;
    let app = router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            rt.clone(),
        )
        .with_auth(test_auth()),
        std::path::Path::new("/nonexistent"),
    );
    let (_, a) = call_with(
        &app,
        "POST",
        "/api/demo",
        Some(json!({})),
        &[("cf-connecting-ip", "203.0.113.1"), NO_SESSION],
    )
    .await;
    let (_, b) = call_with(
        &app,
        "POST",
        "/api/demo",
        Some(json!({})),
        &[("cf-connecting-ip", "203.0.113.2"), NO_SESSION],
    )
    .await;
    let (a, b) = (
        a["session_id"].as_str().unwrap().to_string(),
        b["session_id"].as_str().unwrap().to_string(),
    );
    for s in [&a, &b] {
        let id = s.strip_prefix("demo-").unwrap();
        assert!(
            id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()),
            "{s}"
        );
    }
    assert_ne!(a, b);
    let mut mine = rt.subscribe(crate::runtime::Filter::Session(a.clone()));
    let mut other = rt.subscribe(crate::runtime::Filter::Session(b.clone()));
    let mut trader = rt.subscribe(crate::runtime::Filter::Trader(TRADER.into()));
    let (status, body) = call_with(
        &app,
        "POST",
        &format!("/api/demo/{a}/orders"),
        Some(json!({ "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 4_102_444_800_000u64 } })),
        &[NO_SESSION],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["simulate"], true);
    let id = body["order_id"].as_str().unwrap().to_string();
    assert!(id.starts_with(&format!("{a}-ord-")), "{id}");
    assert!(orders_seen(&mut mine).await.contains(&id));
    assert!(!orders_seen(&mut other).await.contains(&id));
    assert!(!orders_seen(&mut trader).await.contains(&id));
    let (status, body) = call_with(
        &app,
        "POST",
        "/api/demo/demo-1/orders",
        Some(json!({ "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 4_102_444_800_000u64 } })),
        &[NO_SESSION],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "no such demo running: play it again");
}

fn app_with_live(live: Option<crate::live::LiveConfig>) -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth())
        .with_live(live)
        .with_fee_wallet(wallet_holding(1_000_000_000)),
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
    let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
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

fn live_app_on(rt: crate::runtime::Runtime) -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            rt,
        )
        .with_auth(test_auth())
        .with_live(Some(crate::live::LiveConfig {
            traders: [TRADER.parse().unwrap()].into(),
            max_usdc: 15.0,
            all: false,
        }))
        .with_fee_wallet(wallet_holding(1_000_000_000)),
        std::path::Path::new("/nonexistent"),
    )
}

/// Arming a live order waits for its first send: refused, it is a 422 saying it couldn't be
/// placed and why, and it never shows among the trader's orders.
#[tokio::test]
async fn a_refused_first_send_fails_the_arm_and_never_lists_the_order() {
    let (rt, feeds) = crate::runtime::testing::spawn_live_runtime(crate::live::Outcome {
        signature: None,
        status: None,
        refused: Some("the shadow simulation failed: the fee payer has no SOL account".into()),
        error: None,
        retry: false,
    });
    let app = live_app_on(rt);
    // Plays the tape once the runtime subscribes to the order's market.
    tokio::task::spawn_blocking(move || {
        if let Ok((_, ticks)) = feeds.recv_timeout(std::time::Duration::from_secs(5)) {
            for (_, tick) in crate::runtime::testing::tape().into_iter().take(50) {
                if ticks.blocking_send(tick).is_err() {
                    return;
                }
            }
        }
    });
    let (status, body) = call(
        &app,
        "POST",
        "/api/orders",
        Some(json!({ "trader": TRADER, "symbol": "SOL", "kind": "trailing", "params": { "trail_bps": 80 } })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"],
        "couldn't place it: the shadow simulation failed: the fee payer has no SOL account"
    );
    let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
    assert_eq!(list, json!([]));
    // The attempt stays in the trader's transactions (the history is kept as events arrive).
    let mut events = Value::Null;
    for _ in 0..50 {
        events = call(&app, "GET", &format!("/api/events?trader={TRADER}"), None)
            .await
            .1;
        if events
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "sim")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "sim" && e["refused"].is_string()),
        "{events}"
    );
}

/// Orders still placing count against the per-client cap, and so do arms in flight: arms
/// waiting on their first send can't stack past it.
#[tokio::test]
async fn orders_still_placing_count_against_the_cap() {
    // No marks arrive: every order stays placing, its arm waiting.
    let (rt, _feeds) = crate::runtime::testing::spawn_live_runtime(crate::live::Outcome {
        signature: None,
        status: Some("sending".into()),
        refused: None,
        error: None,
        retry: false,
    });
    let app = live_app_on(rt);
    let order = json!({ "trader": TRADER, "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 1_765_000_000_000u64 } });
    let me = [("cf-connecting-ip", "198.51.100.1")];
    for _ in 0..20 {
        let (app, order) = (app.clone(), order.clone());
        tokio::spawn(async move { call_with(&app, "POST", "/api/orders", Some(order), &me).await });
    }
    // The rate limit's burst is spent too: wait for a token so the cap is what refuses.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    let (status, body) = call_with(&app, "POST", "/api/orders", Some(order), &me).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(
        body["error"],
        "you have 20 live orders: cancel one to arm another"
    );
}

const WALLET: &str = "SysvarC1ock11111111111111111111111111111111";

/// A trading wallet holding `lamports`.
fn wallet_holding(lamports: u64) -> super::FeeWallet {
    Arc::new(move |_| Box::pin(async move { Ok((WALLET.parse().unwrap(), lamports)) }))
}

fn live_app_with_wallet(lamports: u64) -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(test_auth())
        .with_live(crate::live::LiveConfig::from_vars(None, Some(TRADER), None).unwrap())
        .with_fee_wallet(wallet_holding(lamports)),
        std::path::Path::new("/nonexistent"),
    )
}

/// A live arm is refused when the trading wallet can't pay for one more send, naming the
/// wallet to top up; a simulated order needs no SOL.
#[tokio::test]
async fn a_live_arm_is_refused_when_the_trading_wallet_cant_pay_one_send() {
    let order = json!({ "trader": TRADER, "symbol": "SOL", "kind": "time_exit", "params": { "at_unix_ms": 1_765_000_000_000u64 } });
    let app = live_app_with_wallet(super::ONE_SEND_LAMPORTS - 1);
    let (status, body) = call(&app, "POST", "/api/orders", Some(order.clone())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"],
        format!(
            "the trading wallet {WALLET} holds 0.000510 SOL, too little to pay for one more send: send SOL to {WALLET}, then arm again"
        )
    );
    let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
    assert_eq!(list, json!([]));
    let mut simulated = order.clone();
    simulated["simulate"] = json!(true);
    let (status, body) = call(&app, "POST", "/api/orders", Some(simulated)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let app = live_app_with_wallet(super::ONE_SEND_LAMPORTS);
    let (status, body) = call(&app, "POST", "/api/orders", Some(order)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[test]
fn the_trading_wallet_is_low_under_a_hundredth_of_a_sol() {
    let w: Pubkey = WALLET.parse().unwrap();
    let v = super::fee_wallet_view(w, 9_999_999);
    assert_eq!(
        (v.address.as_str(), v.sol, v.low, v.can_send),
        (WALLET, 0.009999999, true, true)
    );
    let v = super::fee_wallet_view(w, 10_000_000);
    assert_eq!((v.low, v.can_send), (false, true));
    let v = super::fee_wallet_view(w, 509_999);
    assert_eq!((v.low, v.can_send), (true, false));
}

#[tokio::test]
async fn a_restart_keeps_the_fees_ledger_and_who_placed_each_order() {
    let dir = crate::persist::test_dir("app-restart");
    let store = Arc::new(crate::persist::Store::open(&dir).unwrap());
    store.add_fill(&crate::fees::LedgerEntry {
        order_id: "ord-1".into(),
        trader: TRADER.into(),
        session: None,
        symbol: "SOL".into(),
        ts_ms: 1,
        fill: crate::fees::Fill {
            lots: 1_811,
            avg_price: 57.56,
            quote_usdc: 1042.4116,
            phoenix_fee_usdc: 0.32836,
            builder_fee_usdc: 0.521041,
        },
    });
    store.save_order_clients(&BTreeMap::from([(
        "ord-1".to_string(),
        "203.0.113.7".to_string(),
    )]));
    drop(store);
    let state = fees_state().with_store(Arc::new(crate::persist::Store::open(&dir).unwrap()));
    assert_eq!(
        state.inner.lock().unwrap().placed_by,
        BTreeMap::from([("ord-1".to_string(), "203.0.113.7".to_string())])
    );
    let app = router(state, std::path::Path::new("/nonexistent"));
    let (_, body) = call(&app, "GET", "/api/fees", None).await;
    assert_eq!(body["fills"], 1);
    assert_eq!(body["simulated_builder_fees_usdc"], 0.521041);
}

fn app_on(auth: Arc<auth::Auth>) -> Router {
    router(
        AppState::new(
            APP_KEY.parse().unwrap(),
            Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
            crate::runtime::testing::spawn_runtime().0,
        )
        .with_auth(auth),
        std::path::Path::new("/nonexistent"),
    )
}

fn state_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pao-sessions-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// The server as it starts in production: its sessions' key in the database in `dir`, and
/// sign-outs kept in `dir`.
fn restarted(dir: &std::path::Path, clock: Arc<std::sync::atomic::AtomicU64>) -> Router {
    let key = crate::persist::Store::open(dir)
        .unwrap()
        .session_key(auth::random_bytes)
        .unwrap();
    app_on(Arc::new(keyed_in(dir, clock, key)))
}

fn keyed_in(
    dir: &std::path::Path,
    clock: Arc<std::sync::atomic::AtomicU64>,
    key: [u8; 32],
) -> auth::Auth {
    auth_keyed(
        clock,
        Arc::new(Mutex::new(owner().pubkey())),
        Arc::default(),
    )
    .keep_in(dir, key)
    .unwrap()
}

/// A restart signs nobody out: the key is kept, 0600, and the new server accepts the cookie.
#[tokio::test]
async fn a_session_survives_a_restart() {
    let dir = state_dir("restart");
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let token = signed_in(&restarted(&dir, clock.clone())).await;
    let after = restarted(&dir, clock.clone());
    let (status, body) = arm_as(&after, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !dir.join("session.key").exists(),
        "the key lives in the database"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.join("ratchet.db"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // A server with a key of its own doesn't.
    let (status, _) = arm_as(&restarted(&state_dir("other"), clock), &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Signing out holds across a restart, for every token the session was slid to.
#[tokio::test]
async fn a_sign_out_survives_a_restart() {
    let dir = state_dir("signout");
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let app = restarted(&dir, clock.clone());
    let token = signed_in(&app).await;
    let (status, _) = call_with(
        &app,
        "DELETE",
        "/api/auth/session",
        None,
        &[("cookie", &with_cookie(&token))],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = arm_as(&restarted(&dir, clock), &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "you signed out: sign in again");
}

/// Seven days, sliding: a session in use is signed again with a fresh expiry; one left
/// alone for seven days ends.
#[tokio::test]
async fn a_session_slides_for_seven_days_of_use() {
    let dir = state_dir("slide");
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let app = restarted(&dir, clock.clone());
    let mut token = signed_in(&app).await;
    let day = 24 * 60 * 60_000;
    // Six days at a time, three times: eighteen days signed in.
    for _ in 0..3 {
        clock.fetch_add(6 * day, std::sync::atomic::Ordering::SeqCst);
        let (status, headers, body) = call_full(
            &app,
            "GET",
            "/api/auth/session",
            None,
            &[("cookie", &with_cookie(&token))],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let set = headers["set-cookie"].to_str().unwrap();
        assert!(
            set.ends_with("; Path=/; Max-Age=604800; HttpOnly; Secure; SameSite=Strict"),
            "{set}"
        );
        token = set
            .strip_prefix("ratchet_session=")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
    }
    let (status, _) = arm_as(&app, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::OK);
    clock.fetch_add(7 * day, std::sync::atomic::Ordering::SeqCst);
    let (status, body) = arm_as(&app, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "your sign-in expired: sign in again");
}

/// However much it slides, a session ends thirty days after its sign-in.
#[tokio::test]
async fn a_session_ends_thirty_days_after_sign_in() {
    let dir = state_dir("cap");
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let app = restarted(&dir, clock.clone());
    let mut token = signed_in(&app).await;
    let day = 24 * 60 * 60_000;
    for _ in 0..4 {
        clock.fetch_add(6 * day, std::sync::atomic::Ordering::SeqCst);
        let (_, headers, _) = call_full(
            &app,
            "GET",
            "/api/auth/session",
            None,
            &[("cookie", &with_cookie(&token))],
        )
        .await;
        token = headers["set-cookie"]
            .to_str()
            .unwrap()
            .strip_prefix("ratchet_session=")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
    }
    let (status, _) = arm_as(&app, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::OK);
    clock.fetch_add(6 * day, std::sync::atomic::Ordering::SeqCst);
    let (status, _) = arm_as(&app, &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A restart voids sign-ins in progress: a signed challenge from before can't be used after.
#[tokio::test]
async fn a_restart_voids_a_challenge_from_before() {
    let dir = state_dir("challenge");
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let (_, c) = challenge(
        &restarted(&dir, clock.clone()),
        &owner().pubkey().to_string(),
    )
    .await;
    let (status, body, _) = sign_in(&restarted(&dir, clock), &owner(), &c).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

/// A sign-out list that can't be read stops the server from starting.
#[test]
fn an_unreadable_sign_out_list_fails_closed() {
    let dir = state_dir("unreadable");
    std::fs::create_dir_all(dir.join("signed-out")).unwrap();
    let auth = Arc::try_unwrap(auth_with(
        Arc::new(0u64.into()),
        Arc::new(Mutex::new(owner().pubkey())),
        Arc::default(),
    ))
    .ok()
    .unwrap();
    assert!(auth.keep_in(&dir, [0; 32]).is_err());
}

/// The key an earlier version kept in `session.key` is imported into the database once:
/// its sessions survive the upgrade, and the file is no longer needed.
#[tokio::test]
async fn a_session_key_kept_in_a_file_is_imported_once() {
    let dir = state_dir("import");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("session.key"), "5a".repeat(32)).unwrap();
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_800_000_000_000));
    let old = app_on(Arc::new(keyed_in(
        &state_dir("import-old"),
        clock.clone(),
        [0x5a; 32],
    )));
    let token = signed_in(&old).await;
    let (status, body) = arm_as(&restarted(&dir, clock.clone()), &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    std::fs::remove_file(dir.join("session.key")).unwrap();
    let (status, body) = arm_as(&restarted(&dir, clock), &with_cookie(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The owner's page settings live on the server, owner-only, and outlive a restart.
#[tokio::test]
async fn page_settings_are_the_owners_and_kept_on_the_server() {
    let dir = state_dir("prefs");
    let app_in = |dir: &std::path::Path| {
        router(
            AppState::new(
                APP_KEY.parse().unwrap(),
                Access::new([127, 0, 0, 1].into(), 8400, &[PUBLIC.into()]),
                crate::runtime::testing::spawn_runtime().0,
            )
            .with_auth(test_auth())
            .with_prefs_dir(dir.to_path_buf()),
            std::path::Path::new("/nonexistent"),
        )
    };
    let app = app_in(&dir);
    let uri = format!("/api/trader/{TRADER}/prefs");
    let (status, body) = call(&app, "GET", &uri, None).await;
    assert_eq!((status, body), (StatusCode::OK, json!({})));
    let prefs = json!({ "dismissed": ["ord-1"], "price_alerts": [{ "symbol": "SOL", "op": "above", "price": 61.0 }], "notify": "1", "alert_token": "t0k" });
    let (status, _) = call(&app, "PUT", &uri, Some(prefs.clone())).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = call(&app_in(&dir), "GET", &uri, None).await;
    assert_eq!(body, prefs);
    let (status, _) = call_with(&app, "GET", &uri, None, &[NO_SESSION]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call_with(&app, "PUT", &uri, Some(json!({})), &[NO_SESSION]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&app, "PUT", &uri, Some(json!({ "x": "y".repeat(13_000) }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, "PUT", &uri, Some(json!([1]))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// An owner whose own sign-in fails the chain check is told why, never handed an empty list
/// that reads as "no orders"; someone without a sign-in still sees none.
#[tokio::test]
async fn the_owners_failed_check_is_an_error_not_an_empty_order_list() {
    let auth = Arc::new(auth::Auth::new(
        Arc::new(|_| Box::pin(async { Err(anyhow::anyhow!("rpc timed out")) })),
        Arc::new(|_| Box::pin(async { Ok(vec![]) })),
        Arc::new(|| 1_800_000_000_000),
    ));
    auth.insert_session(SESSION, owner().pubkey(), ORIGIN, &[TRADER]);
    let app = app_on(auth);
    let uri = format!("/api/orders?trader={TRADER}");
    let (status, body) = call(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.to_string().contains("rpc timed out"), "{body}");
    let (status, body) = call_with(&app, "GET", &uri, None, &[NO_SESSION]).await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let (status, body) = call(&app, "GET", &format!("/api/orders?trader={UNREAD}"), None).await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
}
