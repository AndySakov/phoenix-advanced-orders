//! Owner sign-in. Arming, cancelling and changing orders, and a trader's alerts, need a
//! session of that trader's owner wallet. Viewing stays open.
//!
//! 1. `POST /api/auth/challenge { owner, trader }`: the trader's on-chain owner must be
//!    `owner`. Returns a Sign In With Solana style message whose nonce carries the time it
//!    was issued and a MAC under a key only this server holds, so nothing is stored for it:
//!    unsigned requests take up no memory and can't crowd out or void anyone's sign-in.
//! 2. The wallet signs the message (`solana:signMessage`).
//! 3. `POST /api/auth/session { owner, trader, nonce, signature }`: the MAC must check out
//!    for this host, owner and trader; the nonce must be under [`CHALLENGE_TTL_MS`] old and
//!    unused; the signature must be the owner's over the exact message; and the owner is read
//!    from chain again. Returns a token good for [`SESSION_TTL_MS`] on that trader only.
//! 4. Requests that change something send the token in [`SESSION_HEADER`].
//!
//! Memory grows only with valid owner signatures: used nonces (kept until they expire) and
//! sessions, each capped per trader, so only a trader's owner can fill that trader's share.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solana_pubkey::Pubkey;

use super::{ApiError, bad, pubkey};

pub const SESSION_HEADER: &str = "x-ratchet-session";
pub const CHALLENGE_TTL_MS: u64 = 5 * 60_000;
pub const SESSION_TTL_MS: u64 = 30 * 60_000;
/// Sign-ins (used nonces) one owner and trader may make per [`CHALLENGE_TTL_MS`].
const SIGN_INS_PER_TRADER: usize = 16;
/// Live sessions per owner and trader; a new one past this ends the oldest.
const SESSIONS_PER_TRADER: usize = 8;
/// Used nonces and live sessions in all, each: reached only by owners of thousands of
/// traders signing in at once.
const MAX_SIGNED: usize = 100_000;

/// Reads a trader account's owner wallet from chain; `None`: no such trader.
pub type OwnerOf =
    Arc<dyn Fn(Pubkey) -> BoxFuture<'static, anyhow::Result<Option<Pubkey>>> + Send + Sync>;
/// Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub owner: Pubkey,
    pub trader: Pubkey,
    pub expires_ms: u64,
}

pub struct Auth {
    owner_of: OwnerOf,
    clock: Clock,
    /// Keys the nonces' MACs; drawn at start, so a restart voids sign-ins in progress.
    key: [u8; 32],
    /// Nonces already signed in with, until they expire: owner, trader, expiry.
    used: Mutex<HashMap<String, (Pubkey, Pubkey, u64)>>,
    sessions: Mutex<HashMap<String, Session>>,
}

