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
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_instruction::Instruction;
use solana_message::Message;
use solana_pubkey::Pubkey;

use crate::rpc::SolanaRpc;

/// Compute for one Flight-wrapped Phoenix placement (simulation reports what it used).
pub const COMPUTE_UNIT_LIMIT: u32 = 1_000_000;

/// Our Flight builder: Temi's wallet, registered at 5 bps through `pao register-page` on
/// 2026-12-06 (builder_state `GSJR4p…`, trader account `27M9Ac…` at pda 0, sub 0). The
/// default for Flight wrapping. Public key only: we never sign for it.
pub fn our_builder() -> Pubkey {
    solana_pubkey::pubkey!("FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8")
}

/// Someone else's registered Flight builder (5 bps, trader account at pda 0 sub 0), used
/// only as a public key, behind `--stand-in-builder`. Never ours to sign for or send with.
pub fn stand_in_builder() -> Pubkey {
    solana_pubkey::pubkey!("E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ")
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

/// The conditional orders a new account holds, as Phoenix's SDK creates it.
const CONDITIONAL_ORDERS_CAPACITY: u8 = 8;

pub struct Executor<'a> {
    builder: PhoenixTxBuilder<'a>,
    flight: PhoenixFlightClient,
}

impl<'a> Executor<'a> {
    /// `builder` is the Flight builder authority; its trader account is at pda 0, sub 0.
    pub fn new(
        metadata: &'a PhoenixMetadata,
        store: SharedExchangeCacheStore,
        builder: Pubkey,
    ) -> Self {
        Self {
            builder: PhoenixTxBuilder::new(metadata),
            flight: PhoenixFlightClient::from_exchange_store(builder, 0, 0, store),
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
        self.wrap_as(ix, who, true)
    }

    /// The builder's own trader account pays no builder fee: Phoenix refuses a fee transfer
    /// from an account to itself (`AccountDuplicate`), so its orders carry a zero fee override.
    fn wrap_as(
        &self,
        ix: Instruction,
        who: Delegation,
        use_position_authority: bool,
    ) -> anyhow::Result<Instruction> {
        let fee_override =
            (who.trader_account == self.flight.builder_trader_account()).then_some(0);
        Ok(self
            .flight
            .try_wrap_order_instruction_with_fee_bps_override(
                ix,
                who.signer,
                use_position_authority,
                fee_override,
            )?)
    }

    /// `CreateConditionalOrdersAccount` for `who`'s trader, paid by the signer: Phoenix needs
    /// it before the trader's first stop or take-profit.
    pub fn create_conditional_orders(&self, who: Delegation) -> anyhow::Result<Instruction> {
        use phoenix_rise::ix::prelude::{
            CreateConditionalOrdersAccountParams, create_create_conditional_orders_account_ix,
        };
        let params = CreateConditionalOrdersAccountParams::builder()
            .payer(who.signer)
            .trader_wallet(who.signer)
            .trader_account(who.trader_account)
            .capacity(CONDITIONAL_ORDERS_CAPACITY)
            .build()?;
        Ok(create_create_conditional_orders_account_ix(params)?.into())
    }
}

/// A native position stop for the trailing stop to place: reduce-only by construction,
/// executed as an IOC at `execution_ticks` or better, sized at `base_lots` or, when `None`,
/// 100% of the position when it fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeStop {
    pub side: crate::trailing::PositionSide,
    pub trigger_ticks: u64,
    pub execution_ticks: u64,
    pub base_lots: Option<u64>,
}

impl NativeStop {
    /// `trigger_ticks` with an IOC execution price `slippage_bps` past it, rounded away
    /// from the trigger so a fill is never refused for rounding. Past the range it clamps: a
    /// long's limit to 0, a short's to `u64::MAX`, both meaning any price.
    pub fn with_slippage(
        side: crate::trailing::PositionSide,
        trigger_ticks: u64,
        slippage_bps: u32,
    ) -> Self {
        let t = u128::from(trigger_ticks);
        let execution_ticks = match side {
            crate::trailing::PositionSide::Long => {
                t * u128::from(10_000u32.saturating_sub(slippage_bps)) / 10_000
            }
            crate::trailing::PositionSide::Short => {
                (t * (10_000 + u128::from(slippage_bps))).div_ceil(10_000)
            }
        };
        Self {
            side,
            trigger_ticks,
            execution_ticks: u64::try_from(execution_ticks).unwrap_or(u64::MAX),
            base_lots: None,
        }
    }

