//! A Phoenix trader account as the app shows it: positions with size, mark, entry and
//! unrealized PnL, the native conditional stops on them, who may trade it, and collateral.
//! Read-only: every value comes from account data or Phoenix's public mark endpoint.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
use phoenix_rise::accounts::trader::{Trader, TraderHeader};
use phoenix_rise::api::{PhoenixHttpClient, PhoenixMetadata};
use phoenix_rise::ix::prelude::{get_conditional_orders_address, get_trader_address};
use phoenix_rise::math::quantities::{BaseLots, QuoteLots, SignedQuoteLots, Ticks};
use serde::Serialize;
use serde_json::json;
use solana_pubkey::Pubkey;

use crate::rpc::SolanaRpc;

pub const PHOENIX_API: &str = "https://perp-api.phoenix.trade";
const PHOENIX: &str = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";
const TRADER_DISCRIMINANT: [u8; 8] = [0x29, 0x61, 0x49, 0x69, 0x6e, 0xd6, 0x70, 0x09];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraderView {
    #[serde(serialize_with = "base58")]
    pub trader: Pubkey,
    #[serde(serialize_with = "base58")]
    pub owner: Pubkey,
    pub pda_index: u8,
    pub subaccount: u8,
    #[serde(serialize_with = "base58")]
    pub position_authority: Pubkey,
    /// The position authority is the app's key. `false` when no app key was given.
    pub delegated_to_app: bool,
    /// `DisablePositionAuthoritySwap`: the position authority can't swap the collateral.
    pub swap_disabled: bool,
    /// The account's quote collateral (USDC), before unrealized PnL.
    pub collateral_usdc: f64,
    pub positions: Vec<PositionView>,
    pub stops: Vec<StopView>,
    /// Asset ids with a position on markets this build doesn't know (no symbol or lot size).
    pub unknown_assets: Vec<u64>,
    pub slot: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PositionView {
    pub symbol: String,
    pub side: Side,
    pub base_lots: i64,
    /// Base units, unsigned.
    pub size: f64,
    /// Phoenix's mark price; `None` when the mark endpoint didn't answer.
    pub mark: Option<f64>,
    /// Phoenix's effective entry price: the virtual quote position over the base position.
    pub entry_price: Option<f64>,
    /// `base * mark + virtual quote`, Phoenix's own formula, in USDC. Unsettled funding is
    /// not included.
    pub unrealized_pnl_usdc: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Long,
    Short,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StopView {
    pub symbol: String,
    /// The order's index in the trader's conditional-orders account.
    pub conditional_id: u8,
    pub trigger_price: f64,
    pub kind: StopKind,
}

/// A leg that closes at a worse price than the mark is a stop loss, a better one a take
/// profit. With no position on the market, only the direction is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopKind {
    StopLoss,
    TakeProfit,
    TriggerBelow,
    TriggerAbove,
}

fn base58<S: serde::Serializer>(key: &Pubkey, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&key.to_string())
}

