//! `pao liqguard`: the liquidation buffer and the funding guard on a real trader, in shadow
//! mode. Margin and funding are Phoenix's own, read from Hawkeye by simulation. When the order
//! asks for a close, the Flight-wrapped reduce-only IOC is built, signed (in simulation) by the
//! trader's position authority, the key the app holds once the trader delegates, and simulated
//! with a Hawkeye `view_margin` after it in the same transaction, so the run shows Phoenix's
//! margin as the close left the account. Nothing is signed or sent.
//!
//! ```text
//! pao liqguard buffer <trader> <SYMBOL> <min_margin_ratio> <trim_pct> [--reads N] [--every SECS]
//! pao liqguard funding <trader> <SYMBOL> <max_bps_per_hour> <sustain_minutes> <close_pct> [--reads N] [--every SECS]
//! pao liqguard runtime <trader> <SYMBOL> '<order spec JSON>' [--secs N]
//! ```
//!
//! `runtime` arms the order in the app's runtime against mainnet and live marks, as
//! `POST /api/orders` will, and prints every event it publishes for `--secs` (default 60).
//!
//! Flight transactions name our registered builder, whose trader account Phoenix onboarded on
//! 2026-12-08, so a fill pays it the builder fee. With `--stand-in-builder` they name someone
//! else's registered builder instead, by public key only.

use std::time::Duration;

use pao::chain;
use pao::executor::{
    Delegation, Executor, ReduceOnlyIoc, metadata_from_json, our_builder, stand_in_builder,
    store_from_json,
};
use pao::hawkeye::{self, AfterSim, QUOTE_LOTS_PER_USDC};
use pao::orders::funding_guard::{self, FundingGuard};
use pao::orders::liquidation_buffer::{self, LiquidationBuffer};
use pao::report;
use pao::rpc::SolanaRpc;
use pao::trailing::PositionSide;
use phoenix_rise::api::PhoenixMetadata;
use phoenix_rise::events::MarketEvent;
use phoenix_rise::ix::types::Side;
use phoenix_rise::math::quantities::Ticks;
use solana_pubkey::Pubkey;

const USAGE: &str = "usage: pao liqguard buffer <trader> <SYMBOL> <min_margin_ratio> <trim_pct> \
    [--reads N] [--every SECS] | pao liqguard funding <trader> <SYMBOL> <max_bps_per_hour> \
    <sustain_minutes> <close_pct> [--reads N] [--every SECS]; add --stand-in-builder to name someone else's builder";
const SLIPPAGE: f64 = 0.01;

struct Market<'a> {
    metadata: &'a PhoenixMetadata,
    symbol: String,
    asset_id: u32,
    builder: Pubkey,
}

impl Market<'_> {
    fn price(&self, ticks: u64) -> f64 {
        self.metadata
            .get_market_calculator(&self.symbol)
            .map_or(0.0, |c| c.ticks_to_price(Ticks::new(ticks)))
    }
}

