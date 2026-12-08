//! A stand-in for Privy's wallet API, in process, for tests and for running the app without
//! credentials (`pao privy fake`). It answers the four calls [`super::Client`] makes, with the
//! same paths and shapes, keeps real ed25519 keys, and enforces the policies it is given the
//! way Privy documents them: deny by default, and a transaction is signed only when every
//! instruction matches an ALLOW rule's conditions. It never touches a chain.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer as _;

use crate::register::decode;

#[derive(Default)]
struct Inner {
    policies: BTreeMap<String, Value>,
    wallets: BTreeMap<String, (Keypair, Vec<String>)>,
    idempotency: BTreeMap<String, String>,
    next: u64,
}

#[derive(Clone)]
pub struct Fake {
    inner: Arc<Mutex<Inner>>,
    app_id: String,
    app_secret: String,
}

impl Fake {
    pub fn new(app_id: &str, app_secret: &str) -> Self {
        Self {
            inner: Arc::default(),
            app_id: app_id.into(),
            app_secret: app_secret.into(),
        }
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/v1/policies", post(create_policy))
            .route("/v1/wallets", post(create_wallet))
            .route("/v1/wallets/{id}", get(get_wallet).patch(update_wallet))
            .route("/v1/wallets/{id}/rpc", post(rpc))
            .with_state(self.clone())
    }

    /// Serves on 127.0.0.1 at an ephemeral port; returns the base URL.
    pub async fn spawn(&self) -> anyhow::Result<String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = self.router();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(url)
    }

    pub fn wallet_count(&self) -> usize {
        self.inner.lock().unwrap().wallets.len()
    }

    fn authorized(&self, headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
        let want = format!(
            "Basic {}",
            B64.encode(format!("{}:{}", self.app_id, self.app_secret))
        );
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
        let app = headers.get("privy-app-id").and_then(|v| v.to_str().ok());
        if auth == Some(want.as_str()) && app == Some(self.app_id.as_str()) {
            Ok(())
        } else {
            Err(err(
                StatusCode::UNAUTHORIZED,
                "Invalid app ID or app secret.",
            ))
        }
    }
}

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message})))
}

fn wallet_json(id: &str, kp: &Keypair, policy_ids: &[String]) -> Value {
    json!({
        "id": id,
        "address": kp.pubkey().to_string(),
        "chain_type": "solana",
        "policy_ids": policy_ids,
        "owner_id": null,
        "additional_signers": [],
    })
}

async fn create_policy(
    State(f): State<Fake>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Reply {
    f.authorized(&headers)?;
    if body["chain_type"] != "solana" || !body["rules"].is_array() {
        return Err(err(StatusCode::BAD_REQUEST, "invalid policy"));
    }
    let mut inner = f.inner.lock().unwrap();
    inner.next += 1;
    let id = format!("fake-policy-{}", inner.next);
    let mut stored = body.clone();
    stored["id"] = json!(id);
    inner.policies.insert(id.clone(), stored.clone());
    Ok(Json(stored))
}

async fn create_wallet(
    State(f): State<Fake>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Reply {
    f.authorized(&headers)?;
    if body["chain_type"] != "solana" {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "chain_type must be solana here",
        ));
    }
    let policy_ids: Vec<String> = serde_json::from_value(body["policy_ids"].clone())
        .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid policy_ids"))?;
    let mut inner = f.inner.lock().unwrap();
    if let Some(p) = policy_ids.iter().find(|p| !inner.policies.contains_key(*p)) {
        return Err(err(StatusCode::NOT_FOUND, &format!("policy {p} not found")));
    }
    let key = headers
        .get("privy-idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if let Some(id) = key.as_ref().and_then(|k| inner.idempotency.get(k)) {
        let (kp, p) = &inner.wallets[id];
        return Ok(Json(wallet_json(id, kp, p)));
    }
    inner.next += 1;
    let id = format!("fake-wallet-{}", inner.next);
    let kp = Keypair::new();
    let out = wallet_json(&id, &kp, &policy_ids);
    inner.wallets.insert(id.clone(), (kp, policy_ids));
    if let Some(k) = key {
        inner.idempotency.insert(k, id);
    }
    Ok(Json(out))
}

async fn get_wallet(State(f): State<Fake>, headers: HeaderMap, Path(id): Path<String>) -> Reply {
    f.authorized(&headers)?;
    let inner = f.inner.lock().unwrap();
    let (kp, p) = inner
        .wallets
        .get(&id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "wallet not found"))?;
    Ok(Json(wallet_json(&id, kp, p)))
}

async fn update_wallet(
    State(f): State<Fake>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Reply {
    f.authorized(&headers)?;
    let policy_ids: Vec<String> = serde_json::from_value(body["policy_ids"].clone())
        .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid policy_ids"))?;
    let mut inner = f.inner.lock().unwrap();
    if let Some(p) = policy_ids.iter().find(|p| !inner.policies.contains_key(*p)) {
        return Err(err(StatusCode::NOT_FOUND, &format!("policy {p} not found")));
    }
    let (kp, p) = inner
        .wallets
        .get_mut(&id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "wallet not found"))?;
    *p = policy_ids;
    Ok(Json(wallet_json(&id, kp, p)))
}

