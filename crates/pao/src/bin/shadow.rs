//! Shadow runs against real Phoenix traders on mainnet. Nothing is signed or sent.
//!
//! `shadow close <trader_account> <SYMBOL> <mark|live> [percent]`: build the reduce-only IOC
//! that closes `percent` (default 100) of a real trader's position, and simulate it four
//! ways: unwrapped and Flight-wrapped, signed by the trader's real position authority and by
//! our local delegate (which the trader never delegated to).
//!
//! `shadow ratchet <trader_account> <SYMBOL> <trail_bps> <mark|live>`: arm a trailing stop at
//! the mark and replace the trader's live native stop with it (cancel + place, the placement
//! Flight-wrapped), then decode the conditional-orders account as the simulation left it.
//!
//! `shadow replay <trader_account> <SYMBOL> <recording.det> <trail_bps>`: run a trailing stop
//! for the trader's side over recorded marks, and simulate the transaction for each step
//! against the trader's account as it is now. After a crossing it arms the keeper backstop
//! (`--backstop-slots`, default 20): at the due slot it re-reads the position and simulates
//! the engine's own reduce-only close, plus a race where the keeper's fill lands first.
//!
//! `shadow cross <trader_account> <TARGET> <REF> <below|above> <level> <recording.det>
//! <close PCT | stop PRICE>`: a cross-market order over recorded marks. When REF's mark
//! crosses the level, read the trader's TARGET position and simulate the action: a
//! Flight-wrapped reduce-only IOC for PCT of it, or a native stop at PRICE (a close if the
//! target's mark is already through it). The simulated post-state is fed back as the next
//! position read, which shows the order finishing without a second transaction.
//!
//! `shadow bracket <trader_account> <SYMBOL> <trail_bps> <take_profit> <mark|live>`: arm a
//! bracket at the mark (a trailing stop leg and a take-profit leg in one native position
//! conditional order), replace the trader's live stop with it in one transaction (cancel +
//! Flight-wrapped place), then decode both legs from the conditional-orders account as the
//! simulation left it.
//!
//! `shadow time-exit <trader_account> <SYMBOL> <now|UNIX_MS> [close_pct]`: a time exit at
//! `UNIX_MS` (or now). If the time has come, read the position, simulate the Flight-wrapped
//! reduce-only IOC for `close_pct` (default 100) with the exit's client order id, and feed the
//! simulated position back to show the exit finishing. A second clock read shows it doesn't
//! fire again. Before the time, it prints when it would fire.
//!
//! `shadow guard <trader_account> <max_loss_usdc> [recording.det] [--snapshot]`: the drawdown
//! guard over recorded marks (default `data/marks/sol-btc-fresh-600s.det`). PnL is from the
//! trader's entry costs, or from the first mark with `--snapshot`. When the loss reaches the
//! limit, every position is closed with a Flight-wrapped reduce-only IOC, simulated.
//!
//! `shadow scale-out <trader_account> <SYMBOL> <recording.det> <PRICE:PCT>...`: take profit in
//! chunks over recorded marks. Each level fires once when SYMBOL's recorded mark reaches it;
//! each close is a Flight-wrapped reduce-only IOC sized from the position read, priced from
//! today's live mark (the simulation meets today's book). Each simulation runs against the
//! account as it is now; the engine's next read is the position less what the simulation
//! filled.
//!
//! `shadow scale-out-native <trader_account> <SYMBOL> <PRICE:PCT>...`: the same ladder as
//! native take-profit legs: one Flight-wrapped `PlacePositionConditionalOrder` per level, sized
//! in base lots, all in one simulated transaction, then the conditional-orders account as the
//! simulation left it. Shows whether one position can carry several sized legs at once.
//!
//! `shadow breakeven <trader_account> <SYMBOL> <trigger_pct> <mark|live>`: read the position's
//! entry price on chain, feed the mark to a breakeven order, and if it reaches the trigger
//! simulate moving the native stop to entry (replacing the live one, Flight-wrapped), then
//! decode the conditional-orders account as the simulation left it.
//!
//! `shadow protect <trader_account> <trail_bps>`: auto-protect over the trader's positions as
//! they are now. For each position it arms a trailing stop at the live mark (never loosening
//! the trader's own stop) and simulates placing it, Flight-wrapped: cancel + place over a live
//! stop the trail beats, a plain place where there is none.
//!
//! Flight transactions name our registered builder (`our_builder`, 5 bps). With
//! `--stand-in-builder` they name someone else's registered builder instead, by public key
//! only.

use std::path::Path;

use pao::chain;
use pao::executor::{
    Delegation, Executor, ReduceOnlyIoc, metadata_from_json, our_builder, simulate,
    stand_in_builder, store_from_json, unsigned_transaction,
};
use pao::report;
use pao::rpc::SolanaRpc;
use phoenix_rise::ix::types::Side;
use solana_pubkey::Pubkey;

const SLIPPAGE: f64 = 0.01;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let builder = if let Some(i) = args.iter().position(|a| a == "--stand-in-builder") {
        args.remove(i);
        println!(
            "builder: stand-in {} (someone else's, public key only)",
            stand_in_builder()
        );
        stand_in_builder()
    } else {
        println!("builder: ours {} (registered, 5 bps)", our_builder());
        our_builder()
    };
    match chain::builder_can_receive_fees(&SolanaRpc::from_env(), builder).await? {
        Some(true) => println!("  its trader account can receive Flight fees"),
        Some(false) => println!(
            "  its trader account isn't onboarded (no CAN_DEPOSIT): Flight-wrapped fills that pay \
             the builder fail with Trader(CapabilityDenied)"
        ),
        None => println!("  it has no trader account at pda 0, sub 0: Flight refuses it"),
    }
    let backstop_slots = match args.iter().position(|a| a == "--backstop-slots") {
        Some(i) => {
            let n = args
                .get(i + 1)
                .ok_or_else(|| anyhow::anyhow!("--backstop-slots needs a number"))?
                .parse()?;
            args.drain(i..i + 2);
            n
        }
        None => pao::trailing::DEFAULT_BACKSTOP_SLOTS,
    };
    let rehearse = match args.iter().position(|a| a == "--rehearse") {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    let snapshot = match args.iter().position(|a| a == "--snapshot") {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    match (args.first().map(String::as_str), args.len()) {
        (Some("session"), 4) => {
            session(
                args[1].parse()?,
                args[2].clone(),
                args[3].parse()?,
                rehearse,
                builder,
            )
            .await
        }
        (Some("close"), 4..) => {
            let mark = mark(&args[2], &args[3]).await?;
            let percent = args.get(4).map(|s| s.parse()).transpose()?.unwrap_or(100);
            close(args[1].parse()?, args[2].clone(), mark, percent, builder).await
        }
        (Some("ratchet"), 5) => {
            let mark = mark(&args[2], &args[4]).await?;
            ratchet(
                args[1].parse()?,
                args[2].clone(),
                args[3].parse()?,
                mark,
                builder,
            )
            .await
        }
        (Some("replay"), 5) => {
            replay(
                args[1].parse()?,
                args[2].clone(),
                args[3].clone(),
                args[4].parse()?,
                builder,
                backstop_slots,
            )
            .await
        }
        (Some("time-exit"), 4..=5) => {
            let pct = args.get(4).map(|s| s.parse()).transpose()?.unwrap_or(100);
            time_exit(args[1].parse()?, args[2].clone(), &args[3], pct, builder).await
        }
        (Some("bracket"), 6) => {
            let mark = mark(&args[2], &args[5]).await?;
            bracket(
                args[1].parse()?,
                args[2].clone(),
                args[3].parse()?,
                args[4].parse()?,
                mark,
                builder,
            )
            .await
        }
        (Some("cross"), 9) => {
            cross(
                args[1].parse()?,
                &args[2],
                &args[3],
                &args[4],
                args[5].parse()?,
                &args[6],
                (&args[7], &args[8]),
                builder,
            )
            .await
        }
        (Some("scale-out-native"), 4..) => {
            scale_out_native(args[1].parse()?, &args[2], &args[3..], builder).await
        }
        (Some("guard"), 3..=4) => {
            guard(
                args[1].parse()?,
                args[2].parse()?,
                args.get(3)
                    .map_or("data/marks/sol-btc-fresh-600s.det", String::as_str),
                snapshot,
                builder,
            )
            .await
        }
        (Some("scale-out"), 5..) => {
            scale_out(args[1].parse()?, &args[2], &args[3], &args[4..], builder).await
        }
        (Some("breakeven"), 5) => {
            let mark = mark(&args[2], &args[4]).await?;
            breakeven(
                args[1].parse()?,
                args[2].clone(),
                args[3].parse()?,
                mark,
                builder,
            )
            .await
        }
        (Some("protect"), 3) => protect(args[1].parse()?, args[2].parse()?, builder).await,
        _ => anyhow::bail!(
            "usage: shadow close <trader> <SYMBOL> <mark|live> [percent] | \
             shadow ratchet <trader> <SYMBOL> <trail_bps> <mark|live> | \
             shadow bracket <trader> <SYMBOL> <trail_bps> <take_profit> <mark|live> | \
             shadow time-exit <trader> <SYMBOL> <now|UNIX_MS> [close_pct] | \
             shadow replay <trader> <SYMBOL> <recording.det> <trail_bps> | \
             shadow cross <trader> <TARGET> <REF> <below|above> <level> <recording.det> <close PCT|stop PRICE> | \
             shadow session <trader> <SYMBOL> <lead_minutes> [--rehearse] | \
             shadow guard <trader> <max_loss_usdc> [recording.det] [--snapshot] | \
             shadow scale-out <trader> <SYMBOL> <recording.det> <PRICE:PCT>... | \
             shadow scale-out-native <trader> <SYMBOL> <PRICE:PCT>... | \
             shadow breakeven <trader> <SYMBOL> <trigger_pct> <mark|live> | \
             shadow protect <trader> <trail_bps>; \
             add --stand-in-builder to name someone else's registered builder instead of ours"
        ),
    }
}

async fn mark(symbol: &str, arg: &str) -> anyhow::Result<f64> {
    if arg != "live" {
        return Ok(arg.parse()?);
    }
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let (_feed, mut rx) = pao::feed::subscribe(&[symbol.to_string()], until)?;
    let tick = rx
        .recv()
        .await
        .ok_or_else(|| anyhow::anyhow!("no live mark in 10s"))?;
    println!("live mark {} at slot {}", tick.mark_price, tick.slot);
    Ok(tick.mark_price)
}

async fn close(
    trader_account: Pubkey,
    symbol: String,
    mark: f64,
    percent: u64,
    builder: Pubkey,
) -> anyhow::Result<()> {
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = u64::from(
        metadata
            .get_market(&symbol)
            .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
            .asset_id,
    );
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == asset_id)
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let (side, limit_price) = if base > 0 {
        (Side::Ask, mark * (1.0 - SLIPPAGE))
    } else {
        (Side::Bid, mark * (1.0 + SLIPPAGE))
    };
    let order = ReduceOnlyIoc {
        symbol: symbol.clone(),
        side,
        base_lots: (base.unsigned_abs() * percent / 100).max(1),
        limit_price,
        client_order_id: 1,
    };
    println!("trader {trader_account} at slot {}", t.slot);
    println!("  owner {}", t.authority);
    println!("  position authority {}", t.position_authority);
    println!(
        "  subaccount {} {symbol} base lots {base}",
        t.subaccount_index
    );
    println!("order {order:?}");

    let ours = pao::delegate::delegate_pubkey(Path::new("keys"))?;
    let pa_lamports = chain::lamports(&rpc, t.position_authority).await?;
    // Production uses a separate app fee payer. In simulation the payer only has to exist
    // with lamports, so use the position authority if it has any, else the owner wallet.
    let fee_payer = if pa_lamports > 0 {
        t.position_authority
    } else {
        t.authority
    };
    println!("fee payer {fee_payer} (position authority holds {pa_lamports} lamports)");

    let builder_state = phoenix_rise::ix::flight::get_flight_builder_state_address(&builder)?;
    let exists = rpc
        .call(
            "getAccountInfo",
            serde_json::json!([builder_state.to_string(), {"encoding": "base64"}]),
        )
        .await?["value"]
        .is_object();
    println!("builder_state {builder_state} exists on chain: {exists}");

    // Owner-signed wrap: no position-authority tail, so a Flight failure here is the builder.
    {
        let who = Delegation {
            trader_account,
            signer: t.authority,
            subaccount_index: t.subaccount_index,
        };
        let ix = executor.reduce_only_ioc(who, &order).await?;
        let wrapped = executor.wrap_owner_signed(ix, who)?;
        let sim = simulate(&rpc, &unsigned_transaction(&[wrapped], t.authority)).await?;
        println!(
            "\n== owner wallet, flight without the position-authority tail: err {}",
            sim.err.as_ref().map_or("none".into(), |e| e.to_string())
        );
    }

    for (label, signer) in [
        ("real position authority", t.position_authority),
        ("our local delegate", ours),
    ] {
        let who = Delegation {
            trader_account,
            signer,
            subaccount_index: t.subaccount_index,
        };
        let ix = executor.reduce_only_ioc(who, &order).await?;
        let wrapped = executor.wrap(ix.clone(), who)?;
        for (kind, ix) in [("unwrapped", ix), ("flight", wrapped)] {
            let tx = unsigned_transaction(&[ix], fee_payer);
            let sim = simulate(&rpc, &tx).await?;
            println!(
                "\n== {label}, {kind}: {} bytes, slot {}, units {:?}, err {}",
                tx.len(),
                sim.slot,
                sim.units_consumed,
                sim.err.as_ref().map_or("none".into(), |e| e.to_string())
            );
            for l in sim
                .logs
                .iter()
                .filter(|l| l.contains("failed") || l.contains("Phoenix"))
            {
                println!("  {l}");
            }
            for e in &sim.events {
                // Other traders' summaries can appear in the same transaction.
                if let phoenix_rise::events::MarketEvent::TradeSummary(t) = e
                    && t.trader == trader_account.to_bytes()
                {
                    println!(
                        "  trade by {}: {:?} {} base lots for {} quote lots, fee {} quote lots, position after {}",
                        Pubkey::new_from_array(t.trader),
                        t.side,
                        t.base_lots_filled.as_inner(),
                        t.quote_lots_filled.as_inner(),
                        t.fee_in_quote_lots.as_inner(),
                        t.base_lot_position.as_inner()
                    );
                }
            }
            if let Some(fee) = report::builder_fee(&sim.events) {
                println!("  {fee}");
            }
            println!("  {} Phoenix events", sim.events.len());
        }
    }
    Ok(())
}

