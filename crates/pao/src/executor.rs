//! The shadow executor: builds the exact instructions the engine would send, wraps the
//! placement in Flight as the trader's position authority, and simulates the transaction
//! against mainnet with signature checks off. Nothing here can send a transaction.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use phoenix_rise::api::{
    ExchangeCacheSnapshotSource, PhoenixFlightClient, PhoenixMetadata, SharedExchangeCacheStore,
};
use phoenix_rise::core::{MarketOrderTicket, PhoenixTxBuilder};
use phoenix_rise::ix::types::{OrderFlags, SelfTradeBehavior, Side};
use phoenix_rise::types::exchange::{ExchangeResponse, ExchangeView};
use phoenix_rise::types::exchange_ws::ExchangeSnapshotView;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_instruction::Instruction;
use solana_message::Message;
use solana_pubkey::Pubkey;

use crate::rpc::SolanaRpc;

/// Compute for one Flight-wrapped Phoenix placement (simulation reports what it used).
pub const COMPUTE_UNIT_LIMIT: u32 = 1_000_000;

/// Stands in for a registered Flight builder's authority. Not registered anywhere, so no
/// builder state exists for it on chain.
pub fn placeholder_builder() -> Pubkey {
    Pubkey::new_from_array(Sha256::digest(b"phoenix-advanced-orders:placeholder-builder").into())
}

/// Exchange metadata from a saved `/v1/exchange` response.
pub fn metadata_from_json(exchange: &[u8]) -> anyhow::Result<PhoenixMetadata> {
    let response: ExchangeResponse = serde_json::from_slice(exchange)?;
    Ok(PhoenixMetadata::new(ExchangeView::from(response)))
}

/// An exchange store from a saved exchange snapshot: the Flight client reads Phoenix's root
/// authority from it for position-authority wraps.
pub fn store_from_json(snapshot: &[u8]) -> anyhow::Result<SharedExchangeCacheStore> {
    let snapshot: ExchangeSnapshotView = serde_json::from_slice(snapshot)?;
    let store = SharedExchangeCacheStore::new_empty();
    store.apply_snapshot(snapshot, ExchangeCacheSnapshotSource::Http);
    Ok(store)
}

/// Whose position the engine acts on, and with which key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delegation {
    /// The trader account (PDA of the owner wallet).
    pub trader_account: Pubkey,
    /// The key that signs: the trader account's position authority.
    pub signer: Pubkey,
    pub subaccount_index: u8,
}

/// A reduce-only IOC that closes (part of) a position.
#[derive(Clone, Debug, PartialEq)]
pub struct ReduceOnlyIoc {
    pub symbol: String,
    /// The side of the order: `Ask` to reduce a long, `Bid` to reduce a short.
    pub side: Side,
    pub base_lots: u64,
    /// Worst acceptable price.
    pub limit_price: f64,
    pub client_order_id: u128,
}

pub struct Executor<'a> {
    builder: PhoenixTxBuilder<'a>,
    flight: PhoenixFlightClient,
}

impl<'a> Executor<'a> {
    pub fn new(metadata: &'a PhoenixMetadata, store: SharedExchangeCacheStore) -> Self {
        Self {
            builder: PhoenixTxBuilder::new(metadata),
            flight: PhoenixFlightClient::from_exchange_store(placeholder_builder(), 0, 0, store),
        }
    }

    /// The unwrapped Phoenix instruction.
    pub async fn reduce_only_ioc(
        &self,
        who: Delegation,
        order: &ReduceOnlyIoc,
    ) -> anyhow::Result<Instruction> {
        let ticket = MarketOrderTicket::builder()
            .authority(who.signer)
            .trader_account(who.trader_account)
            .subaccount_index(who.subaccount_index)
            .symbol(order.symbol.clone())
            .side(order.side)
            .num_base_lots(order.base_lots)
            .price(order.limit_price)
            .order_flags(OrderFlags::ReduceOnly)
            .self_trade_behavior(SelfTradeBehavior::CancelProvide)
            .client_order_id(order.client_order_id)
            .build()?;
        let mut ixs = self.builder.place_market_order(ticket).await?;
        anyhow::ensure!(
            ixs.len() == 1,
            "expected one instruction, got {}",
            ixs.len()
        );
        Ok(ixs.remove(0))
    }

    /// Wraps a routable placement in Flight's `proxy_instruction`, declared as signed by the
    /// position authority. Anything Flight doesn't route comes back unchanged.
    pub fn wrap(&self, ix: Instruction, who: Delegation) -> anyhow::Result<Instruction> {
        Ok(self
            .flight
            .try_wrap_order_instruction(ix, who.signer, true)?)
    }
}