async fn rpc(
    State(f): State<Fake>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Reply {
    f.authorized(&headers)?;
    if body["method"] != "signTransaction" {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "this fake answers signTransaction only",
        ));
    }
    let tx = body["params"]["transaction"]
        .as_str()
        .and_then(|t| B64.decode(t).ok())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "params.transaction: base64"))?;
    let inner = f.inner.lock().unwrap();
    let (kp, policy_ids) = inner
        .wallets
        .get(&id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "wallet not found"))?;
    let policies: Vec<&Value> = policy_ids
        .iter()
        .filter_map(|p| inner.policies.get(p))
        .collect();
    if let Err(why) = evaluate(&policies, &tx) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            &format!("Policy violation: {why}"),
        ));
    }
    let signed = sign(kp, &tx).map_err(|e| err(StatusCode::BAD_REQUEST, &e))?;
    Ok(Json(json!({
        "method": "signTransaction",
        "data": {"signed_transaction": B64.encode(signed), "encoding": "base64"},
    })))
}

/// Deny by default: every instruction must satisfy all conditions of some ALLOW rule for
/// `signTransaction`, and no DENY rule may match.
fn evaluate(policies: &[&Value], tx: &[u8]) -> Result<(), String> {
    if policies.is_empty() {
        return Ok(());
    }
    let d = decode(tx).map_err(|e| format!("undecodable transaction: {e}"))?;
    let rules: Vec<&Value> = policies
        .iter()
        .flat_map(|p| p["rules"].as_array().into_iter().flatten())
        .filter(|r| r["method"] == "signTransaction" || r["method"] == "*")
        .collect();
    for (i, (program, data)) in d.instructions.iter().enumerate() {
        let matches = |r: &&&Value| {
            r["conditions"]
                .as_array()
                .is_some_and(|cs| cs.iter().all(|c| condition(c, program, data)))
        };
        if rules
            .iter()
            .filter(|r| r["action"] == "DENY")
            .any(|r| matches(&r))
        {
            return Err(format!("instruction {i} ({program}) matches a DENY rule"));
        }
        if !rules
            .iter()
            .filter(|r| r["action"] == "ALLOW")
            .any(|r| matches(&r))
        {
            return Err(format!(
                "instruction {i} ({program}) is not allowed by any rule"
            ));
        }
    }
    Ok(())
}

fn condition(c: &Value, program: &Pubkey, data: &[u8]) -> bool {
    let actual = match (c["field_source"].as_str(), c["field"].as_str()) {
        (Some("solana_program_instruction"), Some("programId")) => program.to_string(),
        (Some("solana_instruction_data"), Some("discriminator")) => {
            let Some(d) = data.get(..8) else { return false };
            // Privy matches only instructions its IDL declares and whose data decodes as
            // exactly the declared args (seen on Privy: a proxy with trailing bytes is refused).
            let declared = c["idl"]["instructions"].as_array().is_some_and(|ixs| {
                ixs.iter().any(|ix| {
                    let sizes: Option<Vec<usize>> = ix["args"].as_array().map(|a| {
                        a.iter()
                            .map(|arg| match arg["type"].as_str() {
                                Some("u8" | "bool") => 1,
                                _ => usize::MAX,
                            })
                            .collect()
                    });
                    serde_json::from_value::<Vec<u8>>(ix["discriminator"].clone())
                        .is_ok_and(|x| x == d)
                        && sizes.is_some_and(|s| {
                            s.iter().try_fold(0usize, |a, b| a.checked_add(*b))
                                == Some(data.len() - 8)
                        })
                })
            });
            if !declared {
                return false;
            }
            d.iter()
                .fold(String::from("0x"), |s, b| s + &format!("{b:02x}"))
        }
        _ => return false,
    };
    match c["operator"].as_str() {
        Some("eq") => c["value"] == actual.as_str(),
        Some("in") => c["value"]
            .as_array()
            .is_some_and(|vs| vs.iter().any(|v| v == actual.as_str())),
        _ => false,
    }
}

/// Fills `kp`'s signature slot in a legacy transaction.
fn sign(kp: &Keypair, tx: &[u8]) -> Result<Vec<u8>, String> {
    let n = usize::from(*tx.first().ok_or("empty transaction")?);
    let message = tx.get(1 + 64 * n..).ok_or("truncated transaction")?;
    let required = usize::from(*message.first().ok_or("no message header")?);
    let keys_at = 3 + 1; // header, then a one-byte key count
    let me = kp.pubkey();
    let slot = (0..required.min(n))
        .find(|i| {
            message
                .get(keys_at + 32 * i..keys_at + 32 * (i + 1))
                .is_some_and(|k| k == me.as_ref())
        })
        .ok_or("the wallet is not a signer of this transaction")?;
    let sig = kp.sign_message(message);
    let mut out = tx.to_vec();
    out[1 + 64 * slot..1 + 64 * (slot + 1)].copy_from_slice(sig.as_ref());
    Ok(out)
}