/// Decodes a trader account (and its conditional-orders account, if it has one) into a
/// [`TraderView`]. `marks` are prices by symbol; a missing mark leaves mark and PnL `None`.
pub fn trader_view(
    trader: Pubkey,
    trader_data: &[u8],
    conditional_orders_data: Option<&[u8]>,
    metadata: &PhoenixMetadata,
    marks: &BTreeMap<String, f64>,
    app_key: Option<Pubkey>,
    slot: u64,
) -> anyhow::Result<TraderView> {
    let t = Trader::try_from_account_bytes(trader_data)?;
    let h = t.header();
    let symbols: BTreeMap<u64, &str> = metadata
        .exchange()
        .markets
        .values()
        .map(|m| (u64::from(m.asset_id), m.symbol.as_str()))
        .collect();
    let mut positions = Vec::new();
    let mut unknown_assets = Vec::new();
    let mut sides = BTreeMap::new();
    for (asset_id, p) in t.positions() {
        let p = p.to_position();
        let base = p.base_lot_position.as_inner();
        if base == 0 {
            continue;
        }
        let Some((symbol, calc)) = symbols
            .get(&asset_id)
            .and_then(|s| Some((*s, metadata.get_market_calculator(s)?)))
        else {
            unknown_assets.push(asset_id);
            continue;
        };
        let side = if base > 0 { Side::Long } else { Side::Short };
        sides.insert(asset_id, side);
        let lots = BaseLots::new(base.unsigned_abs());
        let vq = p.virtual_quote_lot_position.as_inner();
        let size = calc.base_lots_to_units(lots);
        let mark = marks.get(symbol).copied();
        positions.push(PositionView {
            symbol: symbol.to_string(),
            side,
            base_lots: base,
            size,
            mark,
            entry_price: (vq != 0)
                .then(|| calc.price_from_lots(lots, QuoteLots::new(vq.unsigned_abs()))),
            unrealized_pnl_usdc: mark.map(|m| {
                let signed_size = if base > 0 { size } else { -size };
                signed_size * m + calc.signed_quote_lots_to_usd(SignedQuoteLots::new(vq))
            }),
        });
    }
    let mut stops = Vec::new();
    if let Some(data) = conditional_orders_data {
        let orders = ConditionalOrders::try_from_account_bytes(data)?;
        for (i, o) in orders.iter().enumerate() {
            let Ok(o) = o else { continue };
            let asset_id = u64::from(o.asset_id());
            let (Some(symbol), Ok(conditional_id)) = (symbols.get(&asset_id), u8::try_from(i))
            else {
                continue;
            };
            let Some(calc) = metadata.get_market_calculator(symbol) else {
                continue;
            };
            for (leg, below) in [
                (o.less_trigger_order(), true),
                (o.greater_trigger_order(), false),
            ] {
                if !leg.is_active() {
                    continue;
                }
                let kind = match (sides.get(&asset_id), below) {
                    (Some(Side::Long), true) | (Some(Side::Short), false) => StopKind::StopLoss,
                    (Some(_), _) => StopKind::TakeProfit,
                    (None, true) => StopKind::TriggerBelow,
                    (None, false) => StopKind::TriggerAbove,
                };
                stops.push(StopView {
                    symbol: symbol.to_string(),
                    conditional_id,
                    trigger_price: calc.ticks_to_price(Ticks::new(leg.trigger_price().as_inner())),
                    kind,
                });
            }
        }
    }
    let position_authority = Pubkey::new_from_array(*h.position_authority());
    Ok(TraderView {
        trader,
        owner: Pubkey::new_from_array(*h.authority()),
        pda_index: h.trader_pda_index,
        subaccount: h.trader_subaccount_index,
        position_authority,
        delegated_to_app: app_key == Some(position_authority),
        swap_disabled: h
            .trader_preference_flags()
            .disable_position_authority_swap(),
        collateral_usdc: h.trader_state.quote_lot_collateral.as_inner() as f64 / 1e6,
        positions,
        stops,
        unknown_assets,
        slot,
    })
}

/// Phoenix's current mark for each symbol; symbols whose mark couldn't be read are left out.
pub async fn marks(symbols: &BTreeSet<String>) -> BTreeMap<String, f64> {
    let Ok(http) = PhoenixHttpClient::new_public(PHOENIX_API) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for s in symbols {
        if let Ok(Some(p)) = http.markets().get_mark_price(s).await.map(|r| r.mark_price) {
            out.insert(s.clone(), p.price);
        }
    }
    out
}

/// Reads one trader account, its conditional orders and the marks of its markets. `None`:
/// no Phoenix trader account at `trader`.
pub async fn read_trader(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    trader: Pubkey,
    app_key: Option<Pubkey>,
) -> anyhow::Result<Option<TraderView>> {
    Ok(read_traders(rpc, metadata, &[trader], app_key).await?.pop())
}

/// Every trader account `owner` holds, in (pda_index, subaccount) order.
pub async fn read_wallet(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    owner: Pubkey,
    app_key: Option<Pubkey>,
) -> anyhow::Result<Vec<TraderView>> {
    let traders = wallet_traders(rpc, owner).await?;
    let mut views = read_traders(rpc, metadata, &traders, app_key).await?;
    views.sort_by_key(|v| (v.pda_index, v.subaccount));
    Ok(views)
}

/// The trader accounts whose authority is `owner`, each checked to be the PDA Phoenix derives
/// from (owner, pda_index, subaccount).
async fn wallet_traders(rpc: &SolanaRpc, owner: Pubkey) -> anyhow::Result<Vec<Pubkey>> {
    let header_len = std::mem::size_of::<TraderHeader>();
    let found = rpc
        .call(
            "getProgramAccounts",
            json!([PHOENIX, {
                "encoding": "base64",
                "dataSlice": {"offset": 0, "length": header_len},
                "filters": [
                    {"memcmp": {"offset": 0, "bytes": bs58::encode(TRADER_DISCRIMINANT).into_string()}},
                    {"memcmp": {"offset": std::mem::offset_of!(TraderHeader, authority), "bytes": owner.to_string()}},
                ],
            }]),
        )
        .await?;
    let mut traders = Vec::new();
    for a in found.as_array().into_iter().flatten() {
        let key: Pubkey = a["pubkey"].as_str().unwrap_or_default().parse()?;
        let data = B64.decode(a["account"]["data"][0].as_str().unwrap_or_default())?;
        let Ok(h) = TraderHeader::try_read_from_account_bytes(&data) else {
            continue;
        };
        if get_trader_address(&owner, h.trader_pda_index, h.trader_subaccount_index) == key {
            traders.push(key);
        }
    }
    Ok(traders)
}

