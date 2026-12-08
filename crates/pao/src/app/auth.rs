//! Owner sign-in. Arming, cancelling and changing orders, and a trader's alerts, need a
//! session of that trader's owner wallet. Viewing stays open.
//!
//! 1. `POST /api/auth/challenge { owner, trader }`: the trader's on-chain owner must be
//!    `owner`. Returns a Sign In With Solana style message with a single-use nonce that
//!    expires in [`CHALLENGE_TTL_MS`].
//! 2. The wallet signs the message (`solana:signMessage`).
//! 3. `POST /api/auth/session { nonce, signature }`: the nonce is used up whatever happens;
//!    the signature must be the owner's over that exact message, and the owner is read from
//!    chain again. Returns a token good for [`SESSION_TTL_MS`] on that trader only.
//! 4. Requests that change something send the token in [`SESSION_HEADER`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use solana_pubkey::Pubkey;

use super::{ApiError, bad, pubkey};

pub const SESSION_HEADER: &str = "x-ratchet-session";
pub const CHALLENGE_TTL_MS: u64 = 5 * 60_000;
pub const SESSION_TTL_MS: u64 = 30 * 60_000;
/// Outstanding challenges and live sessions, each; past that, new ones are refused.
const MAX_PENDING: usize = 10_000;
/// Outstanding challenges for one owner and trader, from different clients.
const MAX_PER_TRADER: usize = 8;

/// Reads a trader account's owner wallet from chain; `None`: no such trader.
pub type OwnerOf =
    Arc<dyn Fn(Pubkey) -> BoxFuture<'static, anyhow::Result<Option<Pubkey>>> + Send + Sync>;
/// Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

struct Challenge {
    owner: Pubkey,
    trader: Pubkey,
    /// Who asked: a new challenge replaces only the same client's.
    client: String,
    message: String,
    expires_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub owner: Pubkey,
    pub trader: Pubkey,
    pub expires_ms: u64,
}

pub struct Auth {
    owner_of: OwnerOf,
    clock: Clock,
    challenges: Mutex<HashMap<String, Challenge>>,
    sessions: Mutex<HashMap<String, Session>>,
}

impl Auth {
    pub fn new(owner_of: OwnerOf, clock: Clock) -> Self {
        Self {
            owner_of,
            clock,
            challenges: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    /// Owners read from mainnet, the wall clock.
    pub fn mainnet() -> Self {
        Self::new(
            Arc::new(|trader| {
                Box::pin(async move {
                    let metadata = crate::account::exchange_metadata()?;
                    let rpc = crate::rpc::SolanaRpc::from_env();
                    Ok(crate::account::read_trader(&rpc, metadata, trader, None)
                        .await?
                        .map(|v| v.owner))
                })
            }),
            Arc::new(now_ms),
        )
    }

    /// The session in `headers`, if it is live and for `trader`.
    pub(super) fn require(&self, headers: &HeaderMap, trader: &str) -> Result<Session, ApiError> {
        let token = headers
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                unauthorized("sign in with this trader's owner wallet to arm, cancel or change its orders and alerts")
            })?;
        let now = (self.clock)();
        let mut sessions = self.sessions.lock().expect("unpoisoned");
        let s = match sessions.get(token) {
            Some(s) if s.expires_ms > now => s.clone(),
            Some(_) => {
                sessions.remove(token);
                return Err(unauthorized("your sign-in expired: sign in again"));
            }
            None => return Err(unauthorized("your sign-in isn't valid: sign in again")),
        };
        if s.trader.to_string() != trader {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!(
                    "you signed in for trader {}, not {trader}: sign in for this one",
                    s.trader
                ),
            ));
        }
        Ok(s)
    }

    async fn owner_is(&self, owner: Pubkey, trader: Pubkey) -> Result<(), ApiError> {
        match (self.owner_of)(trader).await {
            Ok(Some(o)) if o == owner => Ok(()),
            Ok(Some(o)) => Err(ApiError(
                StatusCode::FORBIDDEN,
                format!("{owner} doesn't own trader {trader}; its owner {o} must sign"),
            )),
            Ok(None) => Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("no Phoenix trader account at {trader}"),
            )),
            Err(e) => Err(ApiError(
                StatusCode::BAD_GATEWAY,
                format!("couldn't read trader {trader}: {e:#}"),
            )),
        }
    }

    async fn challenge(
        &self,
        domain: &str,
        client: &str,
        owner: Pubkey,
        trader: Pubkey,
    ) -> Result<ChallengeView, ApiError> {
        self.owner_is(owner, trader).await?;
        let now = (self.clock)();
        let nonce = random_hex();
        let expires_ms = now + CHALLENGE_TTL_MS;
        let message = message(domain, owner, trader, &nonce, now, expires_ms);
        let mut challenges = self.challenges.lock().expect("unpoisoned");
        // A client's new challenge replaces its last for this trader; nobody else's is touched,
        // so another client can't void the nonce the owner's wallet is signing.
        challenges.retain(|_, c| {
            c.expires_ms > now && (c.owner, c.trader, c.client.as_str()) != (owner, trader, client)
        });
        if challenges
            .values()
            .filter(|c| (c.owner, c.trader) == (owner, trader))
            .count()
            >= MAX_PER_TRADER
        {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "too many sign-ins in progress for this trader: try again in a few minutes".into(),
            ));
        }
        if challenges.len() >= MAX_PENDING {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many sign-ins in progress: try again in a few minutes".into(),
            ));
        }
        challenges.insert(
            nonce.clone(),
            Challenge {
                owner,
                trader,
                client: client.to_string(),
                message: message.clone(),
                expires_ms,
            },
        );
        Ok(ChallengeView {
            nonce,
            message,
            expires_ms,
        })
    }

    async fn session(&self, nonce: &str, signature: &str) -> Result<SessionView, ApiError> {
        // Used up here, whatever follows: a nonce signs in at most once.
        let c = self
            .challenges
            .lock()
            .expect("unpoisoned")
            .remove(nonce)
            .ok_or_else(|| {
                unauthorized("this sign-in request is unknown or already used: start again")
            })?;
        if c.expires_ms <= (self.clock)() {
            return Err(unauthorized("this sign-in request expired: start again"));
        }
        let sig: [u8; 64] = bs58::decode(signature)
            .into_vec()
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| bad("signature must be 64 bytes, base58"))?;
        if !solana_transaction::Signature::from(sig).verify(c.owner.as_ref(), c.message.as_bytes())
        {
            return Err(unauthorized(format!(
                "the signature isn't {}'s over the sign-in message",
                c.owner
            )));
        }
        self.owner_is(c.owner, c.trader).await?;
        let now = (self.clock)();
        let token = random_hex();
        let s = Session {
            owner: c.owner,
            trader: c.trader,
            expires_ms: now + SESSION_TTL_MS,
        };
        let mut sessions = self.sessions.lock().expect("unpoisoned");
        sessions.retain(|_, s| s.expires_ms > now);
        if sessions.len() >= MAX_PENDING {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many sessions: try again in a few minutes".into(),
            ));
        }
        sessions.insert(token.clone(), s.clone());
        Ok(SessionView {
            token,
            owner: s.owner.to_string(),
            trader: s.trader.to_string(),
            expires_ms: s.expires_ms,
        })
    }

    fn sign_out(&self, headers: &HeaderMap) {
        if let Some(t) = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()) {
            self.sessions.lock().expect("unpoisoned").remove(t);
        }
    }
}

