//! A minimal Solana JSON-RPC client over public RPC: read-only calls and `simulateTransaction`.
//! [`SolanaRpc::call`] refuses `sendTransaction`: live mode sends through `landing`, only
//! when [`crate::live::Gate::send`] allows it.

use std::time::Duration;

use serde_json::{Value, json};

pub const PUBLIC_RPC: &str = "https://api.mainnet-beta.solana.com";

/// A service couldn't be reached, or answered that it is overloaded or failing (429, 5xx):
/// the network's doing, so the same request may pass later.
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

pub struct SolanaRpc {
    http: reqwest::Client,
    url: String,
}

impl SolanaRpc {
    pub fn from_env() -> Self {
        Self::new(std::env::var("RPC").unwrap_or_else(|_| PUBLIC_RPC.into()))
    }

    pub fn new(url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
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
            match self.http.post(&self.url).json(&body).send().await {
                // Errors leave the URL out: `RPC` may carry an API key.
                Ok(r) if r.status().as_u16() == 429 => {
                    last = Unreachable("429 from the RPC".into()).into();
                }
                Ok(r) if r.status().is_server_error() => {
                    return Err(Unreachable(format!("{} from the RPC", r.status().as_u16())).into());
                }
                Ok(r) => {
                    let v: Value = r.json().await.map_err(reqwest::Error::without_url)?;
                    if let Some(e) = v.get("error") {
                        anyhow::bail!("rpc {method} error: {e}");
                    }
                    return Ok(v["result"].clone());
                }
                Err(e) => last = Unreachable(e.without_url().to_string()).into(),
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