/// Reads trader accounts and their conditional-orders accounts in one `getMultipleAccounts`
/// per 50 traders. Accounts that don't exist or aren't Phoenix's are left out.
async fn read_traders(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    traders: &[Pubkey],
    app_key: Option<Pubkey>,
) -> anyhow::Result<Vec<TraderView>> {
    let mut raw = Vec::new();
    for chunk in traders.chunks(50) {
        let mut keys = Vec::new();
        for t in chunk {
            keys.push(t.to_string());
            keys.push(get_conditional_orders_address(t)?.to_string());
        }
        let r = rpc
            .call(
                "getMultipleAccounts",
                json!([keys, {"encoding": "base64", "commitment": "confirmed"}]),
            )
            .await?;
        let slot = r["context"]["slot"].as_u64().unwrap_or(0);
        let values = r["value"].as_array().cloned().unwrap_or_default();
        for (t, pair) in chunk.iter().zip(values.chunks(2)) {
            let data = |v: &serde_json::Value| -> anyhow::Result<Option<Vec<u8>>> {
                if v["owner"] != PHOENIX {
                    return Ok(None);
                }
                v["data"][0]
                    .as_str()
                    .map(|d| B64.decode(d).map_err(Into::into))
                    .transpose()
            };
            let Some(trader_data) = data(&pair[0])? else {
                continue;
            };
            let co = pair.get(1).map(data).transpose()?.flatten();
            raw.push((*t, trader_data, co, slot));
        }
    }
    let mut symbols = BTreeSet::new();
    for (t, data, co, slot) in &raw {
        let view = trader_view(
            *t,
            data,
            co.as_deref(),
            metadata,
            &BTreeMap::new(),
            None,
            *slot,
        )?;
        symbols.extend(view.positions.into_iter().map(|p| p.symbol));
    }
    let marks = marks(&symbols).await;
    raw.iter()
        .map(|(t, data, co, slot)| {
            trader_view(*t, data, co.as_deref(), metadata, &marks, app_key, *slot)
        })
        .collect()
}

/// A delegated trader with an open position, for the app's read-only demo mode.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SampleTrader {
    #[serde(serialize_with = "base58")]
    pub trader: Pubkey,
    pub symbol: String,
    pub side: Side,
    /// Base units, unsigned.
    pub size: f64,
    /// A native stop-loss leg is live on the position.
    pub has_stop: bool,
}

/// `trader` as a sample for `symbol`: `None` unless its position authority is a delegate (not
/// the owner) and it holds a position in `symbol`.
pub fn sample_from(
    trader: Pubkey,
    trader_data: &[u8],
    conditional_orders_data: Option<&[u8]>,
    metadata: &PhoenixMetadata,
    symbol: &str,
) -> Option<SampleTrader> {
    let mut view = trader_view(
        trader,
        trader_data,
        conditional_orders_data,
        metadata,
        &BTreeMap::new(),
        None,
        0,
    )
    .ok()?;
    if view.position_authority == view.owner || view.position_authority == Pubkey::default() {
        return None;
    }
    let symbol = metadata.get_market(symbol)?.symbol.clone();
    let i = view.positions.iter().position(|p| p.symbol == symbol)?;
    let p = view.positions.swap_remove(i);
    Some(SampleTrader {
        trader,
        has_stop: view
            .stops
            .iter()
            .any(|s| s.symbol == symbol && s.kind == StopKind::StopLoss),
        symbol,
        side: p.side,
        size: p.size,
    })
}

/// A list older than this is scanned again before it is served.
const SAMPLE_TTL: std::time::Duration = std::time::Duration::from_secs(600);
/// A served list's traders are read again once it is this old, and those whose position has
/// closed are dropped.
const SAMPLE_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);
/// Markets [`warm_samples`] keeps scanned, so their lists never wait on a scan.
pub const WARM_MARKETS: [&str; 3] = ["SOL", "BTC", "ETH"];
/// How often [`warm_samples`] scans them again; well inside [`SAMPLE_TTL`].
pub const WARM_EVERY: std::time::Duration = std::time::Duration::from_secs(240);

struct SampleList {
    scanned: std::time::Instant,
    checked: std::time::Instant,
    samples: Vec<SampleTrader>,
}

/// Each market's sample traders, by (symbol, max).
pub struct Samples {
    lists: tokio::sync::Mutex<BTreeMap<(String, usize), SampleList>>,
    ttl: std::time::Duration,
    recheck: std::time::Duration,
}

impl Default for Samples {
    fn default() -> Self {
        Self::new(SAMPLE_TTL, SAMPLE_RECHECK)
    }
}

impl Samples {
    fn new(ttl: std::time::Duration, recheck: std::time::Duration) -> Self {
        Self {
            lists: Default::default(),
            ttl,
            recheck,
        }
    }

