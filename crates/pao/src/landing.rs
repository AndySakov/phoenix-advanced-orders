//! Lands one live transaction: priority fee, fresh blockhash, sign, send, confirm, and one retry
//! when the blockhash expires. A signature that might have landed is never sent again. Whether
//! to call [`land`] at all is the caller's decision (the live-mode guards), not this module's.

use std::fmt;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_message::Hash;
use solana_pubkey::Pubkey;
use solana_transaction::versioned::VersionedTransaction;
use solana_transaction::{CompiledInstruction, Signature, VersionedMessage};

use crate::register::COMPUTE_BUDGET;

/// The most priority fee one transaction may pay: 0.0005 SOL.
pub const MAX_PRIORITY_FEE_LAMPORTS: u64 = 500_000;
/// The least compute unit price a send pays, so it never goes at zero priority: 2,000 lamports
/// at a 200k compute limit. [`MAX_PRIORITY_FEE_LAMPORTS`] still wins over it.
pub const MIN_PRIORITY_MICRO_LAMPORTS: u64 = 10_000;
/// The compute limit Solana allows a transaction that sets none; the fee cap assumes it.
const MAX_COMPUTE_UNITS: u64 = 1_400_000;
const SET_COMPUTE_UNIT_LIMIT: u8 = 2;
const SET_COMPUTE_UNIT_PRICE: u8 = 3;

/// Signs a live transaction. [`crate::live`] implements it with the trader's Privy wallet.
///
/// `sign` gets the exact transaction that will be sent, only unsigned: the blockhash is set and
/// the priority fee instructions are in. [`land`] changes nothing after it, and refuses a signed
/// message that differs. So `sign` is the place to simulate the final transaction
/// (`wire(&tx)`); an `Err` from it ends [`land`] before anything is sent, with no retry.
pub trait LiveSigner: Send + Sync {
    fn sign(&self, tx: VersionedTransaction)
    -> BoxFuture<'_, anyhow::Result<VersionedTransaction>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Confirmed,
    Finalized,
    /// Landed with an error: the fee was paid and the instructions did nothing.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Landed {
    pub signature: String,
    pub slot: u64,
    pub status: Status,
}

/// Why [`land`] gave up. Returned inside the `anyhow::Error`; downcast to read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandError {
    /// No status by the deadline and no proof of expiry: it may still land. Not resent.
    /// [`settle`] says later whether it landed or can no longer land.
    Unknown {
        signature: String,
        last_valid_block_height: u64,
    },
    /// The RPC refused the transaction, so it was not forwarded. Not retried.
    Rejected { signature: String, message: String },
    /// Both attempts expired without landing.
    Expired { signatures: Vec<String> },
}

impl fmt::Display for LandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { signature, .. } => write!(
                f,
                "{signature} has no status yet and may still land; not resending"
            ),
            Self::Rejected { signature, message } => {
                write!(f, "the RPC refused {signature}: {message}")
            }
            Self::Expired { signatures } => write!(
                f,
                "blockhash expired twice without landing: {}",
                signatures.join(", ")
            ),
        }
    }
}

impl std::error::Error for LandError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Processed,
    Confirmed,
    Finalized,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigStatus {
    pub slot: u64,
    pub confirmation: Confirmation,
    pub err: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Provably not forwarded: the connection failed before the request was written, or the
    /// RPC's preflight (simulation or signature check) refused it. See [`classify`].
    Rejected(String),
    /// The RPC did not know the blockhash. Not forwarded either, but [`land`] still waits for
    /// proof of expiry before it builds another transaction.
    BlockhashNotFound(String),
    /// No usable answer: the transaction may have been forwarded.
    Unknown(String),
}

