//! A minimal Solana JSON-RPC client over public RPC: read-only calls and `simulateTransaction`.
//! There is deliberately no `sendTransaction`.

use std::time::Duration;

use serde_json::{Value, json};

pub const PUBLIC_RPC: &str = "https://api.mainnet-beta.solana.com";

pub struct SolanaRpc {
    http: reqwest::Client,
    url: String,
}

impl SolanaRpc {
    pub fn from_env() -> Self {
        Self {
            http: reqwest::Client::new(),
            url: std::env::var("RPC").unwrap_or_else(|_| PUBLIC_RPC.into()),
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
                Ok(r) if r.status().as_u16() == 429 => {
                    last = anyhow::anyhow!("429 from {}", self.url);
                }
                Ok(r) => {
                    let v: Value = r.json().await?;
                    if let Some(e) = v.get("error") {
                        anyhow::bail!("rpc {method} error: {e}");
                    }
                    return Ok(v["result"].clone());
                }
                Err(e) => last = e.into(),
            }
            tokio::time::sleep(Duration::from_millis(1500 * (attempt + 1))).await;
        }
        Err(last)
    }
}