    /// Up to `max` delegated traders holding a position in `symbol`, those with a live native
    /// stop first. A list is scanned again once it is [`SAMPLE_TTL`] old, and its traders read
    /// again once they were read [`SAMPLE_RECHECK`] ago: one whose position has closed is dropped. A scan reads
    /// every Phoenix trader header (`getProgramAccounts`), tens of seconds on public RPC;
    /// concurrent callers wait for that one scan instead of starting their own.
    pub async fn get(
        &self,
        rpc: &SolanaRpc,
        metadata: &PhoenixMetadata,
        symbol: &str,
        max: usize,
    ) -> anyhow::Result<Vec<SampleTrader>> {
        let key = (canonical(metadata, symbol)?, max);
        let mut lists = self.lists.lock().await;
        let now = std::time::Instant::now();
        if let Some(l) = lists.get_mut(&key)
            && now - l.scanned < self.ttl
        {
            if now - l.checked >= self.recheck {
                let listed: Vec<Pubkey> = l.samples.iter().map(|s| s.trader).collect();
                // On a failed read the list is served as it was and read again next time.
                if let Ok(open) = holding(rpc, metadata, &key.0, &listed).await {
                    l.samples = open;
                    l.checked = now;
                }
            }
            return Ok(l.samples.clone());
        }
        let samples = scan_samples(rpc, metadata, &key.0, max).await?;
        lists.insert(key, SampleList::new(now, samples.clone()));
        Ok(samples)
    }

    /// Scans `symbol` again and replaces its list, without holding up requests meanwhile.
    pub async fn refresh(
        &self,
        rpc: &SolanaRpc,
        metadata: &PhoenixMetadata,
        symbol: &str,
        max: usize,
    ) -> anyhow::Result<()> {
        let symbol = canonical(metadata, symbol)?;
        let samples = scan_samples(rpc, metadata, &symbol, max).await?;
        let now = std::time::Instant::now();
        self.lists
            .lock()
            .await
            .insert((symbol, max), SampleList::new(now, samples));
        Ok(())
    }
}

impl SampleList {
    fn new(now: std::time::Instant, samples: Vec<SampleTrader>) -> Self {
        Self {
            scanned: now,
            checked: now,
            samples,
        }
    }
}

fn canonical(metadata: &PhoenixMetadata, symbol: &str) -> anyhow::Result<String> {
    Ok(metadata
        .get_market(symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown market {symbol}"))?
        .symbol
        .clone())
}

/// The app's sample lists.
pub static SAMPLES: std::sync::LazyLock<Samples> = std::sync::LazyLock::new(Samples::default);

/// [`Samples::get`] on [`SAMPLES`].
pub async fn sample_traders(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    symbol: &str,
    max: usize,
) -> anyhow::Result<Vec<SampleTrader>> {
    SAMPLES.get(rpc, metadata, symbol, max).await
}

/// Scans [`WARM_MARKETS`] into [`SAMPLES`] now and every [`WARM_EVERY`], forever.
pub async fn warm_samples(rpc: SolanaRpc, metadata: &PhoenixMetadata, max: usize) {
    loop {
        for symbol in WARM_MARKETS {
            if let Err(e) = SAMPLES.refresh(&rpc, metadata, symbol, max).await {
                println!("couldn't scan {symbol} sample traders: {e:#}");
            }
        }
        tokio::time::sleep(WARM_EVERY).await;
    }
}

/// Reads delegated traders 100 at a time until it has 3 × `max` with a position in `symbol`,
/// then keeps those with a stop first. Only the header bytes from `authority` through
/// `position_authority` are downloaded in the scan, and conditional-orders accounts only for
/// traders that hold the position.
async fn scan_samples(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    symbol: &str,
    max: usize,
) -> anyhow::Result<Vec<SampleTrader>> {
    let from = std::mem::offset_of!(TraderHeader, authority);
    let pa = std::mem::offset_of!(TraderHeader, position_authority) - from;
    let headers = rpc
        .call(
            "getProgramAccounts",
            json!([PHOENIX, {
                "encoding": "base64",
                "dataSlice": {"offset": from, "length": pa + 32},
                "filters": [{"memcmp": {"offset": 0, "bytes": bs58::encode(TRADER_DISCRIMINANT).into_string()}}],
            }]),
        )
        .await?;
    let mut delegated = Vec::new();
    for a in headers.as_array().into_iter().flatten() {
        let data = B64.decode(a["account"]["data"][0].as_str().unwrap_or_default())?;
        let (Some(authority), Some(position_authority)) = (data.get(..32), data.get(pa..pa + 32))
        else {
            continue;
        };
        if position_authority != [0; 32]
            && position_authority != authority
            && let Ok(key) = a["pubkey"].as_str().unwrap_or_default().parse::<Pubkey>()
        {
            delegated.push(key);
        }
    }
    let mut found = Vec::new();
    for chunk in delegated.chunks(100) {
        found.extend(holding(rpc, metadata, symbol, chunk).await?);
        if found.len() >= 3 * max {
            break;
        }
    }
    found.sort_by_key(|s| !s.has_stop);
    found.truncate(max);
    Ok(found)
}

/// Those of `traders` (at most 100) that are delegated and hold a position in `symbol` now,
/// in the order given, with their stops read.
async fn holding(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    symbol: &str,
    traders: &[Pubkey],
) -> anyhow::Result<Vec<SampleTrader>> {
    if traders.is_empty() {
        return Ok(Vec::new());
    }
    let data = |v: &serde_json::Value| v["data"][0].as_str().and_then(|d| B64.decode(d).ok());
    let keys: Vec<String> = traders.iter().map(Pubkey::to_string).collect();
    let r = rpc
        .call("getMultipleAccounts", json!([keys, {"encoding": "base64"}]))
        .await?;
    let values = r["value"].as_array().cloned().unwrap_or_default();
    let mut holders = Vec::new();
    for (t, v) in traders.iter().zip(&values) {
        if let Some(d) = data(v)
            && sample_from(*t, &d, None, metadata, symbol).is_some()
        {
            holders.push((*t, d));
        }
    }
    if holders.is_empty() {
        return Ok(Vec::new());
    }
    let co_keys = holders
        .iter()
        .map(|(t, _)| Ok(get_conditional_orders_address(t)?.to_string()))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let r = rpc
        .call(
            "getMultipleAccounts",
            json!([co_keys, {"encoding": "base64"}]),
        )
        .await?;
    let cos = r["value"].as_array().cloned().unwrap_or_default();
    Ok(holders
        .iter()
        .zip(&cos)
        .filter_map(|((t, d), co)| sample_from(*t, d, data(co).as_deref(), metadata, symbol))
        .collect())
}

/// Phoenix's market metadata from `data/exchange/exchange.json`, read once.
pub fn exchange_metadata() -> anyhow::Result<&'static PhoenixMetadata> {
    static METADATA: std::sync::OnceLock<PhoenixMetadata> = std::sync::OnceLock::new();
    if let Some(m) = METADATA.get() {
        return Ok(m);
    }
    let m = crate::executor::metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    Ok(METADATA.get_or_init(|| m))
}

