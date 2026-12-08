use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;

const TRADER: &str = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";
const APP_KEY: &str = "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8";

fn tick(symbol: &str, slot: u64, price: f64) -> MarkTick {
    MarkTick {
        symbol: symbol.into(),
        slot,
        slot_index: 0,
        mark_price: price,
    }
}

fn app() -> Router {
    let tape = vec![
        (1_000, tick("SOL", 10, 61.87)),
        (1_050, tick("SOL", 10, 61.87)),
        (1_100, tick("BTC", 10, 46_179.0)),
        (1_400, tick("SOL", 11, 61.80)),
    ];
    router(
        AppState::new(tape, APP_KEY.parse().unwrap()),
        std::path::Path::new("/nonexistent"),
    )
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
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
    assert!(!body["stubs"].as_array().unwrap().contains(&json!("fees")));
}

#[tokio::test]
async fn trader_view_has_the_contract_fields() {
    let (status, body) = call(&app(), "GET", &format!("/api/trader/{TRADER}"), None).await;
    assert_eq!(status, StatusCode::OK);
    for k in [
        "trader",
        "owner",
        "pda_index",
        "subaccount",
        "position_authority",
        "delegated_to_app",
        "swap_disabled",
        "collateral_usdc",
        "positions",
        "stops",
    ] {
        assert!(body.get(k).is_some(), "missing {k}");
    }
    assert_eq!(body["trader"], TRADER);
    let p = &body["positions"][0];
    assert_eq!(p["side"], "long");
    for k in [
        "symbol",
        "base_lots",
        "size",
        "mark",
        "entry_price",
        "unrealized_pnl_usdc",
    ] {
        assert!(p.get(k).is_some(), "position missing {k}");
    }
    for k in ["symbol", "conditional_id", "trigger_price", "kind"] {
        assert!(body["stops"][0].get(k).is_some(), "stop missing {k}");
    }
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
    assert_eq!(body["order_id"], "o1");

    let (_, list) = call(&app, "GET", &format!("/api/orders?trader={TRADER}"), None).await;
    let o = &list[0];
    assert_eq!(o["order_id"], "o1");
    assert_eq!(o["symbol"], "SOL");
    assert_eq!(o["kind"], "trailing");
    assert_eq!(
        o["params"],
        json!({ "trail_bps": 80, "min_step_ticks": 5, "min_interval_slots": 25, "backstop_slots": 20 })
    );
    assert_eq!(o["state"], "armed");

    let (status, o) = call(&app, "DELETE", "/api/orders/o1", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(o["state"], "cancelled");
    let (status, _) = call(&app, "DELETE", "/api/orders/o9", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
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
async fn cors_allows_gh_pages_and_localhost_only() {
    assert!(allowed_origin("https://andysakov.github.io"));
    assert!(allowed_origin("http://127.0.0.1:8400"));
    assert!(allowed_origin("http://localhost:5173"));
    assert!(!allowed_origin("http://127.0.0.1.evil.com:80"));
    assert!(!allowed_origin("https://evil.example"));
    let res = app()
        .oneshot(
            Request::builder()
                .uri("/api/health")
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
async fn the_tape_drops_repeated_marks_per_market() {
    let state = AppState::new(
        vec![
            (1_000, tick("SOL", 10, 61.87)),
            (1_010, tick("BTC", 10, 46_179.0)),
            (1_050, tick("SOL", 10, 61.87)),
            (1_060, tick("BTC", 10, 46_179.0)),
            (1_400, tick("SOL", 11, 61.80)),
        ],
        APP_KEY.parse().unwrap(),
    );
    let kept: Vec<(u64, &str)> = state
        .tape
        .iter()
        .map(|(ms, t)| (*ms, t.symbol.as_str()))
        .collect();
    assert_eq!(kept, vec![(1_000, "SOL"), (1_010, "BTC"), (1_400, "SOL")]);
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
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

fn snapshot() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/exchange/snapshot.json"
    ))
    .unwrap()
}

#[tokio::test]
async fn a_simulated_fill_lands_in_the_fees_ledger() {
    let state = AppState::new(Vec::new(), APP_KEY.parse().unwrap());
    let app = router(state.clone(), std::path::Path::new("/nonexistent"));
    let (_, empty) = call(&app, "GET", "/api/fees", None).await;
    assert_eq!(empty["fills"], 0);
    assert_eq!(empty["simulated_builder_fees_usdc"], 0.0);
    assert_eq!(empty["onboarded"], false);
    assert!(empty.get("estimate").is_none());

    let fill = Fill {
        lots: 1_811,
        avg_price: 57.56,
        quote_usdc: 1042.4116,
        phoenix_fee_usdc: 0.32836,
        builder_fee_usdc: 0.521041,
    };
    let sim = |order: &str, fill: Option<Fill>| Event::Sim {
        order_id: order.into(),
        ok: true,
        units: Some(1),
        error: None,
        fill,
        stop_after: None,
    };
    state.publish(Topic::Trader(TRADER.into()), sim("o1", Some(fill.clone())));
    state.publish(Topic::Trader(TRADER.into()), sim("o1", None));
    state.publish(Topic::Session("s1".into()), sim("o2", Some(fill)));

    let (status, body) = call(&app, "GET", "/api/fees", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["fills"], 2);
    assert_eq!(body["simulated_builder_fees_usdc"], 1.042082);
    assert_eq!(body["by_order"]["o1"]["fills"], 1);
    assert_eq!(body["entries"][0]["trader"], TRADER);
    assert_eq!(body["entries"][1]["trader"], "s1");
    assert_eq!(body["entries"][1]["fill"]["lots"], 1_811);
}

#[tokio::test]
async fn fees_estimate_at_the_listed_taker_fee() {
    let state = AppState::new(Vec::new(), APP_KEY.parse().unwrap());
    let state = AppState {
        taker_fees: Arc::new(crate::fees::taker_fee_rates(&snapshot()).unwrap()),
        ..state
    };
    let app = router(state, std::path::Path::new("/nonexistent"));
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
