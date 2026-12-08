//! Flight builder fees: the formula, a calculator at Phoenix's listed taker fee, a ledger of
//! the builder fees simulated fills paid, and our builder's state as it is on chain.

use std::collections::BTreeMap;

use phoenix_rise::events::MarketEvent;
use phoenix_rise::math::MarketCalculator;
use phoenix_rise::math::quantities::{BaseLots, QuoteLots};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use solana_pubkey::Pubkey;

use crate::executor::Simulation;
use crate::register::{FEE_BPS, FLIGHT, fee_bps, pinned_builder_state, pinned_trader_account};
use crate::rpc::SolanaRpc;

const BPS: u64 = 10_000;

/// Flight's builder fee on a fill: `FEE_BPS` of the proceeds after Phoenix's fee, rounded
/// down. Measured in simulation (README, "Business model").
pub fn builder_fee_quote_lots(quote_lots: u64, phoenix_fee_quote_lots: u64) -> u64 {
    let proceeds = u128::from(quote_lots.saturating_sub(phoenix_fee_quote_lots));
    u64::try_from(proceeds * u128::from(FEE_BPS) / u128::from(BPS)).expect("below quote_lots")
}

/// Phoenix's listed taker fee for `symbol` in a saved `/v1/exchange` snapshot
/// (`data/exchange/snapshot.json`), as a fraction (0.00035 is 3.5 bps).
pub fn taker_fee_rate(snapshot: &[u8], symbol: &str) -> anyhow::Result<f64> {
    let v: Value = serde_json::from_slice(snapshot)?;
    let market = v["markets"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("snapshot has no markets"))?
        .iter()
        .find(|m| m["symbol"].as_str() == Some(symbol))
        .ok_or_else(|| anyhow::anyhow!("{symbol} is not in the snapshot"))?;
    market["takerFee"]
        .as_f64()
        .filter(|r| (0.0..1.0).contains(r))
        .ok_or_else(|| anyhow::anyhow!("{symbol} has no takerFee in the snapshot"))
}

/// Every market's listed taker fee in the snapshot, by symbol.
pub fn taker_fee_rates(snapshot: &[u8]) -> anyhow::Result<BTreeMap<String, f64>> {
    let v: Value = serde_json::from_slice(snapshot)?;
    Ok(v["markets"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("snapshot has no markets"))?
        .iter()
        .filter_map(|m| {
            let rate = m["takerFee"].as_f64().filter(|r| (0.0..1.0).contains(r))?;
            Some((m["symbol"].as_str()?.to_string(), rate))
        })
        .collect())
}

/// What closing `volume_usdc` of taker volume would pay, at a listed taker fee.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Estimate {
    pub volume_usdc: f64,
    pub phoenix_taker_fee_bps: f64,
    pub phoenix_fee_usdc: f64,
    pub builder_fee_bps: u64,
    pub builder_fee_usdc: f64,
}

/// [`builder_fee_quote_lots`] in USDC for `volume_usdc`, with Phoenix's fee at
/// `taker_fee_rate` (from [`taker_fee_rate`]). A trader account can carry a taker fee
/// override (`taker_fee_override_multiplier`), so a real fill's Phoenix fee can differ.
pub fn estimate(volume_usdc: f64, taker_fee_rate: f64) -> Estimate {
    let volume = volume_usdc.max(0.0);
    let phoenix = volume * taker_fee_rate;
    Estimate {
        volume_usdc: volume,
        phoenix_taker_fee_bps: taker_fee_rate * BPS as f64,
        phoenix_fee_usdc: phoenix,
        builder_fee_bps: FEE_BPS,
        builder_fee_usdc: (volume - phoenix) * FEE_BPS as f64 / BPS as f64,
    }
}

/// One simulated fill, in the shape of the API's `sim` event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub lots: u64,
    pub avg_price: f64,
    pub quote_usdc: f64,
    pub phoenix_fee_usdc: f64,
    pub builder_fee_usdc: f64,
}

/// A fill in quote lots, as the simulation's Phoenix events report it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FillLots {
    pub base_lots: u64,
    pub quote_lots: u64,
    pub phoenix_fee_quote_lots: u64,
    /// What the trader's account sent to the builder's trader account: Flight's builder fee.
    pub builder_fee_quote_lots: u64,
}

