//! Owner sign-in. Arming, cancelling and changing a trader's orders and alerts, and watching
//! its orders, need a session of the wallet that owns the trader on chain now.
//!
//! 1. `POST /api/auth/challenge { owner }` returns a Sign In With Solana style message and an
//!    HMAC over it under a key only this server holds. Nothing is stored.
//! 2. The wallet signs the message (`solana:signMessage`).
//! 3. `POST /api/auth/session { message, mac, signature }`: the HMAC must check out, the
//!    message must be for this host and unexpired, its nonce unused, and the signature the
//!    owner's. Only then is the nonce recorded as used. The answer sets [`COOKIE`]: httpOnly,
//!    Secure, SameSite=Strict, good for [`SESSION_TTL_MS`], bound to the owner wallet and to
//!    the Origin that signed in.
//!    The wallet's trader accounts are read from chain at this point: a wallet that owns none
//!    gets no session, and the session covers only those traders.
//! 4. A request that needs the owner carries the cookie from that same Origin, the trader
//!    must be one of the session's, and its on-chain owner (read at most [`OWNER_TTL_MS`]
//!    ago) must still be the session's wallet, so an owner change ends access within that
//!    time. Nothing else is looked up for a signed-in wallet.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solana_pubkey::Pubkey;

use super::{ApiError, bad, pubkey};

pub const COOKIE: &str = "ratchet_session";
pub const CHALLENGE_TTL_MS: u64 = 5 * 60_000;
pub const SESSION_TTL_MS: u64 = 30 * 60_000;
/// How long a trader's on-chain owner, once read, is trusted.
pub const OWNER_TTL_MS: u64 = 30_000;

/// Reads a trader account's owner wallet from chain; `None`: no such trader.
pub type OwnerOf =
    Arc<dyn Fn(Pubkey) -> BoxFuture<'static, anyhow::Result<Option<Pubkey>>> + Send + Sync>;
/// Reads the trader accounts a wallet owns from chain.
pub type TradersOf =
    Arc<dyn Fn(Pubkey) -> BoxFuture<'static, anyhow::Result<Vec<Pubkey>>> + Send + Sync>;
/// Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub owner: Pubkey,
    /// The page origin that signed in; requests from any other are refused.
    pub origin: String,
    pub expires_ms: u64,
    /// The traders the wallet owned at sign-in: the only ones the session reaches.
    pub traders: BTreeSet<Pubkey>,
}

pub struct Auth {
    owner_of: OwnerOf,
    traders_of: TradersOf,
    clock: Clock,
    /// Keys the challenges' HMACs: drawn at start, or kept in the database.
    key: [u8; 32],
    /// When this server started (Unix ms). Used nonces are kept in memory only, so a challenge
    /// issued before this is refused: it could have been used already.
    started_ms: u64,
    /// Nonces signed in with, until they expire.
    used: Mutex<HashMap<String, u64>>,
    sessions: Mutex<HashMap<String, Session>>,
    /// Traders' owners as last read, and when.
    owners: Mutex<HashMap<Pubkey, (Option<Pubkey>, u64)>>,
}

impl Auth {
    pub fn new(owner_of: OwnerOf, traders_of: TradersOf, clock: Clock) -> Self {
        let started_ms = clock();
        Self {
            owner_of,
            traders_of,
            clock,
            key: random_bytes(),
            started_ms,
            used: Mutex::default(),
            sessions: Mutex::default(),
            owners: Mutex::default(),
        }
    }