impl Auth {
    pub fn new(owner_of: OwnerOf, clock: Clock) -> Self {
        Self {
            owner_of,
            clock,
            key: random_bytes(),
            used: Mutex::default(),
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

    fn mac(
        &self,
        domain: &str,
        owner: Pubkey,
        trader: Pubkey,
        rand: &str,
        issued: u64,
    ) -> [u8; 32] {
        hmac(
            &self.key,
            format!("{domain}\n{owner}\n{trader}\n{rand}\n{issued}").as_bytes(),
        )
    }

    async fn challenge(
        &self,
        domain: &str,
        owner: Pubkey,
        trader: Pubkey,
    ) -> Result<ChallengeView, ApiError> {
        self.owner_is(owner, trader).await?;
        let issued = (self.clock)();
        let rand = hex(&random_bytes()[..16]);
        let nonce = format!(
            "{rand}.{issued}.{}",
            hex(&self.mac(domain, owner, trader, &rand, issued))
        );
        let expires_ms = issued + CHALLENGE_TTL_MS;
        Ok(ChallengeView {
            message: message(domain, owner, trader, &nonce, issued, expires_ms),
            owner: owner.to_string(),
            trader: trader.to_string(),
            nonce,
            expires_ms,
        })
    }

    async fn session(
        &self,
        domain: &str,
        owner: Pubkey,
        trader: Pubkey,
        nonce: &str,
        signature: &str,
    ) -> Result<SessionView, ApiError> {
        let not_ours =
            || unauthorized("this sign-in request isn't one this server issued: start again");
        let mut parts = nonce.split('.');
        let (Some(rand), Some(issued), Some(mac), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(not_ours());
        };
        let issued: u64 = issued.parse().map_err(|_| not_ours())?;
        if !same(
            hex(&self.mac(domain, owner, trader, rand, issued)).as_bytes(),
            mac.as_bytes(),
        ) {
            return Err(not_ours());
        }
        let expires_ms = issued + CHALLENGE_TTL_MS;
        if expires_ms <= (self.clock)() {
            return Err(unauthorized("this sign-in request expired: start again"));
        }
        let sig: [u8; 64] = bs58::decode(signature)
            .into_vec()
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| bad("signature must be 64 bytes, base58"))?;
        let message = message(domain, owner, trader, nonce, issued, expires_ms);
        if !solana_transaction::Signature::from(sig).verify(owner.as_ref(), message.as_bytes()) {
            return Err(unauthorized(format!(
                "the signature isn't {owner}'s over the sign-in message"
            )));
        }
        self.use_nonce(nonce, owner, trader, expires_ms)?;
        self.owner_is(owner, trader).await?;
        let now = (self.clock)();
        let token = hex(&random_bytes());
        let s = Session {
            owner,
            trader,
            expires_ms: now + SESSION_TTL_MS,
        };
        let mut sessions = self.sessions.lock().expect("unpoisoned");
        sessions.retain(|_, s| s.expires_ms > now);
        let mine: Vec<(String, u64)> = sessions
            .iter()
            .filter(|(_, x)| (x.owner, x.trader) == (owner, trader))
            .map(|(k, x)| (k.clone(), x.expires_ms))
            .collect();
        if mine.len() >= SESSIONS_PER_TRADER
            && let Some((oldest, _)) = mine.iter().min_by_key(|(_, e)| *e)
        {
            sessions.remove(oldest);
        }
        if sessions.len() >= MAX_SIGNED {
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

    /// Marks `nonce` used: a nonce signs in once. Only a valid owner signature gets here.
    fn use_nonce(
        &self,
        nonce: &str,
        owner: Pubkey,
        trader: Pubkey,
        expires_ms: u64,
    ) -> Result<(), ApiError> {
        let now = (self.clock)();
        let mut used = self.used.lock().expect("unpoisoned");
        used.retain(|_, (_, _, e)| *e > now);
        if used.contains_key(nonce) {
            return Err(unauthorized(
                "this sign-in request was already used: start again",
            ));
        }
        if used
            .values()
            .filter(|(o, t, _)| (*o, *t) == (owner, trader))
            .count()
            >= SIGN_INS_PER_TRADER
        {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "too many sign-ins for this trader in the last few minutes: wait a few minutes"
                    .into(),
            ));
        }
        if used.len() >= MAX_SIGNED {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many sign-ins right now: try again in a few minutes".into(),
            ));
        }
        used.insert(nonce.to_string(), (owner, trader, expires_ms));
        Ok(())
    }

    fn sign_out(&self, headers: &HeaderMap) {
        if let Some(t) = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()) {
            self.sessions.lock().expect("unpoisoned").remove(t);
        }
    }
}

fn hmac(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let (mut ipad, mut opad) = ([0x36u8; 64], [0x5cu8; 64]);
    for (i, k) in key.iter().enumerate() {
        ipad[i] ^= k;
        opad[i] ^= k;
    }
    let inner = Sha256::new()
        .chain_update(ipad)
        .chain_update(msg)
        .finalize();
    Sha256::new()
        .chain_update(opad)
        .chain_update(inner)
        .finalize()
        .into()
}

/// Equal, in time that doesn't depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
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

/// 32 random bytes: a fresh keypair's secret seed, drawn from the OS RNG.
fn random_bytes() -> [u8; 32] {
    solana_keypair::Keypair::new().secret_bytes()[..32]
        .try_into()
        .expect("32 bytes")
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
    pub owner: String,
    pub trader: String,
    pub nonce: String,
    pub message: String,
    pub expires_ms: u64,
}

#[derive(Deserialize)]
struct SessionRequest {
    owner: String,
    trader: String,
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

/// The host check already admitted this name: one of the names this server answers to.
fn domain(headers: &HeaderMap) -> &str {
    headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("ratchet-app.teminife.com")
}

async fn challenge(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(req): Json<ChallengeRequest>,
) -> Result<Json<ChallengeView>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    let trader = pubkey(&req.trader, "trader")?;
    Ok(Json(auth.challenge(domain(&headers), owner, trader).await?))
}

async fn session(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(req): Json<SessionRequest>,
) -> Result<Json<SessionView>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    let trader = pubkey(&req.trader, "trader")?;
    Ok(Json(
        auth.session(domain(&headers), owner, trader, &req.nonce, &req.signature)
            .await?,
    ))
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