mod app_types {
    use super::{Side, StopKind};
    use crate::app::types as api;

    impl From<Side> for api::Side {
        fn from(s: Side) -> Self {
            match s {
                Side::Long => api::Side::Long,
                Side::Short => api::Side::Short,
            }
        }
    }

    impl StopKind {
        pub fn as_str(self) -> &'static str {
            match self {
                StopKind::StopLoss => "stop_loss",
                StopKind::TakeProfit => "take_profit",
                StopKind::TriggerBelow => "trigger_below",
                StopKind::TriggerAbove => "trigger_above",
            }
        }
    }

    impl From<super::TraderView> for api::TraderView {
        fn from(v: super::TraderView) -> Self {
            api::TraderView {
                trader: v.trader.to_string(),
                owner: v.owner.to_string(),
                pda_index: v.pda_index,
                subaccount: v.subaccount,
                position_authority: v.position_authority.to_string(),
                delegated_to_app: v.delegated_to_app,
                swap_disabled: v.swap_disabled,
                live: false,
                collateral_usdc: Some(v.collateral_usdc),
                positions: v
                    .positions
                    .into_iter()
                    .map(|p| api::PositionView {
                        symbol: p.symbol,
                        side: p.side.into(),
                        base_lots: p.base_lots.unsigned_abs(),
                        size: p.size,
                        mark: p.mark,
                        entry_price: p.entry_price,
                        unrealized_pnl_usdc: p.unrealized_pnl_usdc,
                    })
                    .collect(),
                stops: v
                    .stops
                    .into_iter()
                    .map(|s| api::StopView {
                        symbol: s.symbol,
                        conditional_id: s.conditional_id,
                        trigger_price: s.trigger_price,
                        kind: s.kind.as_str().into(),
                    })
                    .collect(),
                fee_wallet: None,
                stub: false,
            }
        }
    }

    impl From<super::SampleTrader> for api::SampleTrader {
        fn from(s: super::SampleTrader) -> Self {
            api::SampleTrader {
                trader: s.trader.to_string(),
                symbol: s.symbol,
                side: s.side.into(),
                size: s.size,
                has_stop: s.has_stop,
                stub: false,
            }
        }
    }
}

/// Saves a trader account and its conditional-orders account as base64 fixtures under `dir`,
/// named `trader-<first 6>.b64` and `co-<first 6>.b64`.
pub async fn save_fixture(rpc: &SolanaRpc, trader: Pubkey, dir: &str) -> anyhow::Result<()> {
    let short: String = trader.to_string().chars().take(6).collect();
    for (name, key) in [
        ("trader", trader),
        ("co", get_conditional_orders_address(&trader)?),
    ] {
        match crate::chain::account_data(rpc, key).await? {
            Some(d) => {
                let path = format!("{dir}/{name}-{short}.b64");
                std::fs::write(&path, B64.encode(d))?;
                eprintln!("saved {path}");
            }
            None => eprintln!("no {name} account at {key}"),
        }
    }
    Ok(())
}