    /// Signs sign-in challenges with `key` instead of one drawn at start.
    pub fn with_key(mut self, key: [u8; 32]) -> Self {
        self.key = key;
        self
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
            Arc::new(|owner| {
                Box::pin(async move {
                    let metadata = crate::account::exchange_metadata()?;
                    let rpc = crate::rpc::SolanaRpc::from_env();
                    Ok(crate::account::read_wallet(&rpc, metadata, owner, None)
                        .await?
                        .into_iter()
                        .map(|v| v.trader)
                        .collect())
                })
            }),
            Arc::new(now_ms),
        )
    }

    /// The live session in `headers`' cookie, sent from the origin that signed in.
    fn session_of(&self, headers: &HeaderMap) -> Result<Session, ApiError> {
        let token = cookie(headers).ok_or_else(|| {
            unauthorized(
                "sign in with this trader's owner wallet to arm, cancel or change its orders and alerts",
            )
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
        if !same_origin(headers, &s.origin) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!(
                    "this sign-in was made on {}, not on this page: sign in again here",
                    s.origin
                ),
            ));
        }
        Ok(s)
    }

    /// The session in `headers`, if its wallet owns `trader` on chain now.
    pub(super) async fn require(
        &self,
        headers: &HeaderMap,
        trader: &str,
    ) -> Result<Session, ApiError> {
        let s = self.session_of(headers)?;
        let trader = pubkey(trader, "trader")?;
        // No chain read for a trader the wallet didn't own at sign-in.
        if !s.traders.contains(&trader) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!(
                    "{} didn't own trader {trader} when it signed in: if it does now, sign in again",
                    s.owner
                ),
            ));
        }
        match self.owner_now(trader).await {
            Ok(Some(o)) if o == s.owner => Ok(s),
            Ok(Some(o)) => Err(ApiError(
                StatusCode::FORBIDDEN,
                format!(
                    "{} doesn't own trader {trader}; its owner {o} must sign in",
                    s.owner
                ),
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

    /// Whether `headers` carry the session of `trader`'s owner.
    pub(super) async fn is_owner(&self, headers: &HeaderMap, trader: &str) -> bool {
        self.require(headers, trader).await.is_ok()
    }

    pub(super) async fn owner_now(&self, trader: Pubkey) -> anyhow::Result<Option<Pubkey>> {
        let now = (self.clock)();
        if let Some((o, at)) = self.owners.lock().expect("unpoisoned").get(&trader)
            && now.saturating_sub(*at) < OWNER_TTL_MS
        {
            return Ok(*o);
        }
        let o = (self.owner_of)(trader).await?;
        let mut owners = self.owners.lock().expect("unpoisoned");
        owners.retain(|_, (_, at)| now.saturating_sub(*at) < OWNER_TTL_MS);
        owners.insert(trader, (o, now));
        Ok(o)
    }

    fn mac(&self, message: &str) -> String {
        hex(&hmac(&self.key, message.as_bytes()))
    }

    fn challenge(&self, domain: &str, owner: Pubkey) -> ChallengeView {
        let issued = (self.clock)();
        let expires_ms = issued + CHALLENGE_TTL_MS;
        let nonce = hex(&random_bytes()[..16]);
        let message = message(domain, owner, &nonce, issued, expires_ms);
        ChallengeView {
            mac: self.mac(&message),
            owner: owner.to_string(),
            message,
            expires_ms,
        }
    }

    async fn session(
        &self,
        domain: &str,
        origin: Option<&str>,
        message: &str,
        mac: &str,
        signature: &str,
    ) -> Result<(String, Session), ApiError> {
        let origin = origin.ok_or_else(|| {
            ApiError(
                StatusCode::FORBIDDEN,
                "sign in from the Ratchet app: this request has no Origin".into(),
            )
        })?;
        if !same(self.mac(message).as_bytes(), mac.as_bytes()) {
            return Err(unauthorized(
                "this sign-in request isn't one this server issued: start again",
            ));
        }
        let fields = Fields::parse(message).ok_or_else(|| bad("unreadable sign-in message"))?;
        if fields.domain != domain {
            return Err(unauthorized(format!(
                "this sign-in request was for {}, not {domain}: start again",
                fields.domain
            )));
        }
        let now = (self.clock)();
        if fields.expires_ms <= now {
            return Err(unauthorized("this sign-in request expired: start again"));
        }
        if fields.issued_ms < self.started_ms {
            return Err(unauthorized(
                "this sign-in request was issued before the server restarted: start again",
            ));
        }
        let sig: [u8; 64] = bs58::decode(signature)
            .into_vec()
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| bad("signature must be 64 bytes, base58"))?;
        if !solana_transaction::Signature::from(sig)
            .verify(fields.owner.as_ref(), message.as_bytes())
        {
            return Err(unauthorized(format!(
                "the signature isn't {}'s over the sign-in message",
                fields.owner
            )));
        }
        {
            let mut used = self.used.lock().expect("unpoisoned");
            used.retain(|_, e| *e > now);
            if used.contains_key(&fields.nonce) {
                return Err(unauthorized(
                    "this sign-in request was already used: start again",
                ));
            }
            used.insert(fields.nonce, fields.expires_ms);
        }
        let traders: BTreeSet<Pubkey> = (self.traders_of)(fields.owner)
            .await
            .map_err(|e| {
                ApiError(
                    StatusCode::BAD_GATEWAY,
                    format!("couldn't read {}'s trader accounts: {e:#}", fields.owner),
                )
            })?
            .into_iter()
            .collect();
        if traders.is_empty() {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!(
                    "{} owns no Phoenix trader account: open one at Phoenix, then sign in",
                    fields.owner
                ),
            ));
        }
        let token = hex(&random_bytes());
        let s = Session {
            owner: fields.owner,
            origin: origin.to_string(),
            expires_ms: now + SESSION_TTL_MS,
            traders,
        };
        let mut sessions = self.sessions.lock().expect("unpoisoned");
        sessions.retain(|_, s| s.expires_ms > now);
        sessions.insert(token.clone(), s.clone());
        Ok((token, s))
    }

    fn sign_out(&self, headers: &HeaderMap) {
        if let Some(t) = cookie(headers) {
            self.sessions.lock().expect("unpoisoned").remove(t);
        }
    }
}

/// What the server reads back from a message it issued (its HMAC already checked).
struct Fields {
    domain: String,
    owner: Pubkey,
    nonce: String,
    issued_ms: u64,
    expires_ms: u64,
}