async fn ratchet(
    trader_account: Pubkey,
    symbol: String,
    trail_bps: u32,
    mark: f64,
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::{NativeStop, simulate_reading};
    use pao::trailing::{PositionSide, Step, Trail, TrailConfig, TrailingStop};
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let market = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    let asset_id = market.asset_id;
    let calc = metadata
        .get_market_calculator(&symbol)
        .expect("known market");
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let co_address = get_conditional_orders_address(&trader_account)?;
    let co = chain::account_data(&rpc, co_address)
        .await?
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no conditional-orders account"))?;
    let live = report::live_stops(
        &ConditionalOrders::try_from_account_bytes(&co)?,
        asset_id,
        side,
    );
    println!(
        "trader {trader_account} at slot {}: {symbol} {side:?} {base} base lots",
        t.slot
    );
    println!("  position authority {}", t.position_authority);
    println!("  live native stops on {symbol}: {live:?}");
    let (index, old_trigger) = *live
        .first()
        .ok_or_else(|| anyhow::anyhow!("no live {side:?} stop on {symbol} to replace"))?;

    let mark_ticks = calc.price_to_ticks(mark)?.as_inner();
    let config = TrailConfig {
        side,
        trail: Trail::Bps(trail_bps),
        min_step: 1,
        min_interval_slots: 0,
    };
    let (_, armed) =
        TrailingStop::arm(config, t.slot, mark_ticks).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let Step::Armed {
        stop: new_trigger, ..
    } = armed
    else {
        unreachable!()
    };
    let better = match side {
        PositionSide::Long => new_trigger > old_trigger,
        PositionSide::Short => new_trigger < old_trigger,
    };
    anyhow::ensure!(
        better,
        "the trailing stop {new_trigger} doesn't beat the live {old_trigger}"
    );
    let stop = NativeStop::with_slippage(side, new_trigger, 200);
    println!(
        "ratchet #{index}: trigger {old_trigger} -> {new_trigger} ticks ({} -> {}), IOC at {}",
        calc.ticks_to_price(phoenix_rise::math::quantities::Ticks::new(old_trigger)),
        calc.ticks_to_price(phoenix_rise::math::quantities::Ticks::new(new_trigger)),
        calc.ticks_to_price(phoenix_rise::math::quantities::Ticks::new(
            stop.execution_ticks
        )),
    );

    let ours = pao::delegate::delegate_pubkey(Path::new("keys"))?;
    let pa_lamports = chain::lamports(&rpc, t.position_authority).await?;
    let fee_payer = if pa_lamports > 0 {
        t.position_authority
    } else {
        t.authority
    };
    println!("fee payer {fee_payer} (position authority holds {pa_lamports} lamports)");

    for (label, signer, wrapped) in [
        (
            "real position authority, unwrapped",
            t.position_authority,
            false,
        ),
        (
            "real position authority, flight",
            t.position_authority,
            true,
        ),
        ("our local delegate, unwrapped", ours, false),
    ] {
        let who = Delegation {
            trader_account,
            signer,
            subaccount_index: t.subaccount_index,
        };
        let ixs = if wrapped {
            executor.ratchet(who, &metadata, &symbol, index, stop)?
        } else {
            vec![
                executor.cancel_stop(who, &metadata, &symbol, index)?,
                executor.place_stop(who, &metadata, &symbol, stop)?,
            ]
        };
        let tx = unsigned_transaction(&ixs, fee_payer);
        let sim = simulate_reading(&rpc, &tx, &[co_address]).await?;
        println!(
            "\n== {label}: {} bytes, slot {}, units {:?}, err {}",
            tx.len(),
            sim.slot,
            sim.units_consumed,
            sim.err.as_ref().map_or("none".into(), |e| e.to_string())
        );
        for l in sim
            .logs
            .iter()
            .filter(|l| l.contains("failed") || l.contains("Phoenix"))
        {
            println!("  {l}");
        }
        if sim.err.is_none()
            && let Some(Some(after)) = sim.accounts.first()
        {
            let after = report::live_stops(
                &ConditionalOrders::try_from_account_bytes(after)?,
                asset_id,
                side,
            );
            println!("  live native stops after: {after:?}");
        }
    }
    Ok(())
}