impl FillLots {
    /// `trader_account`'s fills in `sim` summed, with what it paid `builder`, or `None` if
    /// the simulation failed or nothing filled.
    pub fn from_simulation(
        sim: &Simulation,
        trader_account: Pubkey,
        builder: Pubkey,
    ) -> Option<Self> {
        if sim.err.is_some() {
            return None;
        }
        Self::from_events(&sim.events, trader_account, builder)
    }

    pub fn from_events(
        events: &[MarketEvent],
        trader_account: Pubkey,
        builder: Pubkey,
    ) -> Option<Self> {
        let me = trader_account.to_bytes();
        let builder_account = pinned_trader_account(builder).to_bytes();
        let mut f = Self::default();
        for e in events {
            match e {
                MarketEvent::TradeSummary(t) if t.trader == me => {
                    f.base_lots += t.base_lots_filled.as_inner();
                    f.quote_lots += t.quote_lots_filled.as_inner();
                    f.phoenix_fee_quote_lots += t.fee_in_quote_lots.as_inner();
                }
                MarketEvent::TraderCollateralTransferred(t)
                    if t.src_trader == me && t.dst_trader == builder_account =>
                {
                    f.builder_fee_quote_lots += t.amount.as_inner();
                }
                _ => {}
            }
        }
        (f.base_lots > 0).then_some(f)
    }

    pub fn to_fill(self, calc: &MarketCalculator) -> Fill {
        let usd = |q: u64| calc.quote_lots_to_usd(QuoteLots::new(q));
        Fill {
            lots: self.base_lots,
            avg_price: calc.price_from_lots(
                BaseLots::new(self.base_lots),
                QuoteLots::new(self.quote_lots),
            ),
            quote_usdc: usd(self.quote_lots),
            phoenix_fee_usdc: usd(self.phoenix_fee_quote_lots),
            builder_fee_usdc: usd(self.builder_fee_quote_lots),
        }
    }
}

/// A simulated fill attributed to an order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LedgerEntry {
    pub order_id: String,
    pub trader: String,
    /// The demo session the fill came from; `None` for a live order.
    pub session: Option<String>,
    pub symbol: String,
    pub ts_ms: u64,
    pub fill: Fill,
}

/// Builder fees one order's simulated fills paid.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct OrderFees {
    pub fills: u32,
    pub quote_usdc: f64,
    pub phoenix_fee_usdc: f64,
    pub builder_fee_usdc: f64,
}

/// The simulated fills, totalled overall and per order, keeping the last [`Ledger::KEPT`] for
/// display. Nothing here was sent: each fill is what a `simulateTransaction` against mainnet
/// reported.
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    recent: std::collections::VecDeque<LedgerEntry>,
    fills: usize,
    builder_fees_usdc: f64,
    by_order: BTreeMap<String, OrderFees>,
}

impl Ledger {
    pub const KEPT: usize = 500;

    pub fn record(&mut self, entry: LedgerEntry) {
        self.fills += 1;
        self.builder_fees_usdc += entry.fill.builder_fee_usdc;
        let o = self.by_order.entry(entry.order_id.clone()).or_default();
        o.fills += 1;
        o.quote_usdc += entry.fill.quote_usdc;
        o.phoenix_fee_usdc += entry.fill.phoenix_fee_usdc;
        o.builder_fee_usdc += entry.fill.builder_fee_usdc;
        if self.recent.len() == Self::KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(entry);
    }

    /// The last [`Ledger::KEPT`] fills, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = &LedgerEntry> {
        self.recent.iter()
    }

    pub fn fills(&self) -> usize {
        self.fills
    }

    pub fn simulated_builder_fees_usdc(&self) -> f64 {
        self.builder_fees_usdc
    }

    pub fn by_order(&self) -> &BTreeMap<String, OrderFees> {
        &self.by_order
    }
}

/// Our Flight builder as it is on chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BuilderStatus {
    pub builder: String,
    pub builder_state: String,
    /// `builder_state` exists and is owned by Flight.
    pub registered: bool,
    pub fee_bps: Option<u64>,
    pub trader_account: String,
    pub trader_account_exists: bool,
    /// The builder's trader account allows deposits (`CAN_DEPOSIT`): Flight pays the builder
    /// fee into it, and Phoenix refuses the deposit without it.
    pub can_deposit: Option<bool>,
    /// Why the trader account couldn't be read, if it exists but didn't parse.
    pub trader_account_error: Option<String>,
    /// Registered, at our fee, and able to take the fee: a fill can pay this builder.
    pub onboarded: bool,
}