pub async fn run(mut args: Vec<String>) -> anyhow::Result<()> {
    let builder = match args.iter().position(|a| a == "--stand-in-builder") {
        Some(i) => {
            args.remove(i);
            println!(
                "builder: stand-in {} (someone else's, public key only)",
                stand_in_builder()
            );
            stand_in_builder()
        }
        None => {
            println!("builder: ours {} (registered, 5 bps)", our_builder());
            our_builder()
        }
    };
    let mut take = |flag: &str| -> anyhow::Result<Option<String>> {
        let Some(i) = args.iter().position(|a| a == flag) else {
            return Ok(None);
        };
        anyhow::ensure!(i + 1 < args.len(), "{flag} needs a value");
        let v = args.remove(i + 1);
        args.remove(i);
        Ok(Some(v))
    };
    let reads: u32 = take("--reads")?.map_or(Ok(3), |v| v.parse())?;
    let every = Duration::from_secs(take("--every")?.map_or(Ok(5), |v| v.parse())?);
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let market = |trader: &str, symbol: &str| -> anyhow::Result<(Pubkey, Market<'_>)> {
        let symbol = symbol.to_ascii_uppercase();
        let asset_id = metadata
            .get_market(&symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown market {symbol}"))?
            .asset_id;
        Ok((
            trader.parse()?,
            Market {
                metadata: &metadata,
                symbol,
                asset_id,
                builder,
            },
        ))
    };
    let secs: u64 = take("--secs")?.map_or(Ok(60), |v| v.parse())?;
    if let ["runtime", trader, symbol, spec] =
        args.iter().map(String::as_str).collect::<Vec<_>>()[..]
    {
        return runtime(trader, symbol, spec, builder, secs).await;
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["buffer", trader, symbol, ratio, trim] => {
            let (trader, m) = market(trader, symbol)?;
            let ratio: f64 = ratio.parse()?;
            let floor_bps = (ratio * 10_000.0).round();
            anyhow::ensure!(
                floor_bps.is_finite() && floor_bps > 10_000.0 && floor_bps <= 1_000_000.0,
                "min_margin_ratio must be over 1.0 and at most 100"
            );
            let b = LiquidationBuffer::new("liqguard-buffer", floor_bps as u32, trim.parse()?)
                .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
            buffer(trader, &m, b, ratio, reads, every).await
        }
        ["funding", trader, symbol, max, sustain, close] => {
            let (trader, m) = market(trader, symbol)?;
            let max_bps: f64 = max.parse()?;
            anyhow::ensure!(
                max_bps.is_finite() && max_bps > 0.0,
                "max_bps_per_hour must be positive"
            );
            let sustain_min: u64 = sustain.parse()?;
            let g = FundingGuard::new(
                "liqguard-funding",
                (max_bps * 1e6).round() as u64,
                sustain_min * 60_000,
                close.parse()?,
            )
            .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
            println!(
                "funding guard: close {close}% of the {} position once it pays more than {max_bps} bps/h for {sustain_min} min",
                m.symbol
            );
            funding(trader, &m, g, reads, every).await
        }
        _ => anyhow::bail!("{USAGE}"),
    }
}

/// The position's signed base lots in `asset_id`, from a trader account read.
fn lots(t: &chain::TraderView, asset_id: u32) -> i64 {
    t.positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map_or(0, |(_, b)| *b)
}

async fn buffer(
    trader: Pubkey,
    m: &Market<'_>,
    mut b: LiquidationBuffer,
    ratio: f64,
    reads: u32,
    every: Duration,
) -> anyhow::Result<()> {
    let rpc = SolanaRpc::from_env();
    println!(
        "liquidation buffer: trim the {} position while effective collateral / maintenance margin < {ratio} (Phoenix can liquidate under 1.0)",
        m.symbol
    );
    for i in 0..reads {
        if i > 0 {
            tokio::time::sleep(every).await;
        }
        let margin = hawkeye::margin(&rpc, m.metadata, trader).await?;
        let t = chain::trader(&rpc, trader).await?;
        let read = liquidation_buffer::Read {
            slot: margin.slot,
            effective_collateral: margin.effective_collateral,
            maintenance_margin: margin.maintenance_margin,
            base_lots: lots(&t, m.asset_id),
        };
        println!(
            "read slot {}: effective collateral {:.6} USDC, maintenance margin {:.6} USDC, ratio {}, {} base lots {}",
            read.slot,
            read.effective_collateral as f64 / QUOTE_LOTS_PER_USDC,
            read.maintenance_margin as f64 / QUOTE_LOTS_PER_USDC,
            ratio_text(read.margin_ratio_bps()),
            m.symbol,
            read.base_lots
        );
        let Some(step) = b.on_read(read) else {
            println!("  no step ({:?})", b.phase());
            continue;
        };
        let liquidation_buffer::Step::Trim {
            slot,
            side,
            base_lots,
            n,
            client_order_id,
            ..
        } = step
        else {
            println!("  {step:?}");
            return Ok(());
        };
        println!(
            "  step: trim {n}, {base_lots} base lots of the {side:?} (sized from slot {slot})"
        );
        let sim = close(&rpc, m, &t, side, base_lots, client_order_id).await?;
        let Some(after) = sim.margin else {
            println!(
                "  the trim failed in simulation; the order stays armed and retries from a fresh read"
            );
            b.trim_settled(sim.slot);
            continue;
        };
        b.trim_settled(sim.slot);
        let post = liquidation_buffer::Read {
            slot: sim.slot.max(slot + 1),
            effective_collateral: after.effective_collateral,
            maintenance_margin: after.maintenance_margin,
            base_lots: position_after(&sim.events, trader).unwrap_or(read.base_lots),
        };
        println!(
            "simulated read after the trim (Phoenix's view_margin in the same transaction): ratio {}, {} base lots {}",
            ratio_text(post.margin_ratio_bps()),
            m.symbol,
            post.base_lots
        );
        match b.on_read(post) {
            Some(liquidation_buffer::Step::Trim { n, base_lots, .. }) => println!(
                "  next step: trim {n}, {base_lots} base lots. Not simulated: it would need trim {} on chain first.",
                n - 1
            ),
            Some(step) => println!("  next step: {step:?}"),
            None => println!(
                "  no further trim: the ratio is back at or over the floor ({:?})",
                b.phase()
            ),
        }
        return Ok(());
    }
    Ok(())
}

async fn funding(
    trader: Pubkey,
    m: &Market<'_>,
    mut g: FundingGuard,
    reads: u32,
    every: Duration,
) -> anyhow::Result<()> {
    let rpc = SolanaRpc::from_env();
    for i in 0..reads {
        if i > 0 {
            tokio::time::sleep(every).await;
        }
        let f = hawkeye::funding(&rpc, m.metadata, trader, m.asset_id).await?;
        let t = chain::trader(&rpc, trader).await?;
        let read = funding_guard::Read {
            slot: f.slot,
            unix_ms: now_ms(),
            rate_micro_bps_per_hour: f.projected_1h_rate_micro_bps,
            base_lots: lots(&t, m.asset_id),
        };
        println!(
            "read slot {}: projected funding {:.6} bps/h, the position pays {:.6} bps/h, {} base lots {}",
            read.slot,
            read.rate_micro_bps_per_hour as f64 / 1e6,
            read.cost_micro_bps_per_hour() as f64 / 1e6,
            m.symbol,
            read.base_lots
        );
        let step = g.on_read(read);
        let Some(funding_guard::Step::Close {
            side,
            base_lots,
            client_order_id,
            above_for_ms,
            ..
        }) = step
        else {
            println!("  {}", step.map_or("no step".into(), |s| format!("{s:?}")));
            continue;
        };
        println!(
            "  step: close {base_lots} base lots of the {side:?} (above the threshold for {} s)",
            above_for_ms / 1000
        );
        let sim = close(&rpc, m, &t, side, base_lots, client_order_id).await?;
        g.close_settled(sim.slot);
        if sim.err.is_some() {
            println!(
                "  the close failed in simulation; the guard retries from the next fresh read"
            );
            continue;
        }
        let post = funding_guard::Read {
            slot: sim.slot.max(read.slot + 1),
            base_lots: position_after(&sim.events, trader).unwrap_or(read.base_lots),
            ..read
        };
        println!(
            "simulated read after the close: {} base lots {}",
            m.symbol, post.base_lots
        );
        println!(
            "  next step: {}",
            g.on_read(post).map_or("none".into(), |s| format!("{s:?}"))
        );
        return Ok(());
    }
    Ok(())
}

/// Simulates the Flight-wrapped reduce-only IOC, then Hawkeye's view of the margin it leaves.
async fn close(
    rpc: &SolanaRpc,
    m: &Market<'_>,
    t: &chain::TraderView,
    side: PositionSide,
    base_lots: u64,
    client_order_id: u128,
) -> anyhow::Result<AfterSim> {
    let (_, mark_ticks) =
        hawkeye::mark_ticks(rpc, m.metadata, t.trader_account, m.asset_id).await?;
    let mark = m.price(mark_ticks);
    anyhow::ensure!(mark > 0.0, "no {} mark", m.symbol);
    let (order_side, limit_price) = match side {
        PositionSide::Long => (Side::Ask, mark * (1.0 - SLIPPAGE)),
        PositionSide::Short => (Side::Bid, mark * (1.0 + SLIPPAGE)),
    };
    let order = ReduceOnlyIoc {
        symbol: m.symbol.clone(),
        side: order_side,
        base_lots,
        limit_price,
        client_order_id,
    };
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let executor = Executor::new(m.metadata, store, m.builder);
    let who = Delegation {
        trader_account: t.trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let ix = executor.reduce_only_ioc(who, &order).await?;
    let wrapped = executor.wrap(ix, who)?;
    let fee_payer = if chain::lamports(rpc, t.position_authority).await? > 0 {
        t.position_authority
    } else {
        t.authority
    };
    let sim =
        hawkeye::simulate_then_margin(rpc, m.metadata, &[wrapped], fee_payer, t.trader_account)
            .await?;
    println!(
        "  simulated: reduce-only IOC {:?} {base_lots} lots, limit {limit_price:.4} (mark {mark:.4}), Flight-wrapped, builder {}, signer the position authority {}: slot {}, units {:?}, err {}",
        order_side,
        m.builder,
        t.position_authority,
        sim.slot,
        sim.units_consumed,
        sim.err.as_ref().map_or("none".into(), |e| e.to_string())
    );
    if sim.err.is_some() {
        for l in sim
            .logs
            .iter()
            .filter(|l| l.contains("failed") || l.contains("Error") || l.contains("error"))
        {
            println!("    {l}");
        }
    }
    for e in sim.events.iter().filter(|_| sim.err.is_none()) {
        if let MarketEvent::TradeSummary(s) = e
            && s.trader == t.trader_account.to_bytes()
        {
            println!(
                "  fill: {} base lots for {:.6} USDC, Phoenix fee {:.6} USDC, position after {}",
                s.base_lots_filled.as_inner(),
                s.quote_lots_filled.as_inner() as f64 / QUOTE_LOTS_PER_USDC,
                s.fee_in_quote_lots.as_inner() as f64 / QUOTE_LOTS_PER_USDC,
                s.base_lot_position.as_inner()
            );
        }
    }
    if let Some(fee) = report::builder_fee(&sim.events).filter(|_| sim.err.is_none()) {
        println!("  {fee}");
    }
    Ok(sim)
}

fn position_after(events: &[MarketEvent], trader: Pubkey) -> Option<i64> {
    events.iter().rev().find_map(|e| match e {
        MarketEvent::TradeSummary(s) if s.trader == trader.to_bytes() => {
            Some(s.base_lot_position.as_inner())
        }
        _ => None,
    })
}

fn ratio_text(bps: Option<i64>) -> String {
    bps.map_or("none (no maintenance margin)".into(), |b| {
        format!("{:.4}", b as f64 / 10_000.0)
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

async fn runtime(
    trader: &str,
    symbol: &str,
    spec: &str,
    builder: Pubkey,
    secs: u64,
) -> anyhow::Result<()> {
    use pao::runtime::{Event, Filter, NewOrder, Runtime};
    let spec = serde_json::from_str(spec)?;
    let rt = Runtime::mainnet(builder)?;
    let mut sub = rt.subscribe(Filter::Trader(trader.to_string()));
    let id = rt
        .add_order(NewOrder {
            simulate: false,
            trader: trader.to_string(),
            symbol: symbol.to_ascii_uppercase(),
            spec,
        })
        .await
        .map_err(|e| anyhow::anyhow!("refused: {e}"))?;
    println!("armed {id}; printing events for {secs} s (marks: first of each 15 s)");
    let until = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut last_mark = 0u64;
    loop {
        let Ok(Some(e)) = tokio::time::timeout_at(until, sub.recv()).await else {
            break;
        };
        match e {
            Event::Mark {
                symbol,
                price,
                slot,
                ts,
            } => {
                if ts >= last_mark + 15_000 {
                    last_mark = ts;
                    println!("mark {symbol} {price} slot {slot}");
                }
            }
            Event::Step {
                order_id,
                step,
                detail,
                slot,
                ..
            } => {
                println!("{order_id} step {step} @{slot}: {detail}")
            }
            Event::Sim {
                order_id,
                ok,
                error,
                fill,
                units,
                ..
            } => println!(
                "{order_id} sim ok={ok} units={units:?} fill={} error={}",
                fill.map_or("none".into(), |f| format!(
                    "{} lots, {:.6} USDC, Phoenix fee {:.6}, builder fee {:.6}",
                    f.lots, f.quote_usdc, f.phoenix_fee_usdc, f.builder_fee_usdc
                )),
                error.unwrap_or_else(|| "none".into())
            ),
            Event::Order { order } => {
                println!(
                    "{} order {:?}: {}",
                    order.order_id, order.state, order.detail
                )
            }
        }
    }
    Ok(())
}