    /// The stop for `base_lots` at most, however much the position grows after.
    pub fn sized(self, base_lots: u64) -> Self {
        Self {
            base_lots: Some(base_lots),
            ..self
        }
    }
}

impl Executor<'_> {
    /// `PlacePositionConditionalOrder` for a trailing stop, signed by the position authority,
    /// which also pays any rent. Unwrapped: pass it to [`Executor::wrap`].
    pub fn place_stop(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        stop: NativeStop,
    ) -> anyhow::Result<Instruction> {
        self.place_position_conditional(who, metadata, symbol, stop, None)
    }

    /// A bracket: one `PlacePositionConditionalOrder` with the stop leg and a take-profit leg
    /// on the other side of the mark (greater-than for a long, less-than for a short), sized
    /// together at 100% of the position. `take_profit` has the same side as `stop`.
    pub fn place_bracket(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        stop: NativeStop,
        take_profit: NativeStop,
    ) -> anyhow::Result<Instruction> {
        anyhow::ensure!(stop.side == take_profit.side, "legs on different sides");
        let beyond = match stop.side {
            crate::trailing::PositionSide::Long => take_profit.trigger_ticks > stop.trigger_ticks,
            crate::trailing::PositionSide::Short => take_profit.trigger_ticks < stop.trigger_ticks,
        };
        anyhow::ensure!(
            beyond,
            "the take-profit {} isn't beyond the stop {}",
            take_profit.trigger_ticks,
            stop.trigger_ticks
        );
        self.place_position_conditional(who, metadata, symbol, stop, Some(take_profit))
    }

    /// Re-places a bracket in one transaction: cancel the order at `index` (both legs) and
    /// place it again, Flight-wrapped.
    pub fn ratchet_bracket(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        index: u8,
        stop: NativeStop,
        take_profit: NativeStop,
    ) -> anyhow::Result<Vec<Instruction>> {
        Ok(vec![
            self.cancel_stop(who, metadata, symbol, index)?,
            self.wrap(
                self.place_bracket(who, metadata, symbol, stop, take_profit)?,
                who,
            )?,
        ])
    }

    fn place_position_conditional(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        stop: NativeStop,
        take_profit: Option<NativeStop>,
    ) -> anyhow::Result<Instruction> {
        use phoenix_rise::ix::prelude::{
            Direction, PlacePositionConditionalOrderParams, StopLossOrderKind, TriggerOrderParams,
            create_place_position_conditional_order_ix, get_conditional_orders_address,
        };
        let market = metadata
            .get_market(symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
        let keys = metadata.keys();
        let parse = |s: &str| -> anyhow::Result<Pubkey> { Ok(s.parse()?) };
        let (direction, trade_side) = match stop.side {
            crate::trailing::PositionSide::Long => (Direction::LessThan, Side::Ask),
            crate::trailing::PositionSide::Short => (Direction::GreaterThan, Side::Bid),
        };
        let trigger = TriggerOrderParams::new(
            direction,
            trade_side,
            StopLossOrderKind::IOC,
            stop.trigger_ticks,
            stop.execution_ticks,
        );
        let mut params = PlacePositionConditionalOrderParams::builder()
            .payer(who.signer)
            .position_authority(who.signer)
            .trader_account(who.trader_account)
            .perp_asset_map(parse(&keys.perp_asset_map)?)
            .orderbook(parse(&market.market_pubkey)?)
            .spline_collection(parse(&market.spline_pubkey)?)
            .global_trader_index(
                keys.global_trader_index
                    .iter()
                    .map(|k| parse(k))
                    .collect::<anyhow::Result<_>>()?,
            )
            .active_trader_buffer(
                keys.active_trader_buffer
                    .iter()
                    .map(|k| parse(k))
                    .collect::<anyhow::Result<_>>()?,
            )
            .trader_conditional_orders(get_conditional_orders_address(&who.trader_account)?)
            .asset_id(market.asset_id);
        params = match stop.base_lots {
            Some(lots) => params.size_base_lots(lots),
            None => params.size_percent(100),
        };
        params = match stop.side {
            crate::trailing::PositionSide::Long => params.less_trigger_order(trigger),
            crate::trailing::PositionSide::Short => params.greater_trigger_order(trigger),
        };
        if let Some(tp) = take_profit {
            let leg = |direction| {
                TriggerOrderParams::new(
                    direction,
                    trade_side,
                    StopLossOrderKind::IOC,
                    tp.trigger_ticks,
                    tp.execution_ticks,
                )
            };
            params = match stop.side {
                crate::trailing::PositionSide::Long => {
                    params.greater_trigger_order(leg(Direction::GreaterThan))
                }
                crate::trailing::PositionSide::Short => {
                    params.less_trigger_order(leg(Direction::LessThan))
                }
            };
        }
        Ok(create_place_position_conditional_order_ix(params.build()?)?.into())
    }

    /// `CancelConditionalOrder` for the order at `index` (both legs), signed by the position
    /// authority. Flight doesn't route cancels.
    pub fn cancel_stop(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        index: u8,
    ) -> anyhow::Result<Instruction> {
        use phoenix_rise::ix::prelude::{
            CancelConditionalOrderParams, create_cancel_conditional_order_ix,
            get_conditional_orders_address,
        };
        let market = metadata
            .get_market(symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
        let params = CancelConditionalOrderParams::builder()
            .trader_account(who.trader_account)
            .position_authority(who.signer)
            .orderbook(market.market_pubkey.parse()?)
            .trader_conditional_orders(get_conditional_orders_address(&who.trader_account)?)
            .conditional_order_index(index)
            .disable_first(true)
            .disable_second(true)
            .build()?;
        Ok(create_cancel_conditional_order_ix(params)?.into())
    }

    /// `PlacePositionConditionalOrder` for one take-profit leg of `base_lots`: fires when the
    /// mark reaches `trigger_ticks` (at or above for a long, at or below for a short) and
    /// closes with an IOC at `execution_ticks` or better. Only the take-profit trigger is set.
    /// Unwrapped: pass it to [`Executor::wrap`].
    #[allow(clippy::too_many_arguments)]
    pub fn place_take_profit(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        side: crate::trailing::PositionSide,
        trigger_ticks: u64,
        execution_ticks: u64,
        base_lots: u64,
    ) -> anyhow::Result<Instruction> {
        use phoenix_rise::ix::prelude::{
            Direction, PlacePositionConditionalOrderParams, StopLossOrderKind, TriggerOrderParams,
            create_place_position_conditional_order_ix, get_conditional_orders_address,
        };
        let market = metadata
            .get_market(symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
        let keys = metadata.keys();
        let parse = |s: &str| -> anyhow::Result<Pubkey> { Ok(s.parse()?) };
        let (direction, trade_side) = match side {
            crate::trailing::PositionSide::Long => (Direction::GreaterThan, Side::Ask),
            crate::trailing::PositionSide::Short => (Direction::LessThan, Side::Bid),
        };
        let leg = TriggerOrderParams::new(
            direction,
            trade_side,
            StopLossOrderKind::IOC,
            trigger_ticks,
            execution_ticks,
        );
        let params = PlacePositionConditionalOrderParams::builder()
            .payer(who.signer)
            .position_authority(who.signer)
            .trader_account(who.trader_account)
            .perp_asset_map(parse(&keys.perp_asset_map)?)
            .orderbook(parse(&market.market_pubkey)?)
            .spline_collection(parse(&market.spline_pubkey)?)
            .global_trader_index(
                keys.global_trader_index
                    .iter()
                    .map(|k| parse(k))
                    .collect::<anyhow::Result<_>>()?,
            )
            .active_trader_buffer(
                keys.active_trader_buffer
                    .iter()
                    .map(|k| parse(k))
                    .collect::<anyhow::Result<_>>()?,
            )
            .trader_conditional_orders(get_conditional_orders_address(&who.trader_account)?)
            .asset_id(market.asset_id)
            .size_base_lots(base_lots);
        let params = match side {
            crate::trailing::PositionSide::Long => params.greater_trigger_order(leg),
            crate::trailing::PositionSide::Short => params.less_trigger_order(leg),
        };
        Ok(create_place_position_conditional_order_ix(params.build()?)?.into())
    }

    /// The ratchet: cancel the live stop at `index` and place `stop`, Flight-wrapped, in one
    /// transaction so the position is never without a stop for longer than the transaction.
    pub fn ratchet(
        &self,
        who: Delegation,
        metadata: &PhoenixMetadata,
        symbol: &str,
        index: u8,
        stop: NativeStop,
    ) -> anyhow::Result<Vec<Instruction>> {
        Ok(vec![
            self.cancel_stop(who, metadata, symbol, index)?,
            self.wrap(self.place_stop(who, metadata, symbol, stop)?, who)?,
        ])
    }

    /// Owner-signed wrap, for isolating Flight failures in shadow runs.
    pub fn wrap_owner_signed(
        &self,
        ix: Instruction,
        who: Delegation,
    ) -> anyhow::Result<Instruction> {
        self.wrap_as(ix, who, false)
    }
}

/// A legacy transaction with zeroed signatures, as base64: what `simulateTransaction` takes
/// with `sigVerify: false` and `replaceRecentBlockhash: true`. A compute-limit instruction
/// comes first.
pub fn unsigned_transaction(ixs: &[Instruction], fee_payer: Pubkey) -> Vec<u8> {
    assert!(!ixs.is_empty());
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
    /// Post-simulation data of the accounts asked for, in order (`None`: no account).
    pub accounts: Vec<Option<Vec<u8>>>,
    /// Post-simulation lamports of the same accounts.
    pub lamports: Vec<Option<u64>>,
    pub events: Vec<phoenix_rise::events::MarketEvent>,
    pub err: Option<Value>,
    pub units_consumed: Option<u64>,
    pub logs: Vec<String>,
}

/// Simulates `tx` (from [`unsigned_transaction`]) against mainnet, decoding Phoenix events.
pub async fn simulate(rpc: &SolanaRpc, tx: &[u8]) -> anyhow::Result<Simulation> {
    simulate_reading(rpc, tx, &[]).await
}

/// [`simulate`], also returning `read`'s account data as the simulation left it.
pub async fn simulate_reading(
    rpc: &SolanaRpc,
    tx: &[u8],
    read: &[Pubkey],
) -> anyhow::Result<Simulation> {
    simulate_with(rpc, tx, read, true).await
}

/// [`simulate_reading`] keeping `tx`'s own blockhash, so the bytes simulated are the bytes a
/// wallet would sign.
pub async fn simulate_exact(
    rpc: &SolanaRpc,
    tx: &[u8],
    read: &[Pubkey],
) -> anyhow::Result<Simulation> {
    simulate_with(rpc, tx, read, false).await
}

async fn simulate_with(
    rpc: &SolanaRpc,
    tx: &[u8],
    read: &[Pubkey],
    replace_recent_blockhash: bool,
) -> anyhow::Result<Simulation> {
    let keys = account_keys(tx)?;
    let addresses: Vec<String> = read.iter().map(Pubkey::to_string).collect();
    let r = rpc
        .call(
            "simulateTransaction",
            json!([B64.encode(tx), {
                "encoding": "base64",
                "sigVerify": false,
                "replaceRecentBlockhash": replace_recent_blockhash,
                "commitment": "confirmed",
                "innerInstructions": true,
                "accounts": {"addresses": addresses, "encoding": "base64"},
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
        accounts: v["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| a["data"][0].as_str().and_then(|d| B64.decode(d).ok()))
            .collect(),
        lamports: v["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| a["lamports"].as_u64())
            .collect(),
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