/// `pao account trader <TRADER>` | `wallet <OWNER>` | `samples [SYMBOL]` | `save <TRADER> [dir]`:
/// print views as JSON, or save fixtures.
pub async fn cli(args: &[String]) -> anyhow::Result<()> {
    let rpc = SolanaRpc::from_env();
    let metadata =
        crate::executor::metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let app_key = crate::delegate::delegate_pubkey(std::path::Path::new("keys")).ok();
    let key = |i: usize| -> anyhow::Result<Pubkey> {
        Ok(args
            .get(i)
            .ok_or_else(|| anyhow::anyhow!("missing address"))?
            .parse()?)
    };
    match args.first().map(String::as_str) {
        Some("trader") => {
            let t = key(1)?;
            let v = read_trader(&rpc, &metadata, t, app_key)
                .await?
                .ok_or_else(|| anyhow::anyhow!("no Phoenix trader account at {t}"))?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Some("wallet") => {
            let v = read_wallet(&rpc, &metadata, key(1)?, app_key).await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Some("samples") => {
            let symbol = args.get(1).map(String::as_str).unwrap_or("SOL");
            let v = sample_traders(&rpc, &metadata, symbol, 10).await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Some("save") => {
            let dir = args.get(2).map(String::as_str).unwrap_or("data/accounts");
            save_fixture(&rpc, key(1)?, dir).await?;
        }
        _ => anyhow::bail!(
            "usage: pao account trader <TRADER> | pao account wallet <OWNER> | \
             pao account samples [SYMBOL] | pao account save <TRADER> [dir]"
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = env!("CARGO_MANIFEST_DIR");

    fn fixture(name: &str) -> Vec<u8> {
        let text = std::fs::read_to_string(format!("{ROOT}/../../data/accounts/{name}.b64"))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        B64.decode(text.trim()).unwrap()
    }

    fn metadata() -> PhoenixMetadata {
        crate::executor::metadata_from_json(
            &std::fs::read(format!("{ROOT}/../../data/exchange/exchange.json")).unwrap(),
        )
        .unwrap()
    }

    fn key(s: &str) -> Pubkey {
        s.parse().unwrap()
    }

    const BUILDER_TRADER: &str = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh";
    const TEMI: &str = "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8";
    const PHOENIX_APP_KEY: &str = "2sXoHiAbH3NSw19YcF2U8tsSPayRMgSTqH4LGXK2qx4v";

    fn builder(name: &str, app_key: Option<Pubkey>) -> TraderView {
        trader_view(
            key(BUILDER_TRADER),
            &fixture(name),
            None,
            &metadata(),
            &BTreeMap::new(),
            app_key,
            7,
        )
        .unwrap()
    }

    #[test]
    fn an_owner_held_account_is_not_delegated_and_has_swaps_disabled() {
        let v = builder("builder-trader-27M9Ac-ours", Some(key(PHOENIX_APP_KEY)));
        assert_eq!(v.owner, key(TEMI));
        assert_eq!(v.position_authority, key(TEMI));
        assert_eq!((v.pda_index, v.subaccount), (0, 0));
        assert!(!v.delegated_to_app);
        assert!(v.swap_disabled);
        assert_eq!(v.collateral_usdc, 0.0);
        assert!(v.positions.is_empty() && v.stops.is_empty());
    }

    #[test]
    fn delegated_to_app_compares_the_position_authority_with_the_app_key() {
        let name = "builder-trader-27M9Ac-ours-after-app-signin";
        let v = builder(name, Some(key(PHOENIX_APP_KEY)));
        assert_eq!(v.position_authority, key(PHOENIX_APP_KEY));
        assert!(v.delegated_to_app);
        assert!(!v.swap_disabled);
        assert!(!builder(name, Some(key(TEMI))).delegated_to_app);
        assert!(!builder(name, None).delegated_to_app);
    }

    #[test]
    fn serializes_to_the_contracts_field_names() {
        let v = builder("builder-trader-27M9Ac-ours", None);
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(
            j,
            json!({
                "trader": BUILDER_TRADER,
                "owner": TEMI,
                "pda_index": 0,
                "subaccount": 0,
                "position_authority": TEMI,
                "delegated_to_app": false,
                "swap_disabled": true,
                "collateral_usdc": 0.0,
                "positions": [],
                "stops": [],
                "unknown_assets": [],
                "slot": 7,
            })
        );
    }

    fn scouted(short: &str, full: &str, marks: &[(&str, f64)]) -> TraderView {
        let marks = marks.iter().map(|(s, m)| (s.to_string(), *m)).collect();
        trader_view(
            key(full),
            &fixture(&format!("trader-{short}")),
            Some(&fixture(&format!("co-{short}"))),
            &metadata(),
            &marks,
            None,
            0,
        )
        .unwrap()
    }

    #[test]
    fn a_long_with_a_stop_loss() {
        let v = scouted(
            "4jFc9m",
            "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF",
            &[("SOL", 60.0)],
        );
        assert_eq!(v.owner, key("96GLv8FHdDH1UbkkqBwwqMi3j5duydiRZLr9WkmTPDEZ"));
        assert_eq!(
            v.position_authority,
            key("GQXd1bi9cQzBogjPxXGfc1PMWEDfEBmhwRCoTSDHeW1d")
        );
        assert!(v.swap_disabled);
        assert_eq!(v.collateral_usdc, 25.793414);
        let [p] = v.positions.as_slice() else {
            panic!("{:?}", v.positions)
        };
        assert_eq!(
            (p.symbol.as_str(), p.side, p.base_lots),
            ("SOL", Side::Long, 83)
        );
        assert_eq!(p.size, 0.83);
        assert_eq!(p.mark, Some(60.0));
        assert_eq!(p.entry_price.map(|e| (e * 100.0).round()), Some(5984.0));
        // 0.83 * (60.00 - 59.84)
        assert_eq!(
            p.unrealized_pnl_usdc.map(|u| (u * 1e4).round()),
            Some(1328.0)
        );
        assert_eq!(
            v.stops,
            [StopView {
                symbol: "SOL".into(),
                conditional_id: 1,
                trigger_price: 35.44,
                kind: StopKind::StopLoss,
            }]
        );
    }

    #[test]
    fn a_short_with_both_legs_and_a_market_without_a_mark() {
        let v = scouted(
            "aABWRc",
            "aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB",
            &[("SOL", 58.0)],
        );
        let sol = &v.positions[0];
        assert_eq!(
            (sol.symbol.as_str(), sol.side, sol.base_lots),
            ("SOL", Side::Short, -638)
        );
        // 6.38 * (59.14 - 58.00)
        assert_eq!(
            sol.unrealized_pnl_usdc.map(|u| (u * 1e4).round()),
            Some(72732.0)
        );
        let btc = v.positions.iter().find(|p| p.symbol == "BTC").unwrap();
        assert_eq!(
            (btc.side, btc.base_lots, btc.mark),
            (Side::Short, -68, None)
        );
        assert_eq!(btc.unrealized_pnl_usdc, None);
        assert!(btc.entry_price.is_some());
        let sol_stops: Vec<_> = v
            .stops
            .iter()
            .filter(|s| s.symbol == "SOL")
            .map(|s| (s.conditional_id, s.trigger_price, s.kind))
            .collect();
        assert_eq!(
            sol_stops,
            [
                (1, 53.0, StopKind::TakeProfit),
                (1, 63.0, StopKind::StopLoss)
            ]
        );
    }

    #[test]
    fn a_leg_on_a_flat_market_only_says_its_direction() {
        // A flat account paired with the long's conditional orders.
        let v = trader_view(
            key("4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF"),
            &fixture("builder-trader-27M9Ac-ours"),
            Some(&fixture("co-4jFc9m")),
            &metadata(),
            &BTreeMap::new(),
            None,
            0,
        )
        .unwrap();
        assert!(v.positions.is_empty());
        assert_eq!(
            v.stops
                .iter()
                .map(|s| (s.conditional_id, s.kind))
                .collect::<Vec<_>>(),
            [(1, StopKind::TriggerBelow)]
        );
    }

    #[test]
    fn a_delegated_trader_with_a_position_is_a_sample() {
        let trader = key("4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF");
        let data = fixture("trader-4jFc9m");
        let co = fixture("co-4jFc9m");
        assert_eq!(
            sample_from(trader, &data, Some(&co), &metadata(), "sol"),
            Some(SampleTrader {
                trader,
                symbol: "SOL".into(),
                side: Side::Long,
                size: 0.83,
                has_stop: true,
            })
        );
        let no_stop = sample_from(trader, &data, None, &metadata(), "SOL").unwrap();
        assert!(!no_stop.has_stop);
        assert_eq!(
            sample_from(trader, &data, Some(&co), &metadata(), "BTC"),
            None
        );
    }

    /// Accounts by address (`None`: no such account) and trader headers, as a JSON-RPC server.
    #[derive(Default)]
    struct FakeRpc {
        accounts: BTreeMap<String, Option<Vec<u8>>>,
        headers: Vec<(String, Vec<u8>)>,
        scans: usize,
    }

    type Fake = std::sync::Arc<std::sync::Mutex<FakeRpc>>;

    async fn fake_rpc(fake: Fake) -> SolanaRpc {
        async fn call(
            axum::extract::State(fake): axum::extract::State<Fake>,
            axum::Json(req): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let mut f = fake.lock().unwrap();
            let p = &req["params"];
            let enc = |d: &[u8]| json!({ "data": [B64.encode(d), "base64"] });
            let result = match req["method"].as_str().unwrap() {
                "getProgramAccounts" => {
                    f.scans += 1;
                    let off = p[1]["dataSlice"]["offset"].as_u64().unwrap() as usize;
                    let len = p[1]["dataSlice"]["length"].as_u64().unwrap() as usize;
                    json!(
                        f.headers
                            .iter()
                            .map(
                                |(k, d)| json!({ "pubkey": k, "account": enc(&d[off..off + len]) })
                            )
                            .collect::<Vec<_>>()
                    )
                }
                "getMultipleAccounts" => json!({ "value": p[0].as_array().unwrap().iter().map(|k| {
                    f.accounts.get(k.as_str().unwrap()).cloned().flatten().map_or(serde_json::Value::Null, |d| enc(&d))
                }).collect::<Vec<_>>() }),
                m => panic!("unexpected {m}"),
            };
            axum::Json(json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
        }
        let app = axum::Router::new()
            .route("/", axum::routing::post(call))
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        SolanaRpc::new(url)
    }

    const SAMPLE: &str = "4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF";

    /// The chain with 4jFc9m's header; its accounts only if `open`.
    fn chain(open: bool) -> Fake {
        let trader = fixture("trader-4jFc9m");
        let co = get_conditional_orders_address(&key(SAMPLE))
            .unwrap()
            .to_string();
        let mut f = FakeRpc {
            headers: vec![(SAMPLE.into(), trader.clone())],
            ..FakeRpc::default()
        };
        if open {
            f.accounts.insert(SAMPLE.into(), Some(trader));
            f.accounts.insert(co, Some(fixture("co-4jFc9m")));
        }
        std::sync::Arc::new(std::sync::Mutex::new(f))
    }

    fn listed(v: &[SampleTrader]) -> Vec<String> {
        v.iter().map(|s| s.trader.to_string()).collect()
    }

    #[tokio::test]
    async fn a_listed_trader_whose_position_closed_is_dropped_without_a_rescan() {
        let fake = chain(true);
        let rpc = fake_rpc(fake.clone()).await;
        let samples = Samples::new(SAMPLE_TTL, std::time::Duration::ZERO);
        let first = samples.get(&rpc, &metadata(), "SOL", 10).await.unwrap();
        assert_eq!(listed(&first), [SAMPLE]);
        assert!(first[0].has_stop);
        fake.lock().unwrap().accounts.insert(SAMPLE.into(), None);
        let then = samples.get(&rpc, &metadata(), "SOL", 10).await.unwrap();
        assert_eq!(listed(&then), Vec::<String>::new());
        assert_eq!(fake.lock().unwrap().scans, 1);
    }

    #[tokio::test]
    async fn a_refresh_scans_again_and_requests_serve_its_list() {
        let fake = chain(false);
        let rpc = fake_rpc(fake.clone()).await;
        let samples = Samples::new(SAMPLE_TTL, SAMPLE_TTL);
        let none = samples.get(&rpc, &metadata(), "sol", 10).await.unwrap();
        assert_eq!(listed(&none), Vec::<String>::new());
        *fake.lock().unwrap() = std::mem::take(&mut *chain(true).lock().unwrap());
        let cached = samples.get(&rpc, &metadata(), "SOL", 10).await.unwrap();
        assert_eq!(listed(&cached), Vec::<String>::new());
        assert_eq!(fake.lock().unwrap().scans, 0);
        samples.refresh(&rpc, &metadata(), "SOL", 10).await.unwrap();
        let fresh = samples.get(&rpc, &metadata(), "SOL", 10).await.unwrap();
        assert_eq!(listed(&fresh), [SAMPLE]);
        assert_eq!(fake.lock().unwrap().scans, 1);
    }

    #[test]
    fn an_account_its_owner_trades_is_not_a_sample() {
        let owner_held = fixture("builder-trader-27M9Ac-ours");
        assert_eq!(
            sample_from(key(BUILDER_TRADER), &owner_held, None, &metadata(), "SOL"),
            None
        );
    }

    #[test]
    fn converts_to_the_apps_trader_view_with_the_contract_fields() {
        let v = scouted(
            "aABWRc",
            "aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB",
            &[("SOL", 58.0)],
        );
        let j = serde_json::to_value(crate::app::types::TraderView::from(v)).unwrap();
        assert_eq!(j["trader"], "aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB");
        assert_eq!(j["collateral_usdc"], 89.425594);
        assert_eq!(j.get("stub"), None);
        assert_eq!(
            j["positions"][0],
            json!({
                "symbol": "SOL",
                "side": "short",
                "base_lots": 638,
                "size": 6.38,
                "mark": 58.0,
                "entry_price": j["positions"][0]["entry_price"],
                "unrealized_pnl_usdc": j["positions"][0]["unrealized_pnl_usdc"],
            })
        );
        assert_eq!(
            j["stops"][0],
            json!({"symbol": "SOL", "conditional_id": 1, "trigger_price": 53.0, "kind": "take_profit"})
        );
    }
}