async fn replay(
    trader_account: Pubkey,
    symbol: String,
    recording: String,
    trail_bps: u32,
    builder: Pubkey,
    backstop_slots: u64,
) -> anyhow::Result<()> {
    use pao::core::{TrailingSpec, run_trailing};
    use pao::executor::{NativeStop, simulate_reading};
    use pao::trailing::{Backstop, PositionSide, Step, Trail, TrailConfig};
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    use phoenix_rise::math::quantities::Ticks;

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
        .asset_id;
    let calc = metadata
        .get_market_calculator(&symbol)
        .expect("known market");
    let price = |t: u64| calc.ticks_to_price(Ticks::new(t));
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let co_address = get_conditional_orders_address(&trader_account)?;
    let co = chain::account_data(&rpc, co_address)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no conditional-orders account"))?;
    let live = report::live_stops(
        &ConditionalOrders::try_from_account_bytes(&co)?,
        asset_id,
        side,
    );
    let (index, old) = *live
        .first()
        .ok_or_else(|| anyhow::anyhow!("no live {side:?} stop on {symbol} to replace"))?;
    println!(
        "trader {trader_account}: {symbol} {side:?} {base} base lots, live stop #{index} at {}",
        price(old)
    );
    println!(
        "  position authority {} (signs; simulated, never sent)",
        t.position_authority
    );

    // det's replay runs its own runtime, so it runs on its own thread.
    let spec = TrailingSpec {
        id: "trail".into(),
        symbol: symbol.clone(),
        config: TrailConfig {
            side,
            trail: Trail::Bps(trail_bps),
            min_step: 5,
            min_interval_slots: 25,
        },
        live_stop: Some(old),
    };
    let file = std::fs::read(&recording)?;
    let exchange = std::fs::read("data/exchange/exchange.json")?;
    let timeline = std::thread::spawn(move || -> anyhow::Result<_> {
        let metadata = metadata_from_json(&exchange)?;
        let to_ticks = |s: &str, p: f64| {
            metadata
                .get_market_calculator(s)?
                .price_to_ticks(p)
                .ok()
                .map(|t| t.as_inner())
        };
        let replay = det::Replay::new(det::file::decode_log_file(&file)?);
        replay.config();
        let mut events = replay.events::<pao::mark::MarkTick>();
        let specs = [spec];
        replay
            .clone()
            .run(async { run_trailing(&mut events, &specs, to_ticks).await })
            .map_err(|e| anyhow::anyhow!("{e:?}"))
    })
    .join()
    .map_err(|_| anyhow::anyhow!("replay panicked"))??;
    println!(
        "recording {recording} at {trail_bps} bps; prices are the recording's, simulations run against the account and book as they are now\n"
    );

    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let fee_payer = t.authority;
    let close = |base_lots: u64, mark_price: f64, client_order_id: u128| {
        let (order_side, limit) = match side {
            PositionSide::Long => (Side::Ask, mark_price * (1.0 - SLIPPAGE)),
            PositionSide::Short => (Side::Bid, mark_price * (1.0 + SLIPPAGE)),
        };
        ReduceOnlyIoc {
            symbol: symbol.clone(),
            side: order_side,
            base_lots,
            limit_price: limit,
            client_order_id,
        }
    };
    let mut backstop = None;
    for entry in &timeline {
        let (slot, label, stop) = match entry.step {
            Step::Armed { slot, mark, stop } => {
                (slot, format!("armed at mark {}", price(mark)), Some(stop))
            }
            Step::Ratcheted { slot, from, to } => (
                slot,
                format!("ratchet {} -> {}", price(from), price(to)),
                Some(to),
            ),
            Step::Crossed { slot, mark, stop } => {
                backstop = Some((Backstop::new(side, slot, backstop_slots), mark));
                println!(
                    "slot {slot}  crossed: mark {} reached stop {}; Phoenix's keeper should fire native stop #{index}. Backstop due at slot {}",
                    price(mark),
                    price(stop),
                    slot + backstop_slots
                );
                continue;
            }
            Step::Breached { slot, mark, stop } => {
                backstop = Some((Backstop::new(side, slot, backstop_slots), mark));
                (
                    slot,
                    format!(
                        "breached: mark {} is through the trail at {}; the engine exits with a reduce-only IOC",
                        price(mark),
                        price(stop)
                    ),
                    None,
                )
            }
            Step::Backstop { .. } | Step::Closed { .. } => unreachable!("not a trailing step"),
            Step::RateLimited { slot, wanted } => {
                println!("slot {slot}  rate limited (wanted {})", price(wanted));
                continue;
            }
            Step::NewHigh { .. } => continue,
            Step::KeptLive { slot, mark, stop } => {
                println!(
                    "slot {slot}  armed at mark {}: live stop #{index} at {} is already tighter than the trail, so it stays; nothing to place",
                    price(mark),
                    price(stop)
                );
                continue;
            }
        };
        let (ixs, read) = match stop {
            Some(stop) => {
                let stop = NativeStop::with_slippage(side, stop, 200);
                (
                    executor.ratchet(who, &metadata, &symbol, index, stop)?,
                    vec![co_address],
                )
            }
            None => {
                let mark = match entry.step {
                    Step::Crossed { mark, .. } | Step::Breached { mark, .. } => mark,
                    _ => unreachable!(),
                };
                let order = close(base.unsigned_abs(), price(mark), u128::from(slot));
                let ioc = executor.reduce_only_ioc(who, &order).await?;
                (vec![executor.wrap(ioc, who)?], vec![])
            }
        };
        let sim = simulate_reading(&rpc, &unsigned_transaction(&ixs, fee_payer), &read).await?;
        let outcome = match (&sim.err, sim.accounts.first()) {
            (Some(e), _) => format!("FAILED {e}"),
            (None, Some(Some(after))) => {
                let after = report::live_stops(
                    &ConditionalOrders::try_from_account_bytes(after)?,
                    asset_id,
                    side,
                );
                format!("ok, {:?} CU, stops after {:?}", sim.units_consumed, after)
            }
            (None, _) => {
                let fill = sim.events.iter().find_map(|e| match e {
                    phoenix_rise::events::MarketEvent::TradeSummary(t)
                        if t.trader == trader_account.to_bytes() =>
                    {
                        Some(format!(
                            "filled {} lots for {} quote lots, fee {}",
                            t.base_lots_filled.as_inner(),
                            t.quote_lots_filled.as_inner(),
                            t.fee_in_quote_lots.as_inner()
                        ))
                    }
                    _ => None,
                });
                let fee =
                    report::builder_fee(&sim.events).map_or(String::new(), |f| format!(", {f}"));
                format!(
                    "ok, {:?} CU, {}{fee}",
                    sim.units_consumed,
                    fill.unwrap_or("no fill".into())
                )
            }
        };
        println!(
            "slot {slot}  {label}\n    sim at slot {}: {outcome}",
            sim.slot
        );
    }

    let Some((mut backstop, mark)) = backstop else {
        return Ok(());
    };
    // The recording ended without the keeper's fill reaching us, so the position read now
    // stands in for the one at the due slot.
    let due = timeline
        .iter()
        .find_map(|e| match e.step {
            Step::Crossed { slot, .. } | Step::Breached { slot, .. } => Some(slot),
            _ => None,
        })
        .expect("armed by a crossing")
        + backstop_slots;
    let now = chain::trader(&rpc, trader_account).await?;
    let open = now
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map_or(0, |(_, b)| *b);
    match backstop.on_position(due, open) {
        Some(Step::Closed { slot }) => {
            println!(
                "slot {slot}  backstop: position re-read is flat; the keeper filled, nothing to do"
            );
        }
        Some(Step::Backstop { slot, base_lots }) => {
            let order = close(base_lots, price(mark), u128::from(slot));
            let ioc = executor.wrap(executor.reduce_only_ioc(who, &order).await?, who)?;
            let sim = simulate_reading(
                &rpc,
                &unsigned_transaction(&[ioc], fee_payer),
                &[trader_account],
            )
            .await?;
            println!(
                "slot {slot}  backstop: position re-read at {open} base lots, keeper hasn't filled; the engine closes {base_lots} lots reduce-only at mark {}\n    sim at slot {}: {}",
                price(mark),
                sim.slot,
                report::fill_report(&sim, trader_account, asset_id)?
            );

            // The race: the keeper's fill lands just before the backstop's close, both sized
            // from the same read. The keeper's fill is stood in for by the trader's own
            // reduce-only IOC, and both are priced at today's live mark so the first fills.
            // One transaction runs them in order; in production the backstop's would be its
            // own transaction, failing alone.
            let live = mark_now(&symbol).await?;
            for (label, keeper_lots) in [("the whole position", base_lots), ("half", base_lots / 2)]
            {
                let keeper = executor
                    .reduce_only_ioc(who, &close(keeper_lots, live, 1))
                    .await?;
                let ours = executor.wrap(
                    executor
                        .reduce_only_ioc(who, &close(base_lots, live, 2))
                        .await?,
                    who,
                )?;
                let sim = simulate_reading(
                    &rpc,
                    &unsigned_transaction(&[keeper, ours], fee_payer),
                    &[trader_account],
                )
                .await?;
                println!(
                    "    race at live mark {live}: the keeper fills {label} ({keeper_lots} lots), then the backstop's {base_lots} lots\n    sim at slot {}: {}",
                    sim.slot,
                    report::fill_report(&sim, trader_account, asset_id)?
                );
            }
        }
        other => println!("backstop: {other:?} at slot {due}"),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cross(
    trader_account: Pubkey,
    target: &str,
    reference: &str,
    when: &str,
    level_usd: f64,
    recording: &str,
    action: (&str, &str),
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::core::run_cross;
    use pao::cross::{Action, CrossMarket, CrossOrder, Step, When};
    use pao::executor::{NativeStop, simulate_reading};
    use pao::trailing::PositionSide;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    use phoenix_rise::math::quantities::Ticks;

    let exchange = std::fs::read("data/exchange/exchange.json")?;
    let metadata = metadata_from_json(&exchange)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let market = |s: &str| {
        metadata
            .get_market(s)
            .map(|m| m.asset_id)
            .ok_or_else(|| anyhow::anyhow!("unknown {s}"))
    };
    let (target_id, reference_id) = (market(target)?, market(reference)?);
    let calc = metadata
        .get_market_calculator(target)
        .expect("known market");
    let price = |t: u64| calc.ticks_to_price(Ticks::new(t));
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(target_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {target} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let when = match when {
        "below" => When::AtOrBelow,
        "above" => When::AtOrAbove,
        other => anyhow::bail!("expected below or above, got {other}"),
    };
    let action = match action {
        ("close", pct) => Action::Close {
            percent: pct.parse()?,
        },
        ("stop", p) => Action::Stop {
            trigger: calc.price_to_ticks(p.parse::<f64>()?)?.as_inner(),
        },
        (other, _) => anyhow::bail!("expected close or stop, got {other}"),
    };
    let order = CrossOrder {
        id: format!("{reference}-{when:?}-{level_usd}-{target}"),
        reference: reference_id,
        when,
        level_usd,
        target: target_id,
        side,
        action,
    };
    println!(
        "trader {trader_account} at slot {}: {target} {side:?} {base} base lots",
        t.slot
    );
    println!(
        "  position authority {} (signs; simulated, never sent)",
        t.position_authority
    );
    println!(
        "order {}: when {reference} is {when:?} {level_usd}, {action:?} on {target}",
        order.id
    );

    // det's replay runs its own runtime, so it runs on its own thread.
    let file = std::fs::read(recording)?;
    let orders = [order.clone()];
    let firings = std::thread::spawn(move || -> anyhow::Result<_> {
        let metadata = metadata_from_json(&exchange)?;
        let asset_id = |s: &str| metadata.get_market(s).map(|m| m.asset_id);
        let to_ticks = |s: &str, p: f64| {
            metadata
                .get_market_calculator(s)?
                .price_to_ticks(p)
                .ok()
                .map(|t| t.as_inner())
        };
        let replay = det::Replay::new(det::file::decode_log_file(&file)?);
        replay.config();
        let mut events = replay.events::<pao::mark::MarkTick>();
        replay
            .clone()
            .run(async { run_cross(&mut events, &orders, asset_id, to_ticks).await })
            .map_err(|e| anyhow::anyhow!("{e:?}"))
    })
    .join()
    .map_err(|_| anyhow::anyhow!("replay panicked"))??;
    println!(
        "recording {recording}; marks are the recording's, simulations run against the account and book as they are now\n"
    );
    let Some(firing) = firings.first() else {
        println!("{reference} never crossed {level_usd} in the recording; nothing fired");
        return Ok(());
    };
    let Step::Fired {
        slot,
        mark_usd,
        client_order_id,
        ..
    } = firing.step
    else {
        unreachable!("run_cross returns firings")
    };
    let target_mark = firing.target_mark;
    println!(
        "slot {slot}  fired: {reference} {mark_usd} crossed {level_usd}; {target} mark {}; client order id {client_order_id:#034x}",
        price(target_mark)
    );

    let mut market = CrossMarket::default();
    market
        .arm(order.clone())
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    market.on_mark(reference_id, slot, mark_usd);
    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let co_address = get_conditional_orders_address(&trader_account)?;
    // The position read now stands in for the read at the firing.
    let mut read = (slot + 1, base);
    for _ in 0..3 {
        let Some(steps) = market.on_position(&order.id, read.0, read.1, target_mark) else {
            break;
        };
        let mut next = None;
        for step in steps {
            match step {
                Step::Close {
                    slot, base_lots, ..
                } => {
                    let (order_side, limit) = match side {
                        PositionSide::Long => (Side::Ask, price(target_mark) * (1.0 - SLIPPAGE)),
                        PositionSide::Short => (Side::Bid, price(target_mark) * (1.0 + SLIPPAGE)),
                    };
                    let ioc = ReduceOnlyIoc {
                        symbol: target.to_string(),
                        side: order_side,
                        base_lots,
                        limit_price: limit,
                        client_order_id,
                    };
                    let ix = executor.wrap(executor.reduce_only_ioc(who, &ioc).await?, who)?;
                    let sim = simulate_reading(
                        &rpc,
                        &unsigned_transaction(std::slice::from_ref(&ix), t.authority),
                        &[trader_account],
                    )
                    .await?;
                    println!(
                        "slot {slot}  close {base_lots} of {} lots reduce-only, limit {limit:.4}\n    sim at slot {}: {}",
                        read.1.unsigned_abs(),
                        sim.slot,
                        report::fill_report(&sim, trader_account, target_id)?
                    );
                    // What the engine's position guard protects against: the same IOC, same
                    // client order id, sent twice (a retry that didn't see the first land).
                    let dup = simulate_reading(
                        &rpc,
                        &unsigned_transaction(&[ix.clone(), ix.clone()], t.authority),
                        &[trader_account],
                    )
                    .await?;
                    println!(
                        "    without the guard, the same IOC sent twice in one transaction\n    sim at slot {}: {}",
                        dup.slot,
                        report::fill_report(&dup, trader_account, target_id)?
                    );
                    market.close_settled(&order.id, slot + 1);
                    next = match (&sim.err, sim.accounts.first()) {
                        (None, Some(Some(after))) => {
                            Some((slot + 1, chain::base_lots(after, u64::from(target_id))?))
                        }
                        _ => None,
                    };
                }
                Step::PlaceStop { slot, trigger, .. } => {
                    let stop = NativeStop::with_slippage(side, trigger, 200);
                    let ix =
                        executor.wrap(executor.place_stop(who, &metadata, target, stop)?, who)?;
                    let sim = simulate_reading(
                        &rpc,
                        &unsigned_transaction(&[ix], t.authority),
                        &[co_address],
                    )
                    .await?;
                    let outcome = match (&sim.err, sim.accounts.first()) {
                        (Some(e), _) => format!("FAILED {e}"),
                        (None, Some(Some(after))) => format!(
                            "ok, {:?} CU, {target} stops after {:?}",
                            sim.units_consumed,
                            report::live_stops(
                                &phoenix_rise::accounts::conditional_orders::ConditionalOrders::try_from_account_bytes(after)?,
                                target_id,
                                side,
                            )
                        ),
                        (None, _) => "ok, but no conditional-orders account to read".into(),
                    };
                    println!(
                        "slot {slot}  place native stop at {} (IOC at {})\n    sim at slot {}: {outcome}",
                        price(trigger),
                        price(stop.execution_ticks),
                        sim.slot
                    );
                    if let Some(Step::Done { slot }) =
                        market.stop_placed(&order.id, slot + 1, sim.err.is_none())
                    {
                        println!(
                            "slot {slot}  done: the stop is on chain; Phoenix's keeper owns it now"
                        );
                    }
                }
                Step::Breached {
                    slot,
                    mark,
                    trigger,
                } => println!(
                    "slot {slot}  breached: {target} mark {} is through the stop {}; closing instead",
                    price(mark),
                    price(trigger)
                ),
                Step::Done { slot } => println!(
                    "slot {slot}  done: the simulated post-state reads {} lots, at or under what the order leaves; no second transaction",
                    read.1
                ),
                Step::Flat { slot } => {
                    println!("slot {slot}  flat: nothing to act on")
                }
                Step::Fired { .. } => unreachable!("not a position step"),
            }
        }
        match next {
            Some(r) => read = r,
            None => break,
        }
    }
    Ok(())
}

async fn scale_out(
    trader_account: Pubkey,
    symbol: &str,
    recording: &str,
    levels: &[String],
    builder: Pubkey,
) -> anyhow::Result<()> {
    use det::EventSource as _;
    use pao::executor::simulate_reading;
    use pao::orders::scale_out::{Level, ScaleOut, ScaleOutOrder, Step};
    use pao::trailing::PositionSide;

    let levels = levels
        .iter()
        .map(|l| {
            let (price, pct) = l
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("expected PRICE:PCT, got {l}"))?;
            Ok(Level {
                price_usd: price.parse()?,
                percent: pct.parse()?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let exchange = std::fs::read("data/exchange/exchange.json")?;
    let metadata = metadata_from_json(&exchange)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
        .asset_id;
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();
    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    println!(
        "trader {trader_account} at slot {}: {symbol} {side:?} {base} base lots",
        t.slot
    );
    println!(
        "  position authority {} (signs; simulated, never sent)",
        t.position_authority
    );
    let order = ScaleOutOrder {
        id: format!("{trader_account}-{symbol}-scale-out"),
        asset: asset_id,
        side,
        basis_lots: base.unsigned_abs(),
        levels,
    };
    let mut engine = ScaleOut::default();
    let chunks = engine
        .arm(order.clone())
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let armed = engine.order(&order.id).expect("armed").levels.clone();
    for (l, c) in armed.iter().zip(&chunks) {
        println!(
            "  level {} {}%: {c} lots of the {} at arming",
            l.price_usd,
            l.percent,
            base.unsigned_abs()
        );
    }
    let live = mark(symbol, "live").await?;
    let (order_side, limit) = match side {
        PositionSide::Long => (Side::Ask, live * (1.0 - SLIPPAGE)),
        PositionSide::Short => (Side::Bid, live * (1.0 + SLIPPAGE)),
    };

    let file = std::fs::read(recording)?;
    let wanted = symbol.to_string();
    let ticks = std::thread::spawn(move || -> anyhow::Result<Vec<(u64, f64)>> {
        let replay = det::Replay::new(det::file::decode_log_file(&file)?);
        replay.config();
        let mut events = replay.events::<pao::mark::MarkTick>();
        let ticks = replay.clone().run(async {
            let mut out = Vec::new();
            while let Some(t) = events.next().await {
                if t.symbol == wanted {
                    out.push((t.slot, t.mark_price));
                }
            }
            out
        });
        Ok(ticks)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("replay panicked"))??;
    println!(
        "recording {recording}: marks are the recording's; IOC limits are from today's mark {live}, \
         simulations run against the account and book as they are now\n"
    );

    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    // The engine's view of the position: the real one less what earlier simulations filled.
    let mut position = base;
    let mut transactions = 0;
    for (slot, mark_usd) in ticks {
        let fired = engine.on_mark(asset_id, slot, mark_usd);
        if fired.is_empty() {
            continue;
        }
        for (_, step) in &fired {
            if let Step::Fired {
                level_usd,
                chunk_lots,
                client_order_id,
                ..
            } = step
            {
                println!(
                    "slot {slot}  fired: {symbol} {mark_usd} reached {level_usd}; {chunk_lots} lots owed; client order id {client_order_id:#034x}"
                );
            }
        }
        let mut read_slot = slot + 1;
        for _ in 0..3 {
            let Some(steps) = engine.on_position(&order.id, read_slot, position) else {
                break;
            };
            let mut settled = false;
            for step in steps {
                match step {
                    Step::Close {
                        slot,
                        base_lots,
                        client_order_id,
                    } => {
                        let ioc = ReduceOnlyIoc {
                            symbol: symbol.to_string(),
                            side: order_side,
                            base_lots,
                            limit_price: limit,
                            client_order_id,
                        };
                        let ix = executor.wrap(executor.reduce_only_ioc(who, &ioc).await?, who)?;
                        let sim = simulate_reading(
                            &rpc,
                            &unsigned_transaction(&[ix], t.authority),
                            &[trader_account],
                        )
                        .await?;
                        transactions += 1;
                        println!(
                            "slot {slot}  close {base_lots} of {} lots reduce-only, limit {limit:.4}\n    sim at slot {}: {}",
                            position.unsigned_abs(),
                            sim.slot,
                            report::fill_report(&sim, trader_account, asset_id)?
                        );
                        if let (None, Some(Some(after))) = (&sim.err, sim.accounts.first()) {
                            let after = chain::base_lots(after, u64::from(asset_id))?;
                            let filled = base.unsigned_abs().saturating_sub(after.unsigned_abs());
                            let filled = i64::try_from(filled)?;
                            position -= if base > 0 { filled } else { -filled };
                            println!(
                                "    the engine reads {position} lots next ({base} less what the simulations filled; each simulation starts from the real {base})"
                            );
                        }
                        engine.close_settled(&order.id, slot + 1);
                        read_slot = slot + 1;
                        settled = true;
                    }
                    Step::Taken { slot, levels_left } => println!(
                        "slot {slot}  taken: the position reads {position} lots; {levels_left} level(s) left"
                    ),
                    Step::Flat { slot } => {
                        println!(
                            "slot {slot}  flat: nothing left to take profit on; ladder cancelled"
                        )
                    }
                    Step::Fired { .. } => unreachable!("not a position step"),
                }
            }
            if !settled {
                break;
            }
        }
    }
    let left = engine
        .order(&order.id)
        .map(|o| o.levels.len())
        .unwrap_or_default();
    println!(
        "\n{transactions} simulated transaction(s) for {left} level(s); position at the end {position} lots (started {base}); nothing sent"
    );
    Ok(())
}

async fn scale_out_native(
    trader_account: Pubkey,
    symbol: &str,
    levels: &[String],
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::simulate_reading;
    use pao::orders::scale_out::{Level, ScaleOut, ScaleOutOrder};
    use pao::trailing::PositionSide;
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    use phoenix_rise::math::quantities::Ticks;

    let levels = levels
        .iter()
        .map(|l| {
            let (price, pct) = l
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("expected PRICE:PCT, got {l}"))?;
            Ok(Level {
                price_usd: price.parse()?,
                percent: pct.parse()?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let market = metadata
        .get_market(symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    let calc = metadata
        .get_market_calculator(symbol)
        .expect("known market");
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();
    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(market.asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    println!(
        "trader {trader_account} at slot {}: {symbol} {side:?} {base} base lots",
        t.slot
    );
    println!(
        "  position authority {} (signs; simulated, never sent)",
        t.position_authority
    );
    let mut engine = ScaleOut::default();
    let id = "native".to_string();
    let chunks = engine
        .arm(ScaleOutOrder {
            id: id.clone(),
            asset: market.asset_id,
            side,
            basis_lots: base.unsigned_abs(),
            levels,
        })
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let armed = engine.order(&id).expect("armed").levels.clone();
    let co_address = get_conditional_orders_address(&trader_account)?;
    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let show = |data: &[u8]| -> anyhow::Result<Vec<String>> {
        let orders = ConditionalOrders::try_from_account_bytes(data)?;
        Ok(orders
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                let o = o.ok()?;
                (o.asset_id() == market.asset_id).then_some(())?;
                let leg = |l: phoenix_rise::accounts::conditional_orders::TriggerOrder| {
                    l.is_active()
                        .then(|| format!("{}", calc.ticks_to_price(l.trigger_price())))
                };
                let (above, below) = (leg(o.greater_trigger_order()), leg(o.less_trigger_order()));
                (above.is_some() || below.is_some()).then(|| {
                    format!(
                        "#{i}: above {} below {} max_size {} lots",
                        above.as_deref().unwrap_or("-"),
                        below.as_deref().unwrap_or("-"),
                        o.max_size().as_inner()
                    )
                })
            })
            .collect())
    };
    let before = rpc
        .call(
            "getAccountInfo",
            serde_json::json!([co_address.to_string(), {"encoding": "base64"}]),
        )
        .await?;
    match before["value"]["data"][0].as_str() {
        Some(b) => {
            use base64::Engine as _;
            let data = base64::engine::general_purpose::STANDARD.decode(b)?;
            println!("{symbol} conditional orders now: {:?}", show(&data)?);
        }
        None => println!("no conditional-orders account yet"),
    }
    let mut ixs = Vec::new();
    for (l, chunk) in armed.iter().zip(&chunks) {
        let trigger = calc.price_to_ticks(l.price_usd)?.as_inner();
        let execution = match side {
            PositionSide::Long => calc.price_to_ticks(l.price_usd * (1.0 - SLIPPAGE))?,
            PositionSide::Short => calc.price_to_ticks(l.price_usd * (1.0 + SLIPPAGE))?,
        }
        .as_inner();
        let ix =
            executor.place_take_profit(who, &metadata, symbol, side, trigger, execution, *chunk)?;
        ixs.push(executor.wrap(ix, who)?);
        println!(
            "  leg {}%: take profit {chunk} lots when the mark is {} {}, IOC at {}",
            l.percent,
            if side == PositionSide::Long {
                "at or above"
            } else {
                "at or below"
            },
            l.price_usd,
            calc.ticks_to_price(Ticks::new(execution))
        );
    }
    for n in 1..=ixs.len() {
        let sim = simulate_reading(
            &rpc,
            &unsigned_transaction(&ixs[..n], t.authority),
            &[co_address],
        )
        .await?;
        let outcome = match (&sim.err, sim.accounts.first()) {
            (Some(e), _) => format!("FAILED {e}"),
            (None, Some(Some(after))) => format!(
                "ok, {:?} CU; {symbol} conditional orders after: {:?}",
                sim.units_consumed,
                show(after)?
            ),
            (None, _) => "ok, but no conditional-orders account to read".into(),
        };
        println!(
            "first {n} leg(s) in one transaction\n    sim at slot {}: {outcome}",
            sim.slot
        );
    }
    Ok(())
}

async fn mark_now(symbol: &str) -> anyhow::Result<f64> {
    mark(symbol, "live").await
}

/// Flatten an equity-perp position `lead_minutes` before the market goes after hours, from
/// Phoenix's calendar endpoint. `rehearse` replaces the endpoint's answer with "open, after
/// hours in `lead_minutes`", so the flatten fires now; the position, the mark and the
/// simulation are real either way.
async fn session(
    trader_account: Pubkey,
    symbol: String,
    lead_minutes: u32,
    rehearse: bool,
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::simulate_reading;
    use pao::session::{Calendar, MarketState, SessionExit, Step};
    use phoenix_rise::api::PhoenixHttpClient;

    let iso = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(ms).map_or_else(
            || format!("{ms} ms"),
            |t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        )
    };
    let now_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?;
    let http = PhoenixHttpClient::new_public("https://perp-api.phoenix.trade")?;
    let live = Calendar::from(&http.get_next_market_calendar_transition(&symbol).await?);
    let show = |c: Calendar| match c.next {
        Some((state, at)) => format!("{:?} now, {state:?} at {}", c.current, iso(at)),
        None => format!("{:?} now, no transition scheduled", c.current),
    };
    println!("{symbol} calendar (Phoenix): {}", show(live));
    let calendar = if rehearse {
        let pretend = Calendar {
            current: MarketState::Open,
            next: Some((
                MarketState::AfterHours,
                now_ms + i64::from(lead_minutes) * 60_000,
            )),
        };
        println!("REHEARSAL: replacing that with {}", show(pretend));
        pretend
    } else {
        live
    };
    let mut exit = SessionExit::new(format!("{trader_account}-{symbol}"), lead_minutes)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    println!(
        "session exit: flatten {lead_minutes} min before {symbol} goes after hours; fires at {}",
        exit.fires_at(calendar)
            .map_or("never under this calendar".into(), iso)
    );
    let Some(Step::Flatten {
        closes_at_ms,
        client_order_id,
        ..
    }) = exit.on_clock(now_ms, calendar)
    else {
        println!("now {}: nothing to do", iso(now_ms));
        return Ok(());
    };

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
        .asset_id;
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();
    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let mark_price = mark(&symbol, "live").await?;
    let (side, limit_price) = if base > 0 {
        (Side::Ask, mark_price * (1.0 - SLIPPAGE))
    } else {
        (Side::Bid, mark_price * (1.0 + SLIPPAGE))
    };
    println!(
        "now {}: FLATTEN {base} {symbol} lots before {} · client order id {client_order_id:#034x}",
        iso(now_ms),
        iso(closes_at_ms)
    );
    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let ioc = ReduceOnlyIoc {
        symbol: symbol.clone(),
        side,
        base_lots: base.unsigned_abs(),
        limit_price,
        client_order_id,
    };
    let ix = executor.wrap(executor.reduce_only_ioc(who, &ioc).await?, who)?;
    let sim = simulate_reading(
        &rpc,
        &unsigned_transaction(&[ix], t.authority),
        &[trader_account],
    )
    .await?;
    println!(
        "reduce-only IOC, limit {limit_price:.4}, signed by position authority {} (simulated, never sent)\n    sim at slot {}: {}",
        t.position_authority,
        sim.slot,
        report::fill_report(&sim, trader_account, asset_id)?
    );
    Ok(())
}

async fn bracket(
    trader_account: Pubkey,
    symbol: String,
    trail_bps: u32,
    take_profit: f64,
    mark: f64,
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::{NativeStop, simulate_reading};
    use pao::orders::bracket::{Bracket, BracketConfig, Step};
    use pao::trailing::{PositionSide, Trail, TrailConfig};
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    use phoenix_rise::math::quantities::Ticks;

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
        .asset_id;
    let calc = metadata
        .get_market_calculator(&symbol)
        .expect("known market");
    let price = |t: u64| calc.ticks_to_price(Ticks::new(t));
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let co_address = get_conditional_orders_address(&trader_account)?;
    let co = chain::account_data(&rpc, co_address)
        .await?
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no conditional-orders account"))?;
    let before = ConditionalOrders::try_from_account_bytes(&co)?;
    let live = report::live_stops(&before, asset_id, side);
    println!(
        "trader {trader_account} at slot {}: {symbol} {side:?} {base} base lots",
        t.slot
    );
    println!("  position authority {}", t.position_authority);
    println!(
        "  live orders on {symbol} (index, less-than, greater-than): {:?}",
        report::live_legs(&before, asset_id)
    );

    let mark_ticks = calc.price_to_ticks(mark)?.as_inner();
    let tp_ticks = calc.price_to_ticks(take_profit)?.as_inner();
    let config = BracketConfig {
        trail: TrailConfig {
            side,
            trail: Trail::Bps(trail_bps),
            min_step: 1,
            min_interval_slots: 0,
        },
        take_profit: tp_ticks,
    };
    let (_, armed) = Bracket::arm(
        config,
        t.slot,
        mark_ticks,
        live.first().map(|(_, p)| *p),
        pao::trailing::DEFAULT_BACKSTOP_SLOTS,
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let Step::Armed {
        stop: stop_ticks,
        take_profit: tp_ticks,
        ..
    } = armed
    else {
        unreachable!()
    };
    let stop = NativeStop::with_slippage(side, stop_ticks, 200);
    let tp = NativeStop::with_slippage(side, tp_ticks, 200);
    println!(
        "bracket at mark {}: stop leg {} (IOC at {}), take-profit leg {} (IOC at {})",
        price(mark_ticks),
        price(stop_ticks),
        price(stop.execution_ticks),
        price(tp_ticks),
        price(tp.execution_ticks),
    );

    let pa_lamports = chain::lamports(&rpc, t.position_authority).await?;
    let fee_payer = if pa_lamports > 0 {
        t.position_authority
    } else {
        t.authority
    };
    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let ixs = match live.first() {
        Some((index, _)) => {
            println!("replacing the trader's stop #{index} (cancel + place, one transaction)");
            executor.ratchet_bracket(who, &metadata, &symbol, *index, stop, tp)?
        }
        None => vec![executor.wrap(
            executor.place_bracket(who, &metadata, &symbol, stop, tp)?,
            who,
        )?],
    };
    let tx = unsigned_transaction(&ixs, fee_payer);
    let sim = simulate_reading(&rpc, &tx, &[co_address]).await?;
    println!(
        "\n== real position authority, flight: {} bytes, slot {}, units {:?}, err {} (simulated, never sent)",
        tx.len(),
        sim.slot,
        sim.units_consumed,
        sim.err.as_ref().map_or("none".into(), |e| e.to_string())
    );
    for l in sim
        .logs
        .iter()
        .filter(|l| l.contains("failed") || l.contains("Error"))
    {
        println!("  {l}");
    }
    if sim.err.is_none()
        && let Some(Some(after)) = sim.accounts.first()
    {
        let after = ConditionalOrders::try_from_account_bytes(after)?;
        let legs = report::live_legs(&after, asset_id);
        println!("  live orders on {symbol} after (index, less-than, greater-than): {legs:?}");
        for (i, less, greater) in &legs {
            println!(
                "    #{i}: less-than {}, greater-than {}",
                less.map_or("-".into(), |p| price(p).to_string()),
                greater.map_or("-".into(), |p| price(p).to_string()),
            );
        }
        if let Some((index, _, _)) = legs.first() {
            keeper_rehearsal(
                &executor, &metadata, &rpc, who, fee_payer, &symbol, &ixs, *index, side, mark_ticks,
            )
            .await?;
        }
    }
    Ok(())
}

/// Does Phoenix retire the other leg when one fires? Re-runs the bracket placement with the
/// take-profit leg moved just through the mark, then Phoenix's `ExecuteConditionalOrders` for
/// that leg, "signed" by Phoenix's market authority with signature checks off, in one
/// simulated transaction. Then decodes what is left of the order and the position.
#[allow(clippy::too_many_arguments)]
async fn keeper_rehearsal(
    executor: &Executor<'_>,
    metadata: &phoenix_rise::api::PhoenixMetadata,
    rpc: &SolanaRpc,
    who: Delegation,
    fee_payer: Pubkey,
    symbol: &str,
    placed: &[solana_instruction::Instruction],
    index: u8,
    side: pao::trailing::PositionSide,
    mark_ticks: u64,
) -> anyhow::Result<()> {
    use pao::executor::{NativeStop, simulate_reading};
    use pao::trailing::PositionSide;
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::conditional_order::{
        ConditionalOrderKeeperAccounts, create_execute_conditional_orders_ix,
    };
    use phoenix_rise::ix::prelude::{Direction, get_conditional_orders_address};

    let market = metadata
        .get_market(symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    let keys = metadata.keys();
    let authority: Pubkey = keys.current_authorities.market_authority.parse()?;
    // 0.5% through the mark, so the leg's trigger is met.
    let (tp_trigger, direction) = match side {
        PositionSide::Long => (mark_ticks * 995 / 1000, Direction::GreaterThan),
        PositionSide::Short => (mark_ticks * 1005 / 1000, Direction::LessThan),
    };
    let stop_trigger = match side {
        PositionSide::Long => tp_trigger * 98 / 100,
        PositionSide::Short => tp_trigger * 102 / 100,
    };
    let stop = NativeStop::with_slippage(side, stop_trigger, 200);
    let tp = NativeStop::with_slippage(side, tp_trigger, 200);
    let mut ixs: Vec<_> = placed[..placed.len() - 1].to_vec();
    ixs.push(executor.wrap(
        executor.place_bracket(who, metadata, symbol, stop, tp)?,
        who,
    )?);
    let parse = |s: &String| -> anyhow::Result<Pubkey> { Ok(s.parse()?) };
    let accounts = ConditionalOrderKeeperAccounts::builder()
        .signer(authority)
        .market_authority(authority)
        .trader_account(who.trader_account)
        .perp_asset_map(parse(&keys.perp_asset_map)?)
        .orderbook(parse(&market.market_pubkey)?)
        .global_trader_index(
            keys.global_trader_index
                .iter()
                .map(parse)
                .collect::<anyhow::Result<_>>()?,
        )
        .active_trader_buffer(
            keys.active_trader_buffer
                .iter()
                .map(parse)
                .collect::<anyhow::Result<_>>()?,
        )
        .build()?;
    ixs.push(create_execute_conditional_orders_ix(accounts, index, direction)?.into());
    let co_address = get_conditional_orders_address(&who.trader_account)?;
    let tx = unsigned_transaction(&ixs, fee_payer);
    let sim = simulate_reading(rpc, &tx, &[co_address, who.trader_account]).await?;
    println!(
        "\n== keeper rehearsal: take-profit leg placed through the mark, then ExecuteConditionalOrders #{index} {direction:?} as Phoenix's market authority {authority} (signature checks off, simulated, never sent): {} bytes, units {:?}, err {}",
        tx.len(),
        sim.units_consumed,
        sim.err.as_ref().map_or("none".into(), |e| e.to_string())
    );
    for l in sim
        .logs
        .iter()
        .filter(|l| l.contains("failed") || l.contains("Error"))
    {
        println!("  {l}");
    }
    if sim.err.is_none() {
        let asset_id = market.asset_id;
        if let Some(Some(after)) = sim.accounts.first() {
            let after = ConditionalOrders::try_from_account_bytes(after)?;
            println!(
                "  live orders on {symbol} after the firing (index, less-than, greater-than): {:?}",
                report::live_legs(&after, asset_id)
            );
        }
        if let Some(Some(trader)) = sim.accounts.get(1) {
            println!(
                "  position after the firing: {} base lots",
                chain::base_lots(trader, u64::from(asset_id))?
            );
        }
        let fills = sim
            .events
            .iter()
            .filter(|e| {
                matches!(e, phoenix_rise::events::MarketEvent::TradeSummary(t)
                    if t.trader == who.trader_account.to_bytes())
            })
            .count();
        println!("  keeper fill events for the trader: {fills}");
    }
    Ok(())
}

async fn time_exit(
    trader_account: Pubkey,
    symbol: String,
    at: &str,
    close_pct: u8,
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::simulate_reading;
    use pao::orders::time_exit::{Step, TimeExit};
    use pao::trailing::PositionSide;

    let iso = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(ms).map_or_else(
            || format!("{ms} ms"),
            |t| t.format("%Y-%m-%d %H:%M:%S%.3f UTC").to_string(),
        )
    };
    let now_ms = || -> anyhow::Result<i64> {
        Ok(i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis(),
        )?)
    };
    let at_ms = if at == "now" { now_ms()? } else { at.parse()? };

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
        .asset_id;
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();
    let t = chain::trader(&rpc, trader_account).await?;
    let base = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, b)| *b)
        .filter(|b| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    println!(
        "trader {trader_account} at slot {}: {symbol} {side:?} {base} base lots",
        t.slot
    );
    let mut exit = TimeExit::new(
        &format!("{trader_account}-{symbol}"),
        side,
        at_ms,
        close_pct,
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "time exit: close {close_pct}% reduce-only at {} · client order id {:#034x}",
        iso(at_ms),
        exit.client_order_id()
    );
    let now = now_ms()?;
    let Some(Step::Fired { .. }) = exit.on_clock(now) else {
        println!(
            "now {}: not yet, fires in {:.1} min",
            iso(now),
            (at_ms - now) as f64 / 60_000.0
        );
        return Ok(());
    };
    println!("now {}: FIRED", iso(now));

    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let mut slot = t.slot;
    let mut position = base;
    for _ in 0..3 {
        match exit.on_position(slot, position) {
            Some(Step::Close {
                base_lots,
                client_order_id,
                ..
            }) => {
                let mark_price = mark(&symbol, "live").await?;
                let (order_side, limit_price) = match side {
                    PositionSide::Long => (Side::Ask, mark_price * (1.0 - SLIPPAGE)),
                    PositionSide::Short => (Side::Bid, mark_price * (1.0 + SLIPPAGE)),
                };
                let ioc = ReduceOnlyIoc {
                    symbol: symbol.clone(),
                    side: order_side,
                    base_lots,
                    limit_price,
                    client_order_id,
                };
                let ix = executor.wrap(executor.reduce_only_ioc(who, &ioc).await?, who)?;
                let sim = simulate_reading(
                    &rpc,
                    &unsigned_transaction(&[ix], t.authority),
                    &[trader_account],
                )
                .await?;
                println!(
                    "CLOSE {base_lots} of {} lots, limit {limit_price:.4}, signed by position authority {} (simulated, never sent)\n    sim at slot {}: {}",
                    position.unsigned_abs(),
                    t.position_authority,
                    sim.slot,
                    report::fill_report(&sim, trader_account, asset_id)?
                );
                exit.close_settled(sim.slot);
                slot = sim.slot;
                match (&sim.err, sim.accounts.first()) {
                    (None, Some(Some(data))) => {
                        position = chain::base_lots(data, u64::from(asset_id))?;
                    }
                    _ => {
                        println!(
                            "  the close didn't land in simulation; a live engine retries from the next read"
                        );
                        break;
                    }
                }
            }
            Some(step) => {
                println!("position {position} at slot {slot}: {step:?}");
                break;
            }
            None => break,
        }
    }
    println!(
        "second clock read at {}: {:?} (it fires once)",
        iso(now_ms()?),
        exit.on_clock(now_ms()?)
    );
    Ok(())
}

/// Live marks for `symbols`, waiting up to 10 s for each.
async fn live_marks(symbols: &[String]) -> anyhow::Result<std::collections::BTreeMap<String, f64>> {
    let mut marks = std::collections::BTreeMap::new();
    if symbols.is_empty() {
        return Ok(marks);
    }
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let (_feed, mut rx) = pao::feed::subscribe(symbols, until)?;
    while marks.len() < symbols.len() {
        let Some(tick) = rx.recv().await else { break };
        if tick.mark_price > 0.0 {
            marks.insert(tick.symbol, tick.mark_price);
        }
    }
    for s in symbols {
        anyhow::ensure!(marks.contains_key(s), "no live {s} mark in 10s");
    }
    Ok(marks)
}

/// The drawdown guard over recorded marks. Positions and entry costs are the trader's as
/// they are now; marks come from the recording (markets it doesn't hold are pinned at their
/// live mark). When the loss reaches `max_loss_usdc`, every position is closed with a
/// Flight-wrapped reduce-only IOC sized from the read, simulated against the account and
/// book as they are now; each simulated post-state is fed back as the next read.
async fn guard(
    trader_account: Pubkey,
    max_loss_usdc: f64,
    recording: &str,
    force_snapshot: bool,
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::simulate_reading;
    use pao::orders::guard::{
        DrawdownGuard, Position, Step, positions_from_account, usdc_to_quote_lots,
    };
    use pao::trailing::PositionSide;
    use phoenix_rise::math::quantities::Ticks;

    let exchange = std::fs::read("data/exchange/exchange.json")?;
    let metadata = metadata_from_json(&exchange)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();
    let symbol_of: std::collections::BTreeMap<u64, String> = metadata
        .symbols()
        .filter_map(|s| Some((u64::from(metadata.get_market(s)?.asset_id), s.clone())))
        .collect();
    let symbol = |a: u64| {
        symbol_of
            .get(&a)
            .cloned()
            .unwrap_or_else(|| format!("asset {a}"))
    };
    let calc = |s: &str| {
        metadata
            .get_market_calculator(s)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("unknown {s}"))
    };
    // Quote lots per base lot.
    let to_mark = |s: &str, price: f64| -> anyhow::Result<u64> {
        let c = calc(s)?;
        Ok(c.price_to_ticks(price)?.as_inner() * c.tick_size.as_inner())
    };
    let max_loss = usdc_to_quote_lots(max_loss_usdc)
        .ok_or_else(|| anyhow::anyhow!("max loss must be a positive USDC amount"))?;

    let t = chain::trader(&rpc, trader_account).await?;
    let data = chain::account_data(&rpc, trader_account)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no account {trader_account}"))?;
    let mut read: Vec<Position> = positions_from_account(&data)?
        .into_iter()
        .filter(|p| p.base_lots != 0)
        .collect();
    anyhow::ensure!(!read.is_empty(), "{trader_account} has no open positions");
    println!("trader {trader_account} at slot {}", t.slot);
    println!(
        "  position authority {} (signs; simulated, never sent)",
        t.position_authority
    );
    for p in &read {
        let s = symbol(p.asset_id);
        let c = calc(&s)?;
        let entry = p.virtual_quote_lots.map(|vq| {
            vq.unsigned_abs() as f64
                / p.base_lots.unsigned_abs() as f64
                / c.tick_size.as_inner() as f64
        });
        println!(
            "  {s} {} {} lots, entry {}",
            if p.base_lots > 0 { "long" } else { "short" },
            p.base_lots.unsigned_abs(),
            entry.map_or("unknown".into(), |e| format!(
                "{:.4}",
                c.ticks_to_price(Ticks::new(e.round() as u64))
            ))
        );
    }

    let file = std::fs::read(recording)?;
    let ticks: Vec<pao::mark::MarkTick> = det::file::decode_log_file(&file)?
        .into_iter()
        .filter(|r| r.source == det::Source::Event)
        .filter_map(|r| {
            let (_, b) = r.payload.split_first()?;
            <pao::mark::MarkTick as det::Recordable>::decode(b)
        })
        .collect();
    let first_slot = ticks
        .first()
        .ok_or_else(|| anyhow::anyhow!("{recording} has no marks"))?
        .slot;
    let held: Vec<String> = read.iter().map(|p| symbol(p.asset_id)).collect();
    let live = live_marks(&held).await?;
    println!(
        "recording {recording}; marks are the recording's, simulations run against the account and book as they are now"
    );
    let mut guard = DrawdownGuard::new(format!("guard-{trader_account}"), max_loss, force_snapshot)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    for s in &held {
        if !ticks.iter().any(|t| &t.symbol == s) {
            println!(
                "  {s} isn't in the recording: pinned at its live mark {}",
                live[s]
            );
            guard.on_mark(
                metadata
                    .get_market(s)
                    .map(|m| u64::from(m.asset_id))
                    .unwrap_or(0),
                first_slot,
                to_mark(s, live[s])?,
            );
        }
    }
    guard.on_positions(first_slot, &read);
    println!(
        "guard: close every position reduce-only when unrealized loss reaches {max_loss_usdc} USDC\n"
    );

    let mut tripped_at = None;
    let mut last_print = 0;
    let mut low: Option<(i64, u64)> = None;
    for tick in &ticks {
        let Some(m) = metadata.get_market(&tick.symbol) else {
            continue;
        };
        let step = guard.on_mark(
            u64::from(m.asset_id),
            tick.slot,
            to_mark(&tick.symbol, tick.mark_price)?,
        );
        if let Some(pnl) = guard.pnl()
            && low.is_none_or(|(l, _)| pnl < l)
        {
            low = Some((pnl, tick.slot));
        }
        if tick.slot >= last_print + 300 || step.is_some() {
            last_print = tick.slot;
            println!(
                "slot {}  {} {}  {}",
                tick.slot,
                tick.symbol,
                tick.mark_price,
                guard.view(symbol).detail
            );
        }
        if let Some(Step::Tripped { slot, .. }) = step {
            tripped_at = Some(slot);
            break;
        }
    }
    let Some(slot) = tripped_at else {
        let low = low.map_or("no PnL".into(), |(l, s)| {
            format!("lowest {:.2} USDC at slot {s}", l as f64 / 1e6)
        });
        println!(
            "\nthe loss never reached {max_loss_usdc} USDC in the recording ({low}); nothing to close"
        );
        return Ok(());
    };

    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    for read_slot in (slot + 1..).take(3) {
        let steps = guard.on_positions(read_slot, &read);
        if steps.is_empty() {
            break;
        }
        let mut next = read.clone();
        for step in steps {
            match step {
                Step::Close {
                    slot,
                    asset_id,
                    side,
                    base_lots,
                    client_order_id,
                } => {
                    let s = symbol(asset_id);
                    let mark = live[&s];
                    let (order_side, limit) = match side {
                        PositionSide::Long => (Side::Ask, mark * (1.0 - SLIPPAGE)),
                        PositionSide::Short => (Side::Bid, mark * (1.0 + SLIPPAGE)),
                    };
                    let ioc = ReduceOnlyIoc {
                        symbol: s.clone(),
                        side: order_side,
                        base_lots,
                        limit_price: limit,
                        client_order_id,
                    };
                    let ix = executor.wrap(executor.reduce_only_ioc(who, &ioc).await?, who)?;
                    let sim = simulate_reading(
                        &rpc,
                        &unsigned_transaction(&[ix], t.authority),
                        &[trader_account],
                    )
                    .await?;
                    println!(
                        "slot {slot}  close {base_lots} {s} lots ({side:?}) reduce-only, limit {limit:.4} (live mark {mark} ±1%), client order id {client_order_id:#034x}\n    sim at slot {}: {}",
                        sim.slot,
                        report::fill_report(&sim, trader_account, u32::try_from(asset_id)?)?
                    );
                    guard.close_settled(asset_id, slot + 1);
                    if let (None, Some(Some(after))) = (&sim.err, sim.accounts.first()) {
                        let left = chain::base_lots(after, asset_id)?;
                        for p in next.iter_mut().filter(|p| p.asset_id == asset_id) {
                            p.base_lots = left;
                        }
                    }
                }
                Step::Tripped { .. } => {}
                Step::Done { slot } => {
                    println!("slot {slot}  done: the read shows every position closed");
                }
            }
        }
        next.retain(|p| p.base_lots != 0);
        read = next;
    }
    if guard.phase() != pao::orders::guard::Phase::Done {
        println!("still open after 3 rounds: {read:?}");
    }
    Ok(())
}

async fn breakeven(
    trader_account: Pubkey,
    symbol: String,
    trigger_pct: f64,
    mark: f64,
    builder: Pubkey,
) -> anyhow::Result<()> {
    use pao::executor::{NativeStop, simulate_reading};
    use pao::orders::breakeven::{Breakeven, Step, pct_to_bps};
    use pao::trailing::PositionSide;
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::accounts::trader::Trader;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    use phoenix_rise::math::market_math::RoundingMode;
    use phoenix_rise::math::quantities::{BaseLots, QuoteLots, Ticks};

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?
        .asset_id;
    let calc = metadata
        .get_market_calculator(&symbol)
        .expect("known market");
    let price = |t: u64| calc.ticks_to_price(Ticks::new(t));
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();

    let t = chain::trader(&rpc, trader_account).await?;
    let data = chain::account_data(&rpc, trader_account)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no account {trader_account}"))?;
    let (base, vq) = Trader::try_from_account_bytes(&data)?
        .positions()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map(|(_, p)| {
            let p = p.to_position();
            (
                p.base_lot_position.as_inner(),
                p.virtual_quote_lot_position.as_inner(),
            )
        })
        .filter(|(b, _)| *b != 0)
        .ok_or_else(|| anyhow::anyhow!("{trader_account} has no {symbol} position"))?;
    let side = if base > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    anyhow::ensure!(vq != 0, "the {symbol} position has no entry price");
    let entry_price = calc.price_from_lots(
        BaseLots::new(base.unsigned_abs()),
        QuoteLots::new(vq.unsigned_abs()),
    );
    // Round the stop to the side that doesn't lose: up for a long, down for a short.
    let entry = calc
        .price_to_ticks_rounded(
            entry_price,
            match side {
                PositionSide::Long => RoundingMode::Ceil,
                PositionSide::Short => RoundingMode::Floor,
            },
        )?
        .as_inner();
    let co_address = get_conditional_orders_address(&trader_account)?;
    let live = match chain::account_data(&rpc, co_address).await? {
        Some(co) => report::live_stops(
            &ConditionalOrders::try_from_account_bytes(&co)?,
            asset_id,
            side,
        ),
        None => Vec::new(),
    };
    println!(
        "trader {trader_account} at slot {}: {symbol} {side:?} {base} base lots, entry {entry_price:.4} (stop at {entry} ticks, {})",
        t.slot,
        price(entry)
    );
    println!("  position authority {}", t.position_authority);
    println!("  live native stops on {symbol}: {live:?}");

    let bps = pct_to_bps(trigger_pct).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut order = Breakeven::new(side, entry, bps, live.first().map(|(_, t)| *t))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "breakeven at +{trigger_pct}% ({bps} bps): trigger {} ticks ({})",
        order.trigger(),
        price(order.trigger())
    );
    let mark_ticks = calc.price_to_ticks(mark)?.as_inner();
    let Some(step) = order.on_mark(t.slot, mark_ticks) else {
        println!(
            "mark {mark} ({mark_ticks} ticks) hasn't reached the trigger: armed, nothing to send"
        );
        return Ok(());
    };
    println!("mark {mark} ({mark_ticks} ticks): {step:?}");
    let Step::Moved { stop, replaces, .. } = step else {
        println!("the live stop is already at or past entry: nothing to send");
        return Ok(());
    };
    let native = NativeStop::with_slippage(side, stop, 200);
    println!(
        "stop -> {} (entry), IOC at {}",
        price(stop),
        price(native.execution_ticks)
    );

    let pa_lamports = chain::lamports(&rpc, t.position_authority).await?;
    let fee_payer = if pa_lamports > 0 {
        t.position_authority
    } else {
        t.authority
    };
    println!("fee payer {fee_payer} (position authority holds {pa_lamports} lamports)");
    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    let ixs = match (replaces, live.first()) {
        (Some(_), Some((index, _))) => executor.ratchet(who, &metadata, &symbol, *index, native)?,
        _ => vec![executor.wrap(executor.place_stop(who, &metadata, &symbol, native)?, who)?],
    };
    let tx = unsigned_transaction(&ixs, fee_payer);
    let sim = simulate_reading(&rpc, &tx, &[co_address]).await?;
    println!(
        "\n== real position authority, flight: {} bytes, slot {}, units {:?}, err {}",
        tx.len(),
        sim.slot,
        sim.units_consumed,
        sim.err.as_ref().map_or("none".into(), |e| e.to_string())
    );
    for l in sim
        .logs
        .iter()
        .filter(|l| l.contains("failed") || l.contains("Phoenix"))
    {
        println!("  {l}");
    }
    if sim.err.is_none()
        && let Some(Some(after)) = sim.accounts.first()
    {
        let after = report::live_stops(
            &ConditionalOrders::try_from_account_bytes(after)?,
            asset_id,
            side,
        );
        println!("  live native stops after: {after:?}");
    }
    Ok(())
}

async fn protect(trader_account: Pubkey, trail_bps: u32, builder: Pubkey) -> anyhow::Result<()> {
    use std::collections::BTreeMap;

    use pao::executor::{NativeStop, simulate_reading};
    use pao::orders::auto_protect::{AutoProtect, Step as PlanStep};
    use pao::trailing::{PositionSide, Step, Trail, TrailConfig, TrailingStop};
    use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
    use phoenix_rise::ix::prelude::get_conditional_orders_address;
    use phoenix_rise::math::quantities::Ticks;

    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let executor = Executor::new(&metadata, store, builder);
    let rpc = SolanaRpc::from_env();
    let symbols: BTreeMap<u64, String> = metadata
        .exchange()
        .markets
        .values()
        .map(|m| (u64::from(m.asset_id), m.symbol.clone()))
        .collect();

    let t = chain::trader(&rpc, trader_account).await?;
    let positions: BTreeMap<String, i64> = t
        .positions
        .iter()
        .filter_map(|(id, lots)| Some((symbols.get(id)?.clone(), *lots)))
        .collect();
    println!(
        "trader {trader_account} at slot {}: positions {positions:?}",
        t.slot
    );
    println!("  position authority {}", t.position_authority);
    let mut plan = AutoProtect::new(trail_bps, None).map_err(|e| anyhow::anyhow!("{e}"))?;
    let steps = plan.on_positions(&positions);
    println!("auto_protect at {trail_bps} bps: {steps:?}");
    anyhow::ensure!(!steps.is_empty(), "{trader_account} has no open position");
    let again = plan.on_positions(&positions);
    println!("the same read again: {again:?}");

    let co_address = get_conditional_orders_address(&trader_account)?;
    let co = chain::account_data(&rpc, co_address).await?;
    let pa_lamports = chain::lamports(&rpc, t.position_authority).await?;
    let fee_payer = if pa_lamports > 0 {
        t.position_authority
    } else {
        t.authority
    };
    println!("fee payer {fee_payer} (position authority holds {pa_lamports} lamports)");
    let who = Delegation {
        trader_account,
        signer: t.position_authority,
        subaccount_index: t.subaccount_index,
    };
    for step in steps {
        let PlanStep::Arm { symbol, side } = step else {
            continue;
        };
        let side = PositionSide::from(side);
        let market = metadata.get_market(&symbol).expect("known market");
        let calc = metadata
            .get_market_calculator(&symbol)
            .expect("known market");
        let price = |t: u64| calc.ticks_to_price(Ticks::new(t));
        let live = match &co {
            Some(co) => report::live_stops(
                &ConditionalOrders::try_from_account_bytes(co)?,
                market.asset_id,
                side,
            ),
            None => Vec::new(),
        };
        let mark = mark_now(&symbol).await?;
        let mark_ticks = calc.price_to_ticks(mark)?.as_inner();
        let config = TrailConfig {
            side,
            trail: Trail::Bps(trail_bps),
            min_step: 1,
            min_interval_slots: 0,
        };
        let armed = match live.first() {
            Some((_, l)) => TrailingStop::arm_over(config, t.slot, mark_ticks, *l),
            None => TrailingStop::arm(config, t.slot, mark_ticks),
        }
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .1;
        println!("\n== {symbol} {side:?}: mark {mark}, live stops {live:?}: {armed:?}");
        let Step::Armed { stop, .. } = armed else {
            println!(
                "  the trader's own stop is at least as tight: the trail starts from it, nothing to send"
            );
            continue;
        };
        let native = NativeStop::with_slippage(side, stop, 200);
        println!(
            "  stop at {} ticks ({}), IOC at {}",
            stop,
            price(stop),
            price(native.execution_ticks)
        );
        let ixs = match live.first() {
            Some((index, _)) => executor.ratchet(who, &metadata, &symbol, *index, native)?,
            None => {
                vec![executor.wrap(executor.place_stop(who, &metadata, &symbol, native)?, who)?]
            }
        };
        let tx = unsigned_transaction(&ixs, fee_payer);
        let sim = simulate_reading(&rpc, &tx, &[co_address]).await?;
        println!(
            "  real position authority, flight: {} bytes, slot {}, units {:?}, err {}",
            tx.len(),
            sim.slot,
            sim.units_consumed,
            sim.err.as_ref().map_or("none".into(), |e| e.to_string())
        );
        for l in sim
            .logs
            .iter()
            .filter(|l| l.contains("failed") || l.contains("Phoenix"))
        {
            println!("  {l}");
        }
        if sim.err.is_none()
            && let Some(Some(after)) = sim.accounts.first()
        {
            let after = report::live_stops(
                &ConditionalOrders::try_from_account_bytes(after)?,
                market.asset_id,
                side,
            );
            println!("  live native stops after: {after:?}");
        }
    }
    Ok(())
}