impl BuilderStatus {
    /// From the two accounts as read: `builder_state` with its owner, and the trader
    /// account's data (`None`: no account).
    pub fn from_accounts(
        builder: Pubkey,
        builder_state: Option<(Pubkey, &[u8])>,
        trader_account: Option<&[u8]>,
    ) -> Self {
        let registered = builder_state.is_some_and(|(owner, _)| owner == FLIGHT);
        let fee = builder_state
            .filter(|_| registered)
            .and_then(|(_, d)| fee_bps(d));
        let read = trader_account.map(crate::chain::can_receive_fees);
        let can_deposit = read.as_ref().and_then(|r| r.as_ref().ok().copied());
        let trader_account_error = read.and_then(|r| r.err().map(|e| e.to_string()));
        Self {
            builder: builder.to_string(),
            builder_state: pinned_builder_state(builder).to_string(),
            registered,
            fee_bps: fee,
            trader_account: pinned_trader_account(builder).to_string(),
            trader_account_exists: trader_account.is_some(),
            can_deposit,
            trader_account_error,
            onboarded: registered && fee == Some(FEE_BPS) && can_deposit == Some(true),
        }
    }
}

/// Reads `builder`'s `builder_state` and its trader account at pda 0 from chain.
pub async fn builder_status(rpc: &SolanaRpc, builder: Pubkey) -> anyhow::Result<BuilderStatus> {
    let keys = [
        pinned_builder_state(builder),
        pinned_trader_account(builder),
    ];
    let r = rpc
        .call(
            "getMultipleAccounts",
            json!([
                keys.iter().map(Pubkey::to_string).collect::<Vec<_>>(),
                {"encoding": "base64", "commitment": "confirmed"}
            ]),
        )
        .await?;
    let read = |v: &Value| -> anyhow::Result<Option<(Pubkey, Vec<u8>)>> {
        if v.is_null() {
            return Ok(None);
        }
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD
            .decode(v["data"][0].as_str().unwrap_or_default())?;
        Ok(Some((
            v["owner"].as_str().unwrap_or_default().parse()?,
            data,
        )))
    };
    let values = r["value"]
        .as_array()
        .filter(|v| v.len() == 2)
        .ok_or_else(|| anyhow::anyhow!("getMultipleAccounts: unexpected value"))?;
    let state = read(&values[0])?;
    let trader = read(&values[1])?;
    Ok(BuilderStatus::from_accounts(
        builder,
        state.as_ref().map(|(o, d)| (*o, d.as_slice())),
        trader.as_ref().map(|(_, d)| d.as_slice()),
    ))
}

/// The API's `GET /api/fees` body.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FeesView {
    pub builder: String,
    pub onboarded: bool,
    pub status: Option<BuilderStatus>,
    pub simulated_builder_fees_usdc: f64,
    /// How many simulated fills the ledger holds.
    pub fills: usize,
    pub by_order: BTreeMap<String, OrderFees>,
    pub entries: Vec<LedgerEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Estimate>,
}

impl FeesView {
    /// `status` is `None` when the chain read failed: then the builder counts as not onboarded.
    pub fn new(builder: Pubkey, status: Option<BuilderStatus>, ledger: &Ledger) -> Self {
        Self {
            builder: builder.to_string(),
            onboarded: status.as_ref().is_some_and(|s| s.onboarded),
            status,
            simulated_builder_fees_usdc: ledger.simulated_builder_fees_usdc(),
            fills: ledger.fills(),
            by_order: ledger.by_order().clone(),
            entries: ledger.entries().cloned().collect(),
            estimate: None,
        }
    }
}

/// Our builder's [`BuilderStatus`], read from chain at most once a minute (every 10 s after a
/// failed read). Without an RPC it reads nothing and the builder counts as not onboarded.
pub struct StatusCache {
    rpc: Option<SolanaRpc>,
    builder: Pubkey,
    last: tokio::sync::Mutex<Option<(std::time::Instant, Option<BuilderStatus>)>>,
}

impl StatusCache {
    pub fn new(rpc: Option<SolanaRpc>, builder: Pubkey) -> Self {
        Self {
            rpc,
            builder,
            last: tokio::sync::Mutex::new(None),
        }
    }