/// The RPC calls landing needs. [`Rpc`] makes them over HTTP; tests use a fake.
#[allow(async_fn_in_trait)]
pub trait LandingRpc {
    /// Recent prioritization fees, in micro-lamports per compute unit, of transactions that
    /// wrote any of `accounts`.
    async fn recent_fees(&self, accounts: &[Pubkey]) -> anyhow::Result<Vec<u64>>;
    /// A confirmed blockhash and the last block height it is valid at.
    async fn latest_blockhash(&self) -> anyhow::Result<(Hash, u64)>;
    /// The finalized block height.
    async fn block_height(&self) -> anyhow::Result<u64>;
    /// `history`: also search the ledger, not only the recent status cache.
    async fn signature_status(
        &self,
        signature: &Signature,
        history: bool,
    ) -> anyhow::Result<Option<SigStatus>>;
    async fn send(&self, tx: &[u8]) -> Result<(), SendError>;
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub poll: Duration,
    /// How long one attempt may wait for a status or for proof that its blockhash expired.
    pub attempt_deadline: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            attempt_deadline: Duration::from_secs(120),
        }
    }
}

/// Lands the transaction `build` makes for a blockhash. See [`land_with`].
pub async fn land(
    rpc: &impl LandingRpc,
    signer: &dyn LiveSigner,
    build: impl Fn(Hash) -> VersionedTransaction,
) -> anyhow::Result<Landed> {
    land_with(rpc, signer, build, Timing::default()).await
}

/// Called with each signed transaction's signature and its blockhash's last valid height,
/// before it goes to the RPC. An `Err` stops the send: nothing goes out.
pub type BeforeSend<'a> = &'a (dyn Fn(&str, u64) -> anyhow::Result<()> + Send + Sync);

/// [`land`], calling `before_send` with each signature before it is sent.
pub async fn land_recorded(
    rpc: &impl LandingRpc,
    signer: &dyn LiveSigner,
    build: impl Fn(Hash) -> VersionedTransaction,
    before_send: BeforeSend<'_>,
) -> anyhow::Result<Landed> {
    land_inner(rpc, signer, build, Timing::default(), before_send).await
}

/// Gets a blockhash, has `build` make the transaction, sets its priority fee, has `signer` sign
/// it, sends it once and polls until it is confirmed. If the finalized block height passes the
/// blockhash's last valid height and a ledger search finds no status, it was dropped, and one
/// more attempt runs with a new blockhash. Any other doubt ends in [`LandError::Unknown`].
pub async fn land_with(
    rpc: &impl LandingRpc,
    signer: &dyn LiveSigner,
    build: impl Fn(Hash) -> VersionedTransaction,
    timing: Timing,
) -> anyhow::Result<Landed> {
    land_inner(rpc, signer, build, timing, &|_, _| Ok(())).await
}

async fn land_inner(
    rpc: &impl LandingRpc,
    signer: &dyn LiveSigner,
    build: impl Fn(Hash) -> VersionedTransaction,
    timing: Timing,
    before_send: BeforeSend<'_>,
) -> anyhow::Result<Landed> {
    let mut expired = Vec::new();
    for _ in 0..2 {
        let (blockhash, last_valid) = rpc.latest_blockhash().await?;
        let mut tx = build(blockhash);
        anyhow::ensure!(
            *tx.message.recent_blockhash() == blockhash,
            "the transaction doesn't use the blockhash it was built with"
        );
        let fees = rpc.recent_fees(&writable_keys(&tx.message)).await?;
        let price = cap_price(pick_price(&fees), compute_limit(&tx.message));
        set_priority_fee(&mut tx, price)?;
        let signed = signer.sign(tx.clone()).await?;
        let signature = check_signed(&tx, &signed)?;
        before_send(&signature.to_string(), last_valid)?;
        if let Err(SendError::Rejected(message)) = rpc.send(&wire(&signed)).await {
            return Err(LandError::Rejected {
                signature: signature.to_string(),
                message,
            }
            .into());
        }
        match confirm(rpc, &signature, last_valid, timing).await? {
            Some(landed) => return Ok(landed),
            None => expired.push(signature.to_string()),
        }
    }
    Err(LandError::Expired {
        signatures: expired,
    }
    .into())
}