impl Executor<'_> {
    /// Owner-signed wrap, for isolating Flight failures in shadow runs.
    pub fn wrap_owner_signed(
        &self,
        ix: Instruction,
        who: Delegation,
    ) -> anyhow::Result<Instruction> {
        Ok(self
            .flight
            .try_wrap_order_instruction(ix, who.signer, false)?)
    }
}

/// A legacy transaction with zeroed signatures, as base64: what `simulateTransaction` takes
/// with `sigVerify: false` and `replaceRecentBlockhash: true`. A compute-limit instruction
/// comes first.
pub fn unsigned_transaction(ixs: &[Instruction], fee_payer: Pubkey) -> Vec<u8> {
    let mut all = vec![ComputeBudgetInstruction::set_compute_unit_limit(
        COMPUTE_UNIT_LIMIT,
    )];
    all.extend_from_slice(ixs);
    let message = Message::new(&all, Some(&fee_payer));
    let signers = message.header.num_required_signatures;
    assert!(signers < 0x80, "one-byte shortvec");
    let mut tx = vec![signers];
    tx.extend(std::iter::repeat_n(0u8, 64 * usize::from(signers)));
    tx.extend(message.serialize());
    tx
}

#[derive(Clone, Debug)]
pub struct Simulation {
    pub slot: u64,
    pub events: Vec<phoenix_rise::events::MarketEvent>,
    pub err: Option<Value>,
    pub units_consumed: Option<u64>,
    pub logs: Vec<String>,
}

/// Simulates `tx` (from [`unsigned_transaction`]) against mainnet, decoding Phoenix events.
pub async fn simulate(rpc: &SolanaRpc, tx: &[u8]) -> anyhow::Result<Simulation> {
    let keys = account_keys(tx)?;
    let r = rpc
        .call(
            "simulateTransaction",
            json!([B64.encode(tx), {
                "encoding": "base64",
                "sigVerify": false,
                "replaceRecentBlockhash": true,
                "commitment": "confirmed",
                "innerInstructions": true,
            }]),
        )
        .await?;
    let v = &r["value"];
    if std::env::var_os("PAO_DEBUG").is_some() {
        let inner = v["innerInstructions"].to_string();
        eprintln!("innerInstructions: {}", &inner[..inner.len().min(1500)]);
    }
    Ok(Simulation {
        slot: r["context"]["slot"].as_u64().unwrap_or(0),
        events: crate::events::phoenix_events(&keys, &v["innerInstructions"]),
        err: (!v["err"].is_null()).then(|| v["err"].clone()),
        units_consumed: v["unitsConsumed"].as_u64(),
        logs: v["logs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_string))
            .collect(),
    })
}

/// The account keys of a transaction from [`unsigned_transaction`], in message order.
fn account_keys(tx: &[u8]) -> anyhow::Result<Vec<String>> {
    let signers = usize::from(*tx.first().ok_or_else(|| anyhow::anyhow!("empty tx"))?);
    let message = &tx[1 + 64 * signers..];
    // Header (3 bytes), then a shortvec count and the keys.
    let (count, len_bytes) = shortvec(&message[3..])?;
    let keys = &message[3 + len_bytes..];
    Ok((0..count)
        .map(|i| bs58::encode(&keys[32 * i..32 * (i + 1)]).into_string())
        .collect())
}

fn shortvec(bytes: &[u8]) -> anyhow::Result<(usize, usize)> {
    let mut value = 0usize;
    for (i, b) in bytes.iter().take(3).enumerate() {
        value |= usize::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    anyhow::bail!("bad shortvec")
}

/// An instruction as text: program, each account with its signer and writable flags, and the
/// data as hex. Golden files use it.
pub fn render_instruction(ix: &Instruction) -> String {
    let mut out = format!("program {}\n", ix.program_id);
    for (i, a) in ix.accounts.iter().enumerate() {
        out.push_str(&format!(
            "account {i:02} {} {}{}\n",
            a.pubkey,
            if a.is_signer { "s" } else { "-" },
            if a.is_writable { "w" } else { "-" },
        ));
    }
    let hex: String = ix.data.iter().map(|b| format!("{b:02x}")).collect();
    out.push_str(&format!("data {} bytes\n", ix.data.len()));
    for line in hex.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).expect("hex is ascii"));
        out.push('\n');
    }
    out
}