/// The text the owner signs.
pub fn message(
    domain: &str,
    owner: Pubkey,
    trader: Pubkey,
    nonce: &str,
    issued_ms: u64,
    expires_ms: u64,
) -> String {
    format!(
        "{domain} wants you to sign in with your Solana account:\n\
         {owner}\n\
         \n\
         Sign in to Ratchet to arm, cancel and change orders and alerts on Phoenix trader \
         account {trader}. This is not a transaction and costs nothing.\n\
         \n\
         URI: https://{domain}\n\
         Action: manage orders and alerts\n\
         Trader: {trader}\n\
         Nonce: {nonce}\n\
         Issued At: {}\n\
         Expiration Time: {}",
        iso(issued_ms),
        iso(expires_ms)
    )
}

fn iso(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// 32 random bytes, hex: a fresh keypair's secret seed, drawn from the OS RNG.
fn random_hex() -> String {
    solana_keypair::Keypair::new().secret_bytes()[..]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn unauthorized(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, msg.into())
}

#[derive(Deserialize)]
struct ChallengeRequest {
    owner: String,
    trader: String,
}

#[derive(Serialize)]
pub struct ChallengeView {
    pub nonce: String,
    pub message: String,
    pub expires_ms: u64,
}

#[derive(Deserialize)]
struct SessionRequest {
    nonce: String,
    signature: String,
}

#[derive(Serialize)]
pub struct SessionView {
    pub token: String,
    pub owner: String,
    pub trader: String,
    pub expires_ms: u64,
}

pub fn router<S: Clone + Send + Sync + 'static>(auth: Arc<Auth>) -> Router<S> {
    Router::new()
        .route("/api/auth/challenge", post(challenge))
        .route("/api/auth/session", post(session).delete(sign_out))
        .with_state(auth)
}

async fn challenge(
    State(auth): State<Arc<Auth>>,
    axum::Extension(client): axum::Extension<super::limit::Client>,
    headers: HeaderMap,
    Json(req): Json<ChallengeRequest>,
) -> Result<Json<ChallengeView>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    let trader = pubkey(&req.trader, "trader")?;
    // The host check already admitted this name: one of the names this server answers to.
    let domain = headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("ratchet-app.teminife.com");
    Ok(Json(
        auth.challenge(domain, &client.0, owner, trader).await?,
    ))
}

async fn session(
    State(auth): State<Arc<Auth>>,
    Json(req): Json<SessionRequest>,
) -> Result<Json<SessionView>, ApiError> {
    Ok(Json(auth.session(&req.nonce, &req.signature).await?))
}

async fn sign_out(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Json<serde_json::Value> {
    auth.sign_out(&headers);
    Json(serde_json::json!({ "signed_out": true }))
}

#[cfg(test)]
impl Auth {
    /// A live session for `trader` under `token`, without signing.
    pub fn insert_session(&self, token: &str, owner: Pubkey, trader: Pubkey) {
        self.sessions.lock().expect("unpoisoned").insert(
            token.into(),
            Session {
                owner,
                trader,
                expires_ms: u64::MAX,
            },
        );
    }
}