/// `Some` once landed, `None` once provably expired.
async fn confirm(
    rpc: &impl LandingRpc,
    signature: &Signature,
    last_valid: u64,
    timing: Timing,
) -> Result<Option<Landed>, LandError> {
    let deadline = tokio::time::Instant::now() + timing.attempt_deadline;
    loop {
        if let Ok(Some(s)) = rpc.signature_status(signature, false).await
            && let Some(landed) = landed(signature, &s)
        {
            return Ok(Some(landed));
        }
        if let Ok(height) = rpc.block_height().await
            && height > last_valid
        {
            match settle_signature(rpc, signature, last_valid).await {
                Ok(Settled::Landed(landed)) => return Ok(Some(landed)),
                Ok(Settled::Expired) => return Ok(None),
                Ok(Settled::Pending) | Err(_) => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(LandError::Unknown {
                signature: signature.to_string(),
                last_valid_block_height: last_valid,
            });
        }
        tokio::time::sleep(timing.poll).await;
    }
}

/// Where a send stands that [`land`] left as [`LandError::Unknown`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settled {
    Landed(Landed),
    /// The finalized block height is past its blockhash's last valid height and the ledger has
    /// no status for it: it can never land.
    Expired,
    /// Not landed, or only processed, and still able to land: ask again later.
    Pending,
}

/// Whether `signature` (from [`LandError::Unknown`], with its `last_valid_block_height` as
/// `last_valid`) landed, can no
/// longer land, or is still pending. Read-only.
pub async fn settle(
    rpc: &impl LandingRpc,
    signature: &str,
    last_valid: u64,
) -> anyhow::Result<Settled> {
    settle_signature(rpc, &signature.parse()?, last_valid).await
}

async fn settle_signature(
    rpc: &impl LandingRpc,
    signature: &Signature,
    last_valid: u64,
) -> anyhow::Result<Settled> {
    // Height before status: once the finalized height is past `last_valid`, a status that is
    // missing after it can never appear.
    let height = rpc.block_height().await?;
    Ok(match rpc.signature_status(signature, true).await? {
        Some(s) => landed(signature, &s).map_or(Settled::Pending, Settled::Landed),
        None if height > last_valid => Settled::Expired,
        None => Settled::Pending,
    })
}

fn landed(signature: &Signature, s: &SigStatus) -> Option<Landed> {
    let status = match (s.confirmation, &s.err) {
        (Confirmation::Processed, _) => return None,
        (_, Some(_)) => Status::Failed,
        (Confirmation::Confirmed, None) => Status::Confirmed,
        (Confirmation::Finalized, None) => Status::Finalized,
    };
    Some(Landed {
        signature: signature.to_string(),
        slot: s.slot,
        status,
    })
}

/// The 75th percentile (nearest rank) of recent fees, at least [`MIN_PRIORITY_MICRO_LAMPORTS`].
fn pick_price(fees: &[u64]) -> u64 {
    let mut sorted = fees.to_vec();
    sorted.sort_unstable();
    let p75 = sorted
        .len()
        .checked_sub(1)
        .map_or(0, |_| sorted[(sorted.len() * 3).div_ceil(4) - 1]);
    p75.max(MIN_PRIORITY_MICRO_LAMPORTS)
}

/// Caps the price so `price * limit` stays within [`MAX_PRIORITY_FEE_LAMPORTS`].
fn cap_price(price: u64, compute_limit: u64) -> u64 {
    price.min(MAX_PRIORITY_FEE_LAMPORTS * 1_000_000 / compute_limit.max(1))
}

fn compute_budget_index(m: &VersionedMessage) -> Option<u8> {
    let i = m
        .static_account_keys()
        .iter()
        .position(|k| *k == COMPUTE_BUDGET)?;
    u8::try_from(i).ok()
}

/// The transaction's compute unit limit, or Solana's maximum when it sets none.
fn compute_limit(m: &VersionedMessage) -> u64 {
    let Some(cb) = compute_budget_index(m) else {
        return MAX_COMPUTE_UNITS;
    };
    m.instructions()
        .iter()
        .filter(|ix| ix.program_id_index == cb)
        .find_map(|ix| match ix.data.as_slice() {
            [SET_COMPUTE_UNIT_LIMIT, a, b, c, d] => {
                Some(u64::from(u32::from_le_bytes([*a, *b, *c, *d])))
            }
            _ => None,
        })
        .unwrap_or(MAX_COMPUTE_UNITS)
}