impl Fields {
    fn parse(message: &str) -> Option<Self> {
        let mut lines = message.lines();
        let domain = lines.next()?.strip_suffix(PREAMBLE)?.to_string();
        let owner = lines.next()?.parse().ok()?;
        let field = |name: &str| {
            message
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
        };
        Some(Self {
            domain,
            owner,
            nonce: field("Nonce")?.to_string(),
            issued_ms: chrono::DateTime::parse_from_rfc3339(field("Issued At")?)
                .ok()?
                .timestamp_millis()
                .try_into()
                .ok()?,
            expires_ms: chrono::DateTime::parse_from_rfc3339(field("Expiration Time")?)
                .ok()?
                .timestamp_millis()
                .try_into()
                .ok()?,
        })
    }
}

const PREAMBLE: &str = " wants you to sign in with your Solana account:";

/// The text the owner signs: one sign-in covers every trader the wallet owns.
pub fn message(
    domain: &str,
    owner: Pubkey,
    nonce: &str,
    issued_ms: u64,
    expires_ms: u64,
) -> String {
    format!(
        "{domain}{PREAMBLE}\n\
         {owner}\n\
         \n\
         Sign in to Ratchet to arm, cancel and change orders and alerts on the Phoenix trader \
         accounts this wallet owns. This is not a transaction and costs nothing.\n\
         \n\
         URI: https://{domain}\n\
         Action: manage orders and alerts\n\
         Nonce: {nonce}\n\
         Issued At: {}\n\
         Expiration Time: {}",
        iso(issued_ms),
        iso(expires_ms)
    )
}

/// The session token in the request's `Cookie` header.
fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == COOKIE && !v.is_empty()).then_some(v)
        })
}

/// Whether the request comes from `origin`: its `Origin` header, or, when a browser leaves
/// that out of a same-origin GET, `Sec-Fetch-Site: same-origin` on `origin`'s own host.
fn same_origin(headers: &HeaderMap, origin: &str) -> bool {
    let get = |n: header::HeaderName| headers.get(n).and_then(|v| v.to_str().ok());
    match get(header::ORIGIN) {
        Some(o) => o == origin,
        None => {
            get(header::HeaderName::from_static("sec-fetch-site")) == Some("same-origin")
                && get(header::HOST).is_some_and(|h| {
                    origin
                        .strip_prefix("https://")
                        .or_else(|| origin.strip_prefix("http://"))
                        == Some(h)
                })
        }
    }
}

fn set_cookie(token: &str, max_age_s: u64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; Max-Age={max_age_s}; HttpOnly; Secure; SameSite=Strict"
    ))
    .expect("ascii")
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

fn iso(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// 32 random bytes: a fresh keypair's secret seed, drawn from the OS RNG.
pub(super) fn random_bytes() -> [u8; 32] {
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
}

#[derive(Serialize)]
pub struct ChallengeView {
    pub owner: String,
    pub message: String,
    pub mac: String,
    pub expires_ms: u64,
}

#[derive(Deserialize)]
struct SessionRequest {
    message: String,
    mac: String,
    signature: String,
}

#[derive(Serialize)]
pub struct SessionView {
    pub owner: String,
    pub expires_ms: u64,
}

pub fn router<S: Clone + Send + Sync + 'static>(auth: Arc<Auth>) -> Router<S> {
    Router::new()
        .route("/api/auth/challenge", post(challenge))
        .route(
            "/api/auth/session",
            post(session).get(whoami).delete(sign_out),
        )
        .with_state(auth)
}

/// The host check already admitted this name: one of the names this server answers to.
fn domain(headers: &HeaderMap) -> &str {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("ratchet-app.teminife.com")
}

async fn challenge(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(req): Json<ChallengeRequest>,
) -> Result<Json<ChallengeView>, ApiError> {
    let owner = pubkey(&req.owner, "owner")?;
    Ok(Json(auth.challenge(domain(&headers), owner)))
}

async fn session(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(req): Json<SessionRequest>,
) -> Result<Response, ApiError> {
    let origin = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok());
    let (token, s) = auth
        .session(
            domain(&headers),
            origin,
            &req.message,
            &req.mac,
            &req.signature,
        )
        .await?;
    let mut r = Json(SessionView {
        owner: s.owner.to_string(),
        expires_ms: s.expires_ms,
    })
    .into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        set_cookie(&token, SESSION_TTL_MS / 1000),
    );
    Ok(r)
}

async fn whoami(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
) -> Result<Json<SessionView>, ApiError> {
    let s = auth.session_of(&headers)?;
    Ok(Json(SessionView {
        owner: s.owner.to_string(),
        expires_ms: s.expires_ms,
    }))
}

async fn sign_out(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Response {
    auth.sign_out(&headers);
    let mut r = Json(serde_json::json!({ "signed_out": true })).into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, set_cookie("", 0));
    r
}

#[cfg(test)]
impl Auth {
    /// A live session of `owner` under `token`, signed in from `origin`, without signing.
    pub fn insert_session(&self, token: &str, owner: Pubkey, origin: &str, traders: &[&str]) {
        self.sessions.lock().expect("unpoisoned").insert(
            token.into(),
            Session {
                owner,
                origin: origin.into(),
                expires_ms: u64::MAX,
                traders: traders.iter().map(|t| t.parse().expect("pubkey")).collect(),
            },
        );
    }
}