    pub async fn get(&self) -> Option<BuilderStatus> {
        let rpc = self.rpc.as_ref()?;
        let mut last = self.last.lock().await;
        if let Some((at, status)) = &*last {
            let ttl = if status.is_some() { 60 } else { 10 };
            if at.elapsed() < std::time::Duration::from_secs(ttl) {
                return status.clone();
            }
        }
        // The RPC client retries for up to about a minute: don't hold the API that long.
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            builder_status(rpc, self.builder),
        )
        .await
        .ok()
        .and_then(Result::ok);
        *last = Some((std::time::Instant::now(), status.clone()));
        status
    }
}

const USAGE: &str = "usage: pao fees [--volume USDC] [--symbol SOL] [--builder PUBKEY]";

/// `pao fees`: our builder's on-chain state, and what a volume would pay at Phoenix's listed
/// taker fee. Reads only.
pub async fn run(argv: Vec<String>) -> anyhow::Result<()> {
    let mut volume = 100_000.0;
    let mut symbol = "SOL".to_string();
    let mut builder = crate::executor::our_builder();
    let mut it = argv.into_iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"));
        match a.as_str() {
            "--volume" => volume = value()?.replace(['_', ','], "").parse()?,
            "--symbol" => symbol = value()?.to_uppercase(),
            "--builder" => builder = value()?.parse()?,
            _ => anyhow::bail!("{USAGE}"),
        }
    }
    let rate = taker_fee_rate(&std::fs::read("data/exchange/snapshot.json")?, &symbol)?;
    let e = estimate(volume, rate);
    println!("builder {builder}");
    match builder_status(&SolanaRpc::from_env(), builder).await {
        Ok(s) => println!(
            "  builder_state {}: {}, fee_bps {}\n  trader account {}: {}, CAN_DEPOSIT {}\n  {}",
            s.builder_state,
            if s.registered {
                "owned by Flight"
            } else {
                "missing or not Flight's"
            },
            s.fee_bps.map_or("none".into(), |b| b.to_string()),
            s.trader_account,
            if s.trader_account_exists {
                "exists"
            } else {
                "missing"
            },
            s.can_deposit.map_or("unknown".into(), |c| c.to_string()),
            if s.onboarded {
                "onboarded: a fill can pay this builder".to_string()
            } else {
                "not onboarded: a fill paying this builder fails in simulation".to_string()
            }
        ),
        Err(err) => println!("  chain read failed: {err}"),
    }
    println!(
        "estimate for {:.2} USDC of {symbol} taker volume, at Phoenix's listed taker fee {:.2} bps \
         (data/exchange/snapshot.json):\n  Phoenix fee {:.4} USDC, builder fee {:.4} USDC ({} bps of proceeds after Phoenix's fee)\n  \
         a trader with a taker fee override pays a different Phoenix fee, which moves the builder fee slightly",
        e.volume_usdc,
        e.phoenix_taker_fee_bps,
        e.phoenix_fee_usdc,
        e.builder_fee_usdc,
        e.builder_fee_bps
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readme_measured_close() {
        assert_eq!(builder_fee_quote_lots(1_042_411_600, 328_360), 521_041);
    }

    #[test]
    fn fee_is_on_proceeds_after_phoenix_not_gross() {
        assert_eq!(builder_fee_quote_lots(1_042_411_600, 0), 521_205);
        assert_eq!(builder_fee_quote_lots(1_999, 0), 0);
        assert_eq!(builder_fee_quote_lots(2_000, 0), 1);
        assert_eq!(builder_fee_quote_lots(100, 200), 0);
        assert_eq!(builder_fee_quote_lots(u64::MAX, 0), u64::MAX / 2000);
    }

    fn snapshot() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/exchange/snapshot.json"
        ))
        .unwrap()
    }

    #[test]
    fn taker_fee_comes_from_the_snapshot() {
        let s = snapshot();
        assert_eq!(taker_fee_rate(&s, "SOL").unwrap(), 0.00035);
        assert_eq!(taker_fee_rate(&s, "EURUSD").unwrap(), 0.000035);
        assert!(taker_fee_rate(&s, "NOPE").is_err());
    }

    #[test]
    fn taker_fee_map_has_every_market() {
        let rates = taker_fee_rates(&snapshot()).unwrap();
        assert_eq!(rates["SOL"], 0.00035);
        assert_eq!(rates["USDJPY"], 0.000035);
        assert!(rates.len() > 100);
    }

    #[test]
    fn estimate_matches_the_formula() {
        let e = estimate(1_000_000.0, 0.00035);
        assert_eq!(e.phoenix_fee_usdc, 350.0);
        assert!((e.builder_fee_usdc - 499.825).abs() < 1e-9);
        assert!((e.phoenix_taker_fee_bps - 3.5).abs() < 1e-9);
        assert_eq!(e.builder_fee_bps, 5);
        assert_eq!(estimate(-5.0, 0.00035).builder_fee_usdc, 0.0);
    }

    fn account(name: &str) -> Vec<u8> {
        use base64::Engine as _;
        let b64 = std::fs::read_to_string(format!(
            "{}/../../data/accounts/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .unwrap()
    }

    fn builder_state_with_fee(bps: u64) -> Vec<u8> {
        let mut d = vec![0u8; 216];
        d[80..88].copy_from_slice(&bps.to_le_bytes());
        d
    }

    #[test]
    fn our_builder_is_registered_but_not_onboarded() {
        let ours = crate::executor::our_builder();
        let state = builder_state_with_fee(5);
        for saved in [
            "builder-trader-27M9Ac-ours.b64",
            "builder-trader-27M9Ac-ours-after-app-signin.b64",
        ] {
            let trader = account(saved);
            let s = BuilderStatus::from_accounts(ours, Some((FLIGHT, &state)), Some(&trader));
            assert!(s.registered, "{saved}");
            assert_eq!(s.fee_bps, Some(5));
            assert_eq!(s.can_deposit, Some(false), "{saved}");
            assert!(!s.onboarded, "{saved}");
        }
    }

    #[test]
    fn a_builder_that_can_take_deposits_is_onboarded() {
        let stand_in = crate::executor::stand_in_builder();
        let state = builder_state_with_fee(5);
        let trader = account("builder-trader-8yg2JR-stand-in.b64");
        let s = BuilderStatus::from_accounts(stand_in, Some((FLIGHT, &state)), Some(&trader));
        assert_eq!(s.can_deposit, Some(true));
        assert!(s.onboarded);

        let other = BuilderStatus::from_accounts(
            stand_in,
            Some((FLIGHT, &builder_state_with_fee(10))),
            Some(&trader),
        );
        assert!(!other.onboarded, "a different fee");
        let not_flight = BuilderStatus::from_accounts(
            stand_in,
            Some((crate::register::SYSTEM, &state)),
            Some(&trader),
        );
        assert!(!not_flight.registered && !not_flight.onboarded);
        assert_eq!(not_flight.fee_bps, None);
        let garbage = BuilderStatus::from_accounts(stand_in, Some((FLIGHT, &state)), Some(&[1, 2]));
        assert_eq!(garbage.can_deposit, None);
        assert!(garbage.trader_account_error.is_some() && !garbage.onboarded);
        let missing = BuilderStatus::from_accounts(stand_in, None, None);
        assert!(!missing.registered && !missing.trader_account_exists && !missing.onboarded);
        assert_eq!(missing.can_deposit, None);
    }

    fn trade(trader: [u8; 32], base: u64, quote: u64, fee: u64) -> MarketEvent {
        use phoenix_rise::events::market_events::{
            BaseLots, QuoteLots, Side, SignedBaseLots, SignedQuoteLots, SignedQuoteLotsPerBaseLot,
            TradeSummaryEvent,
        };
        MarketEvent::TradeSummary(TradeSummaryEvent {
            trader,
            trade_sequence_number: 0,
            prev_trade_sequence_number_slot: 0,
            side: Side::Ask,
            base_lots_filled: BaseLots::new(base),
            quote_lots_filled: QuoteLots::new(quote),
            fee_in_quote_lots: QuoteLots::new(fee),
            base_lot_position: SignedBaseLots::new(0),
            virtual_quote_lot_position: SignedQuoteLots::new(0),
            quote_lot_collateral: SignedQuoteLots::new(0),
            cumulative_funding_snapshot: SignedQuoteLotsPerBaseLot::new(0),
        })
    }

    fn transfer(src: [u8; 32], dst: [u8; 32], amount: u64) -> MarketEvent {
        use phoenix_rise::events::market_events::{
            QuoteLots, SignedQuoteLots, TraderCollateralTransferredEvent,
        };
        MarketEvent::TraderCollateralTransferred(TraderCollateralTransferredEvent {
            authority: src,
            amount: QuoteLots::new(amount),
            src_trader: src,
            src_trader_sequence_number: 0,
            src_trader_prev_sequence_number_slot: 0,
            src_trader_new_collateral_balance: SignedQuoteLots::new(0),
            dst_trader: dst,
            dst_trader_sequence_number: 0,
            dst_trader_prev_sequence_number_slot: 0,
            dst_trader_new_collateral_balance: SignedQuoteLots::new(0),
        })
    }

    #[test]
    fn a_fill_sums_our_trades_and_our_transfers_only() {
        let me = Pubkey::new_from_array([1; 32]);
        let other = [2u8; 32];
        let builder = crate::executor::stand_in_builder();
        let builder_account = pinned_trader_account(builder).to_bytes();
        let events = [
            trade(me.to_bytes(), 1_000, 600_000_000, 189_000),
            trade(other, 5_000, 999, 9),
            trade(me.to_bytes(), 811, 442_411_600, 139_360),
            transfer(me.to_bytes(), builder_account, 521_041),
            transfer(me.to_bytes(), other, 1_000),
            transfer(other, builder_account, 7),
        ];
        let f = FillLots::from_events(&events, me, builder).unwrap();
        assert_eq!(
            f,
            FillLots {
                base_lots: 1_811,
                quote_lots: 1_042_411_600,
                phoenix_fee_quote_lots: 328_360,
                builder_fee_quote_lots: 521_041,
            }
        );
        assert_eq!(
            builder_fee_quote_lots(f.quote_lots, f.phoenix_fee_quote_lots),
            f.builder_fee_quote_lots
        );
        assert_eq!(FillLots::from_events(&events[1..2], me, builder), None);

        let meta = crate::executor::metadata_from_json(
            &std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../data/exchange/exchange.json"
            ))
            .unwrap(),
        )
        .unwrap();
        let fill = f.to_fill(meta.get_market_calculator("SOL").unwrap());
        assert_eq!(fill.lots, 1_811);
        assert!((fill.quote_usdc - 1042.4116).abs() < 1e-9);
        assert!((fill.phoenix_fee_usdc - 0.32836).abs() < 1e-9);
        assert!((fill.builder_fee_usdc - 0.521041).abs() < 1e-9);
        assert!((fill.avg_price - 57.5600).abs() < 0.0001);
    }

    fn fill(builder: f64) -> Fill {
        Fill {
            lots: 10,
            avg_price: 100.0,
            quote_usdc: 1000.0,
            phoenix_fee_usdc: 0.35,
            builder_fee_usdc: builder,
        }
    }

    fn entry(order: &str, builder: f64) -> LedgerEntry {
        LedgerEntry {
            order_id: order.into(),
            trader: "t".into(),
            session: None,
            symbol: "SOL".into(),
            ts_ms: 2,
            fill: fill(builder),
        }
    }

    #[test]
    fn the_ledger_keeps_the_last_entries_and_totals_them_all() {
        let mut l = Ledger::default();
        for i in 0..=Ledger::KEPT {
            l.record(entry(&format!("o{}", i % 2), 0.5));
        }
        assert_eq!(l.fills(), 501);
        assert_eq!(l.simulated_builder_fees_usdc(), 250.5);
        assert_eq!(l.by_order()["o0"].fills, 251);
        assert_eq!(l.entries().count(), 500);
        assert_eq!(l.entries().next().unwrap().order_id, "o1");
    }

    #[test]
    fn an_empty_ledger_totals_zero_not_negative_zero() {
        let v = serde_json::to_string(&FeesView::new(
            crate::executor::our_builder(),
            None,
            &Ledger::default(),
        ))
        .unwrap();
        assert!(v.contains(r#""simulated_builder_fees_usdc":0.0"#), "{v}");
    }

    #[test]
    fn ledger_totals_per_order_and_overall() {
        let mut l = Ledger::default();
        l.record(entry("a", 0.5));
        l.record(entry("b", 0.25));
        l.record(entry("a", 0.125));
        assert_eq!(l.simulated_builder_fees_usdc(), 0.875);
        let by = l.by_order();
        assert_eq!(by["a"].fills, 2);
        assert_eq!(by["a"].builder_fee_usdc, 0.625);
        assert_eq!(by["a"].quote_usdc, 2000.0);
        assert_eq!(by["b"].fills, 1);

        let v =
            serde_json::to_value(FeesView::new(crate::executor::our_builder(), None, &l)).unwrap();
        assert_eq!(v["onboarded"], false);
        assert_eq!(v["simulated_builder_fees_usdc"], 0.875);
        assert_eq!(v["fills"], 3);
        assert_eq!(v["entries"][0]["fill"]["builder_fee_usdc"], 0.5);
        assert_eq!(v["by_order"]["a"]["fills"], 2);
    }
}
