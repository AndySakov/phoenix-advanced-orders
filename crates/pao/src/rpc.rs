//! A minimal Solana JSON-RPC client over public RPC: read-only calls and `simulateTransaction`.
//! [`SolanaRpc::call`] refuses `sendTransaction`: live mode sends through `landing`, only
//! when [`crate::live::Gate::send`] allows it.

use std::time::Duration;

use serde_json::{Value, json};

pub const PUBLIC_RPC: &str = "https://api.mainnet-beta.solana.com";

/// How long one HTTP request to the RPC or to Privy may take. One that takes longer is the
/// network's failure ([`Unreachable`]).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// JSON-RPC error codes that say the node can't serve the call now, not that the call is
/// wrong: a block or slot it doesn't have yet (-32004, -32014, -32016), a node that is behind
/// (-32005), long-term storage it can't reach (-32019), its own internal error (-32603) and
/// rate limits some providers send in the body (429, -32429).
const NODE_BUSY: &[i64] = &[-32004, -32005, -32014, -32016, -32019, -32603, 429, -32429];

/// A service couldn't be reached, or answered that it is overloaded or failing (429, 5xx, a
/// node that is behind, a cut-off answer): the network's doing, so the same request may pass
/// later.
#[derive(Debug)]
pub struct Unreachable(pub String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreachable {}

/// Whether `e` is, or was caused by, an [`Unreachable`] service.
pub fn transient(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Unreachable>())
}

/// An HTTP client whose every request gives up after `timeout`.
pub fn http(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .expect("an HTTP client with a timeout")
}

/// Why one JSON-RPC request failed.
pub(crate) enum Failed {
    /// A 429 or a transport error other than a timeout: worth asking again soon.
    Again(anyhow::Error),
    /// Anything else, transient or not.
    Stop(anyhow::Error),
}

/// One JSON-RPC request of `method` to `url`: its `result`, or why not. Errors leave the URL
/// out: `RPC` may carry an API key.
pub(crate) async fn post(
    http: &reqwest::Client,
    url: &str,
    method: &str,
    body: &Value,
) -> Result<Value, Failed> {
    let r = match http.post(url).json(body).send().await {
        Ok(r) => r,
        Err(e) => {
            // A timeout already waited [`REQUEST_TIMEOUT`]: asking again would hold the
            // caller for minutes.
            let timeout = e.is_timeout();
            let e = Unreachable(e.without_url().to_string()).into();
            return Err(if timeout {
                Failed::Stop(e)
            } else {
                Failed::Again(e)
            });
        }
    };
    let status = r.status().as_u16();
    if status == 429 {
        return Err(Failed::Again(Unreachable("429 from the RPC".into()).into()));
    }
    if r.status().is_server_error() {
        return Err(Failed::Stop(
            Unreachable(format!("{status} from the RPC")).into(),
        ));
    }
    let success = r.status().is_success();
    let text = r.text().await.map_err(|e| {
        Failed::Stop(
            Unreachable(format!(
                "the RPC's answer to {method} was cut off: {}",
                e.without_url()
            ))
            .into(),
        )
    })?;
    if !success {
        let error = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error").map(|e| rpc_error(method, e)));
        return Err(Failed::Stop(
            error.unwrap_or_else(|| anyhow::anyhow!("{status} from the RPC")),
        ));
    }
    answer(method, &text).map_err(Failed::Stop)
}

/// The `result` of a JSON-RPC answer to `method`. An answer that isn't JSON (cut off) or
/// whose error says the node can't serve it now is [`Unreachable`].
pub(crate) fn answer(method: &str, text: &str) -> anyhow::Result<Value> {
    let v: Value = serde_json::from_str(text).map_err(|e| {
        Unreachable(format!(
            "the RPC's answer to {method} was cut off or isn't JSON: {e}"
        ))
    })?;
    match v.get("error") {
        Some(e) => Err(rpc_error(method, e)),
        None => Ok(v["result"].clone()),
    }
}

/// A JSON-RPC error object as an error: [`Unreachable`] if it says the node can't serve the
/// call now.
fn rpc_error(method: &str, e: &Value) -> anyhow::Error {
    let why = format!("rpc {method} error: {e}");
    if e["code"].as_i64().is_some_and(|c| NODE_BUSY.contains(&c)) {
        Unreachable(why).into()
    } else {
        anyhow::anyhow!(why)
    }
}

pub struct SolanaRpc {
    http: reqwest::Client,
    url: String,
}

impl SolanaRpc {
    pub fn from_env() -> Self {
        Self::new(std::env::var("RPC").unwrap_or_else(|_| PUBLIC_RPC.into()))
    }

    pub fn new(url: impl Into<String>) -> Self {
        Self::with_timeout(url, REQUEST_TIMEOUT)
    }

    pub fn with_timeout(url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            http: http(timeout),
            url: url.into(),
        }
    }

    /// Calls `method`, retrying 429s and transport errors with backoff. Returns `result`, or
    /// the RPC error object as an `Err`.
    pub async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        assert_ne!(method, "sendTransaction", "shadow mode never sends");
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut last = anyhow::anyhow!("no attempt");
        for attempt in 0..8u64 {
            match post(&self.http, &self.url, method, &body).await {
                Ok(v) => return Ok(v),
                Err(Failed::Stop(e)) => return Err(e),
                Err(Failed::Again(e)) => last = e,
            }
            tokio::time::sleep(Duration::from_millis(1500 * (attempt + 1))).await;
        }
        Err(last)
    }

    /// The RPC endpoint. It may carry an API key: never log it.
    pub fn url(&self) -> &str {
        &self.url
    }
}

#[cfg(test)]
pub(crate) mod tests;
