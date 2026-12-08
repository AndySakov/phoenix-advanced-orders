//! A minimal Solana JSON-RPC client over public RPC: read-only calls and `simulateTransaction`.
//! [`SolanaRpc::call`] refuses `sendTransaction`: live mode sends through `landing`, only
//! when [`crate::live::Gate::send`] allows it.

use std::time::Duration;

use serde_json::{Value, json};

pub const PUBLIC_RPC: &str = "https://api.mainnet-beta.solana.com";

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
                    last = anyhow::anyhow!("429 from the RPC");
                }
                Ok(r) => {
                    let v: Value = r.json().await.map_err(reqwest::Error::without_url)?;
                    if let Some(e) = v.get("error") {
                        anyhow::bail!("rpc {method} error: {e}");
                    }
                    return Ok(v["result"].clone());
                }
                Err(e) => last = e.without_url().into(),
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