/// Sets the compute unit price, replacing any the transaction already has. The ComputeBudget
/// program must already be among its keys (every builder here sets a compute limit), so no
/// account indexes move.
fn set_priority_fee(tx: &mut VersionedTransaction, micro_lamports: u64) -> anyhow::Result<()> {
    let cb = compute_budget_index(&tx.message)
        .ok_or_else(|| anyhow::anyhow!("the transaction has no ComputeBudget instruction"))?;
    let data = ComputeBudgetInstruction::set_compute_unit_price(micro_lamports).data;
    let instructions = match &mut tx.message {
        VersionedMessage::Legacy(m) => &mut m.instructions,
        VersionedMessage::V0(m) => &mut m.instructions,
        VersionedMessage::V1(_) => anyhow::bail!("v1 messages aren't supported"),
    };
    match instructions
        .iter_mut()
        .find(|ix| ix.program_id_index == cb && ix.data.first() == Some(&SET_COMPUTE_UNIT_PRICE))
    {
        Some(ix) => ix.data = data,
        None => instructions.push(CompiledInstruction {
            program_id_index: cb,
            accounts: vec![],
            data,
        }),
    }
    Ok(())
}

fn writable_keys(m: &VersionedMessage) -> Vec<Pubkey> {
    let h = m.header();
    let keys = m.static_account_keys();
    let signed = usize::from(h.num_required_signatures);
    let writable_signed = signed.saturating_sub(usize::from(h.num_readonly_signed_accounts));
    let writable_end = keys
        .len()
        .saturating_sub(usize::from(h.num_readonly_unsigned_accounts));
    keys.iter()
        .enumerate()
        .filter(|(i, _)| *i < writable_signed || (*i >= signed && *i < writable_end))
        .map(|(_, k)| *k)
        .collect()
}

/// The fee payer's signature, after checking the signer signed exactly the message it was given.
fn check_signed(
    unsigned: &VersionedTransaction,
    signed: &VersionedTransaction,
) -> anyhow::Result<Signature> {
    anyhow::ensure!(
        signed.message == unsigned.message,
        "the signer changed the message"
    );
    let required = usize::from(signed.message.header().num_required_signatures);
    anyhow::ensure!(
        required > 0
            && signed.signatures.len() == required
            && signed.signatures.iter().all(|s| *s != Signature::default()),
        "the signer left a signature missing"
    );
    Ok(signed.signatures[0])
}

/// Reads wire bytes (legacy or v0, signed or with zeroed slots) back into a transaction.
pub fn from_wire(bytes: &[u8]) -> anyhow::Result<VersionedTransaction> {
    wincode::deserialize_exact(bytes).map_err(|e| anyhow::anyhow!("not a transaction: {e}"))
}

/// The transaction's wire bytes.
pub fn wire(tx: &VersionedTransaction) -> Vec<u8> {
    let mut out = Vec::new();
    let mut n = tx.signatures.len();
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    for s in &tx.signatures {
        out.extend_from_slice(s.as_ref());
    }
    out.extend(tx.message.serialize());
    out
}

/// `sendTransaction` for the signed `tx`, once, with preflight. The only send in this crate
/// outside [`crate::rpc`]'s guarded path; [`land`] is its one caller.
pub async fn send_raw(url: &str, tx: &[u8]) -> Result<(), SendError> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "sendTransaction", "params": [
        B64.encode(tx),
        {"encoding": "base64", "preflightCommitment": "confirmed"},
    ]});
    let response = reqwest::Client::new()
        .post(url)
        .timeout(Duration::from_secs(10))
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            let e = e.without_url();
            if e.is_connect() {
                SendError::Rejected(format!("couldn't connect to the RPC: {e}"))
            } else {
                SendError::Unknown(e.to_string())
            }
        })?;
    let status = response.status();
    let v: Value = response
        .json()
        .await
        .map_err(|e| SendError::Unknown(format!("HTTP {status}: {}", e.without_url())))?;
    if let Some(e) = v.get("error") {
        return Err(classify(e));
    }
    match v["result"].as_str() {
        Some(_) => Ok(()),
        None => Err(SendError::Unknown(format!("HTTP {status}: no signature"))),
    }
}

