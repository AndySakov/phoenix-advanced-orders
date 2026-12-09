use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

/// A server that takes each request and never answers.
pub(crate) async fn silent() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            open.push(s);
        }
    });
    url
}

/// A server that answers 200 with the start of `body`, then hangs up.
pub(crate) async fn cut_off(body: &'static str) -> String {
    answering(200, body, false).await
}

/// A server that answers `status` with `body`, or only its start unless `whole`.
async fn answering(status: u16, body: &'static str, whole: bool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            let sent = if whole { body.len() } else { body.len() / 2 };
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(&body.as_bytes()[..sent]).await;
            let _ = s.shutdown().await;
        }
    });
    url
}

/// An RPC that takes the request and never answers fails after the timeout as the network's
/// failure, instead of holding the send forever.
#[tokio::test]
async fn an_rpc_that_does_not_answer_in_time_is_the_networks_fault() {
    let rpc = SolanaRpc::with_timeout(silent().await, Duration::from_millis(200));
    let e = tokio::time::timeout(Duration::from_secs(5), rpc.call("getSlot", json!([])))
        .await
        .expect("the call should time out by itself")
        .unwrap_err();
    assert!(transient(&e), "{e:#}");
}

/// An answer cut off before its end is the network's failure.
#[tokio::test]
async fn a_cut_off_answer_is_the_networks_fault() {
    let rpc = SolanaRpc::new(cut_off(r#"{"jsonrpc":"2.0","id":1,"result":{"value":42}}"#).await);
    let e = rpc.call("getSlot", json!([])).await.unwrap_err();
    assert!(transient(&e), "{e:#}");
}

/// A JSON-RPC error that says the node can't serve the call now (behind, a slot it doesn't
/// have yet, its own internal error, a rate limit) is the network's; one that says the call
/// is wrong is not. A body that isn't JSON is the network's too.
#[test]
fn a_node_that_is_behind_is_the_networks_fault_and_a_bad_call_is_not() {
    let busy = [
        json!({"code": -32005, "message": "Node is behind by 42 slots"}),
        json!({"code": -32004, "message": "Block not available for slot 7"}),
        json!({"code": -32014, "message": "Block status not yet available"}),
        json!({"code": -32016, "message": "Minimum context slot has not been reached"}),
        json!({"code": -32603, "message": "Internal error"}),
        json!({"code": 429, "message": "Too many requests"}),
    ];
    for error in busy {
        let text = json!({"jsonrpc": "2.0", "id": 1, "error": error}).to_string();
        let e = answer("getAccountInfo", &text).unwrap_err();
        assert!(transient(&e), "{e:#}");
    }
    for error in [
        json!({"code": -32602, "message": "Invalid params"}),
        json!({"code": -32002, "message": "Transaction simulation failed"}),
        json!({"message": "no code"}),
    ] {
        let text = json!({"jsonrpc": "2.0", "id": 1, "error": error}).to_string();
        let e = answer("getAccountInfo", &text).unwrap_err();
        assert!(!transient(&e), "{e:#}");
    }
    assert!(transient(
        &answer("getAccountInfo", r#"{"jsonrpc":"2.0","result":{"val"#).unwrap_err()
    ));
    assert_eq!(
        answer("getSlot", r#"{"jsonrpc":"2.0","id":1,"result":7}"#).unwrap(),
        json!(7)
    );
}

/// A 4xx is the call's fault, not the network's; its JSON-RPC error, if it has one, is kept
/// and classified like any other.
#[tokio::test]
async fn a_refusal_is_not_the_networks_fault_unless_its_error_says_so() {
    let e = SolanaRpc::new(answering(403, "forbidden", true).await)
        .call("getSlot", json!([]))
        .await
        .unwrap_err();
    assert_eq!(format!("{e:#}"), "403 from the RPC");
    assert!(!transient(&e));
    let bad = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"Invalid params"}}"#;
    let e = SolanaRpc::new(answering(400, bad, true).await)
        .call("getSlot", json!([]))
        .await
        .unwrap_err();
    assert_eq!(
        format!("{e:#}"),
        r#"rpc getSlot error: {"code":-32602,"message":"Invalid params"}"#
    );
    assert!(!transient(&e));
    let behind = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32005,"message":"Node is behind"}}"#;
    let e = SolanaRpc::new(answering(400, behind, true).await)
        .call("getSlot", json!([]))
        .await
        .unwrap_err();
    assert!(transient(&e), "{e:#}");
}