/// A `sendTransaction` JSON-RPC error. Only the preflight's own refusals prove the RPC
/// didn't forward the transaction: -32002 (the simulation failed, including an unknown
/// blockhash) and -32003 (a signature failed to verify). Anything else (an unhealthy node, a
/// rate limit, a proxy's own error) may come after forwarding: [`SendError::Unknown`], settled
/// by signature status.
pub fn classify(error: &Value) -> SendError {
    let message = error.to_string();
    match error["code"].as_i64() {
        Some(-32002)
            if message.contains("BlockhashNotFound") || message.contains("Blockhash not found") =>
        {
            SendError::BlockhashNotFound(message)
        }
        Some(-32002 | -32003) => SendError::Rejected(message),
        _ => SendError::Unknown(message),
    }
}

/// Landing's JSON-RPC client. Reads make one attempt each: [`land`] tolerates failed polls.
pub struct Rpc {
    http: reqwest::Client,
    url: String,
}

impl Rpc {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            http: crate::rpc::http(crate::rpc::REQUEST_TIMEOUT),
            url: url.into(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(std::env::var("RPC").unwrap_or_else(|_| crate::rpc::PUBLIC_RPC.into()))
    }

    /// One attempt. A failure that is the network's (unreachable, 429, 5xx, timeout, a node
    /// that is behind, a cut-off answer) is [`crate::rpc::Unreachable`]: before the send, it
    /// means nothing went out and the send may go again later.
    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        anyhow::ensure!(method != "sendTransaction", "sends go through send_raw");
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        match crate::rpc::post(&self.http, &self.url, method, &body).await {
            Ok(v) => Ok(v),
            Err(crate::rpc::Failed::Again(e) | crate::rpc::Failed::Stop(e)) => Err(e),
        }
    }
}

impl LandingRpc for Rpc {
    async fn recent_fees(&self, accounts: &[Pubkey]) -> anyhow::Result<Vec<u64>> {
        let keys: Vec<String> = accounts.iter().take(128).map(|k| k.to_string()).collect();
        let r = self
            .call("getRecentPrioritizationFees", json!([keys]))
            .await?;
        r.as_array()
            .ok_or_else(|| anyhow::anyhow!("prioritization fees: not an array"))?
            .iter()
            .map(|f| {
                f["prioritizationFee"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("prioritization fees: no prioritizationFee"))
            })
            .collect()
    }

    async fn latest_blockhash(&self) -> anyhow::Result<(Hash, u64)> {
        let r = self
            .call("getLatestBlockhash", json!([{"commitment": "confirmed"}]))
            .await?;
        let hash: [u8; 32] = bs58::decode(
            r["value"]["blockhash"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("no blockhash"))?,
        )
        .into_vec()?
        .try_into()
        .map_err(|_| anyhow::anyhow!("blockhash isn't 32 bytes"))?;
        let last_valid = r["value"]["lastValidBlockHeight"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("no lastValidBlockHeight"))?;
        Ok((Hash::new_from_array(hash), last_valid))
    }

    async fn block_height(&self) -> anyhow::Result<u64> {
        self.call("getBlockHeight", json!([{"commitment": "finalized"}]))
            .await?
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("block height isn't a number"))
    }

    async fn signature_status(
        &self,
        signature: &Signature,
        history: bool,
    ) -> anyhow::Result<Option<SigStatus>> {
        let r = self
            .call(
                "getSignatureStatuses",
                json!([[signature.to_string()], {"searchTransactionHistory": history}]),
            )
            .await?;
        let s = &r["value"][0];
        if s.is_null() {
            return Ok(None);
        }
        let confirmation = match s["confirmationStatus"].as_str() {
            Some("processed") => Confirmation::Processed,
            Some("confirmed") => Confirmation::Confirmed,
            Some("finalized") => Confirmation::Finalized,
            Some(other) => anyhow::bail!("unknown confirmationStatus {other}"),
            None if s["confirmations"].is_null() => Confirmation::Finalized,
            None => Confirmation::Processed,
        };
        Ok(Some(SigStatus {
            slot: s["slot"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("signature status: no slot"))?,
            confirmation,
            err: (!s["err"].is_null()).then(|| s["err"].to_string()),
        }))
    }

    async fn send(&self, tx: &[u8]) -> Result<(), SendError> {
        send_raw(&self.url, tx).await
    }
}

#[cfg(test)]
mod tests;
