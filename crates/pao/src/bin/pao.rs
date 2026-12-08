//! `pao demo`: the engine on one real trader's position, as it runs, in shadow mode.
//!
//! `pao register-page` serves the page that registers the user's own wallet as a Flight
//! builder: see `register_page.rs`.
//!
//! ```text
//! pao demo <trader_account> <SYMBOL> [--trail BPS] [--cross "REF below|above LEVEL close PCT|stop PRICE"]...
//!          (--replay <recording.det> [--speed N] | --live <secs>)
//!          [--stand-in-builder] [--backstop-slots N]
//! ```
//!
//! Marks come from a recording, paced by when each mark arrived (`--speed` times faster), or from
//! Phoenix's live WebSocket. Each step that needs a transaction is built as the engine would
//! send it, signed by the trader's position authority, and simulated against mainnet as the
//! account is now. Nothing is signed or sent. A simulated close updates the position the
//! demo shows, so later steps see it; the chain itself never changes.

#[path = "pao/delegation.rs"]
mod delegation;
#[path = "pao/health.rs"]
mod health;
#[path = "pao/liqguard.rs"]
mod liqguard;
#[path = "pao/livecheck.rs"]
mod livecheck;
#[path = "pao/register_page.rs"]
mod register_page;

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write as _};
use std::time::Duration;

use pao::chain;
use pao::core::{CrossFiring, Engine, EngineStep, TimelineEntry, TrailingSpec};
use pao::cross::{Action, CrossOrder, Step as CrossStep, When};
use pao::executor::{
    Delegation, Executor, NativeStop, ReduceOnlyIoc, Simulation, metadata_from_json, our_builder,
    simulate_reading, stand_in_builder, store_from_json, unsigned_transaction,
};
use pao::mark::MarkTick;
use pao::report;
use pao::rpc::SolanaRpc;
use pao::trailing::{Backstop, PositionSide, Step, Trail, TrailConfig};
use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
use phoenix_rise::events::MarketEvent;
use phoenix_rise::ix::prelude::get_conditional_orders_address;
use phoenix_rise::ix::types::Side;
use phoenix_rise::math::quantities::{BaseLots, QuoteLots, Ticks};
use solana_pubkey::Pubkey;

const SLIPPAGE: f64 = 0.01;
const STOP_SLIPPAGE_BPS: u32 = 200;

enum Source {
    Replay { file: String, speed: f64 },
    Live { secs: u64 },
}

struct Args {
    trader: Pubkey,
    symbol: String,
    trail_bps: Option<u32>,
    cross: Vec<String>,
    source: Source,
    builder: Pubkey,
    stand_in: bool,
    backstop_slots: u64,
}

const USAGE: &str = "usage: pao demo <trader_account> <SYMBOL> [--trail BPS] \
    [--cross \"REF below|above LEVEL close PCT|stop PRICE\"]... \
    (--replay <recording.det> [--speed N] | --live <secs>) \
    [--stand-in-builder] [--backstop-slots N]";

fn parse(mut args: Vec<String>) -> anyhow::Result<Args> {
    anyhow::ensure!(args.first().map(String::as_str) == Some("demo"), "{USAGE}");
    args.remove(0);
    let mut take = |flag: &str| -> anyhow::Result<Option<String>> {
        let Some(i) = args.iter().position(|a| a == flag) else {
            return Ok(None);
        };
        anyhow::ensure!(i + 1 < args.len(), "{flag} needs a value");
        let v = args.remove(i + 1);
        args.remove(i);
        Ok(Some(v))
    };
    let trail_bps = take("--trail")?.map(|s| s.parse()).transpose()?;
    let mut cross = Vec::new();
    while let Some(c) = take("--cross")? {
        cross.push(c);
    }
    let speed = take("--speed")?
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(8.0);
    let source = match (take("--replay")?, take("--live")?) {
        (Some(file), None) => Source::Replay { file, speed },
        (None, Some(secs)) => Source::Live {
            secs: secs.parse()?,
        },
        _ => anyhow::bail!("give one of --replay or --live\n{USAGE}"),
    };
    let backstop_slots = take("--backstop-slots")?
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(pao::trailing::DEFAULT_BACKSTOP_SLOTS);
    let stand_in = match args.iter().position(|a| a == "--stand-in-builder") {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    anyhow::ensure!(args.len() == 2, "{USAGE}");
    anyhow::ensure!(
        trail_bps.is_some() || !cross.is_empty(),
        "arm at least one order: --trail or --cross\n{USAGE}"
    );
    Ok(Args {
        trader: args[0].parse()?,
        symbol: args[1].clone(),
        trail_bps,
        cross,
        source,
        builder: if stand_in {
            stand_in_builder()
        } else {
            our_builder()
        },
        stand_in,
        backstop_slots,
    })
}

/// Terminal styling, off when stdout isn't a terminal or `NO_COLOR` is set.
struct Style {
    tty: bool,
}

impl Style {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.tty {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn ok(&self, s: &str) -> String {
        self.paint("32", s)
    }
    fn bad(&self, s: &str) -> String {
        self.paint("31", s)
    }
    fn hot(&self, s: &str) -> String {
        self.paint("33;1", s)
    }
    fn key(&self, s: &str) -> String {
        self.paint("36", s)
    }
}

#[derive(Default)]
struct Tally {
    sims: u32,
    failed: u32,
    builder_fee_quote_lots: u64,
}

struct Demo<'a> {
    args: &'a Args,
    style: Style,
    metadata: &'a phoenix_rise::api::PhoenixMetadata,
    executor: Executor<'a>,
    rpc: SolanaRpc,
    who: Delegation,
    fee_payer: Pubkey,
    asset_id: u32,
    side: PositionSide,
    /// The position the demo shows, in signed base lots: read from chain at the start, then
    /// moved by simulated closes.
    position: i64,
    stop_index: Option<u8>,
    co_address: Pubkey,
    /// Milliseconds since the first mark: recorded arrival time in a replay, wall clock live.
    elapsed_ms: u64,
    status_shown: bool,
    tally: Tally,
    /// Each cross order's reference symbol, by order id.
    refs: BTreeMap<String, String>,
    /// The last backstop outcome shown, and how many identical retries followed it.
    quiet: Option<(String, u32)>,
}

impl<'a> Demo<'a> {
    fn calc(&self) -> &'a phoenix_rise::math::MarketCalculator {
        self.metadata
            .get_market_calculator(&self.args.symbol)
            .expect("known market")
    }

    fn price(&self, ticks: u64) -> String {
        format!("{:.2}", self.calc().ticks_to_price(Ticks::new(ticks)))
    }

    fn lots(&self, lots: u64) -> String {
        format!(
            "{lots} lots ({} {})",
            self.calc().base_lots_to_units(BaseLots::new(lots)),
            self.args.symbol
        )
    }

    fn clear_status(&mut self) {
        if self.status_shown {
            print!("\r\x1b[2K");
            self.status_shown = false;
        }
    }

    fn line(&mut self, text: &str) {
        self.clear_status();
        let secs = self.elapsed_ms / 1000;
        println!(
            "{} {text}",
            self.style
                .dim(&format!("t+{:02}:{:02}", secs / 60, secs % 60))
        );
    }

    fn result(&mut self, text: String) {
        self.clear_status();
        println!("        {text}");
    }

    fn status(&mut self, engine: &Engine<'_>, slot: u64, marks: &BTreeMap<String, f64>) {
        if !self.style.tty {
            return;
        }
        let mut s: Vec<String> = marks.iter().map(|(k, v)| format!("{k} {v}")).collect();
        if let Some(t) = engine.trailing("trail") {
            s.push(format!(
                "high {}  stop {}",
                self.price(t.high()),
                self.price(t.stop())
            ));
        }
        s.push(format!("position {}", self.position));
        print!(
            "\r\x1b[2K{}",
            self.style.dim(&format!("  slot {slot}  {}", s.join("  ")))
        );
        let _ = std::io::stdout().flush();
        self.status_shown = true;
    }

    fn open_lots(&self) -> u64 {
        match self.side {
            PositionSide::Long => self.position.max(0).unsigned_abs(),
            PositionSide::Short => self.position.min(0).unsigned_abs(),
        }
    }

    async fn simulate(
        &mut self,
        ixs: &[solana_instruction::Instruction],
        read: Pubkey,
    ) -> anyhow::Result<Simulation> {
        let sim = simulate_reading(
            &self.rpc,
            &unsigned_transaction(ixs, self.fee_payer),
            &[read],
        )
        .await?;
        self.tally.sims += 1;
        if sim.err.is_some() {
            self.tally.failed += 1;
        }
        Ok(sim)
    }

    /// Cancel the trader's live stop and place ours, Flight-wrapped, then show the stop as
    /// the simulation left it on chain.
    async fn ratchet(&mut self, trigger: u64) -> anyhow::Result<()> {
        let index = self.stop_index.expect("a trail needs a live stop");
        let stop = NativeStop::with_slippage(self.side, trigger, STOP_SLIPPAGE_BPS);
        let ixs = self
            .executor
            .ratchet(self.who, self.metadata, &self.args.symbol, index, stop)?;
        let sim = self.simulate(&ixs, self.co_address).await?;
        let text = match (&sim.err, sim.accounts.first()) {
            (Some(e), _) => self.style.bad(&format!("sim FAILED {e}")),
            (None, Some(Some(after))) => {
                let stops = report::live_stops(
                    &ConditionalOrders::try_from_account_bytes(after)?,
                    self.asset_id,
                    self.side,
                );
                let shown: Vec<String> = stops
                    .iter()
                    .map(|(i, t)| format!("#{i} at {}", self.price(*t)))
                    .collect();
                self.style.ok(&format!(
                    "sim ok · cancel #{index} + Flight place · {} CU · on chain after: {}",
                    sim.units_consumed.unwrap_or(0),
                    shown.join(", ")
                ))
            }
            (None, _) => self.style.ok("sim ok"),
        };
        self.result(text);
        Ok(())
    }

    /// A Flight-wrapped reduce-only IOC for `base_lots` at `mark` less slippage.
    async fn close(
        &mut self,
        base_lots: u64,
        mark: u64,
        client_order_id: u128,
    ) -> anyhow::Result<()> {
        let text = self.close_text(base_lots, mark, client_order_id).await?;
        self.result(text);
        Ok(())
    }

    async fn close_text(
        &mut self,
        base_lots: u64,
        mark: u64,
        client_order_id: u128,
    ) -> anyhow::Result<String> {
        let mark_price = self.calc().ticks_to_price(Ticks::new(mark));
        let (side, limit) = match self.side {
            PositionSide::Long => (Side::Ask, mark_price * (1.0 - SLIPPAGE)),
            PositionSide::Short => (Side::Bid, mark_price * (1.0 + SLIPPAGE)),
        };
        let order = ReduceOnlyIoc {
            symbol: self.args.symbol.clone(),
            side,
            base_lots,
            limit_price: limit,
            client_order_id,
        };
        let ix = self.executor.wrap(
            self.executor.reduce_only_ioc(self.who, &order).await?,
            self.who,
        )?;
        let sim = self.simulate(&[ix], self.who.trader_account).await?;
        self.fill_text(&sim, base_lots, limit)
    }

    /// Prints how many backstop retries were folded into the last one shown.
    fn flush_quiet(&mut self) {
        if let Some((_, n)) = self.quiet.take()
            && n > 0
        {
            let text = self.style.dim(&format!(
                "[backstop] … retried {n} more times, every {} slots at the latest mark, with the same result",
                self.args.backstop_slots
            ));
            self.clear_status();
            println!("        {text}");
        }
    }

    fn fill_text(&mut self, sim: &Simulation, asked: u64, limit: f64) -> anyhow::Result<String> {
        if sim.err.is_some() {
            return Ok(self.style.bad(&format!(
                "sim {}",
                report::fill_report(sim, self.who.trader_account, self.asset_id)?
            )));
        }
        let calc = self.calc();
        let (mut base, mut quote, mut fee) = (0u64, 0u64, 0u64);
        for e in &sim.events {
            if let MarketEvent::TradeSummary(t) = e
                && t.trader == self.who.trader_account.to_bytes()
            {
                base += t.base_lots_filled.as_inner();
                quote += t.quote_lots_filled.as_inner();
                fee += t.fee_in_quote_lots.as_inner();
            }
        }
        let builder: u64 = sim
            .events
            .iter()
            .filter_map(|e| match e {
                MarketEvent::TraderCollateralTransferred(t) => Some(t.amount.as_inner()),
                _ => None,
            })
            .sum();
        self.tally.builder_fee_quote_lots += builder;
        // The simulation ran against the account as it is on chain, not the position the
        // demo shows, so move the shown position by what filled.
        let filled = i64::try_from(base).expect("fits");
        self.position = match self.side {
            PositionSide::Long => (self.position - filled).max(0),
            PositionSide::Short => (self.position + filled).min(0),
        };
        if base == 0 {
            return Ok(self.style.hot(&format!(
                "sim ok · reduce-only IOC for {asked} lots limited at {limit:.2}: no fill against today's book"
            )));
        }
        Ok(self.style.ok(&format!(
            "sim ok · {} CU · sold {} at avg {:.4} for {:.2} USDC · Phoenix fee {:.4} · builder fee {:.4} USDC (5 bps, Flight) · position after {}",
            sim.units_consumed.unwrap_or(0),
            self.lots(base),
            calc.price_from_lots(BaseLots::new(base), QuoteLots::new(quote)),
            calc.quote_lots_to_usd(QuoteLots::new(quote)),
            calc.quote_lots_to_usd(QuoteLots::new(fee)),
            calc.quote_lots_to_usd(QuoteLots::new(builder)),
            self.position
        ))
        .replace(
            "sold",
            if self.side == PositionSide::Long {
                "sold"
            } else {
                "bought back"
            },
        ))
    }

    async fn place_stop(&mut self, trigger: u64) -> anyhow::Result<bool> {
        let stop = NativeStop::with_slippage(self.side, trigger, STOP_SLIPPAGE_BPS);
        let ix = self.executor.wrap(
            self.executor
                .place_stop(self.who, self.metadata, &self.args.symbol, stop)?,
            self.who,
        )?;
        let sim = self.simulate(&[ix], self.co_address).await?;
        let text = match (&sim.err, sim.accounts.first()) {
            (Some(e), _) => self.style.bad(&format!("sim FAILED {e}")),
            (None, Some(Some(after))) => {
                let stops = report::live_stops(
                    &ConditionalOrders::try_from_account_bytes(after)?,
                    self.asset_id,
                    self.side,
                );
                let shown: Vec<String> = stops
                    .iter()
                    .map(|(i, t)| format!("#{i} at {}", self.price(*t)))
                    .collect();
                self.style.ok(&format!(
                    "sim ok · Flight place · {} CU · on chain after: {}",
                    sim.units_consumed.unwrap_or(0),
                    shown.join(", ")
                ))
            }
            (None, _) => self.style.ok("sim ok"),
        };
        self.result(text);
        Ok(sim.err.is_none())
    }

    async fn on_trail(
        &mut self,
        entry: TimelineEntry,
        backstop: &mut Option<(Backstop, u64)>,
    ) -> anyhow::Result<()> {
        let s = &self.style;
        match entry.step {
            Step::Armed {
                slot: _,
                mark,
                stop,
            } => {
                let text = format!(
                    "{} trailing stop at mark {} → native stop {}",
                    s.key("[trail] ARMED  "),
                    self.price(mark),
                    s.bold(&self.price(stop))
                );
                self.line(&text);
                self.ratchet(stop).await?;
            }
            Step::Ratcheted { slot: _, from, to } => {
                let text = format!(
                    "{} {} → {}",
                    s.key("[trail] RATCHET"),
                    self.price(from),
                    s.bold(&self.price(to))
                );
                self.line(&text);
                self.ratchet(to).await?;
            }
            Step::RateLimited { slot: _, wanted } => {
                let text = s.dim(&format!(
                    "[trail] rate limited: wants {}, waits for the next allowed slot",
                    self.price(wanted)
                ));
                self.line(&text);
            }
            Step::Crossed { slot, mark, stop } => {
                let text = format!(
                    "{} mark {} reached the stop {}: Phoenix's keeper fires the native stop (not simulated). Backstop due at slot {}",
                    s.hot("[trail] CROSSED"),
                    self.price(mark),
                    self.price(stop),
                    slot + self.args.backstop_slots
                );
                self.line(&text);
                *backstop = Some((
                    Backstop::new(self.side, slot, self.args.backstop_slots),
                    mark,
                ));
            }
            Step::Breached { slot, mark, stop } => {
                let text = format!(
                    "{} the trail wants {} but the mark is {}: placing it would fire at once, so the engine closes",
                    s.hot("[trail] BREACHED"),
                    self.price(stop),
                    self.price(mark)
                );
                self.line(&text);
                let lots = self.open_lots();
                self.close(lots, mark, u128::from(slot)).await?;
                *backstop = Some((
                    Backstop::new(self.side, slot, self.args.backstop_slots),
                    mark,
                ));
            }
            Step::KeptLive {
                slot: _,
                mark,
                stop,
            } => {
                let text = format!(
                    "{} at mark {}: the trader's stop {} is already tighter than the trail, so it stays · nothing to place",
                    s.key("[trail] ARMED  "),
                    self.price(mark),
                    s.bold(&self.price(stop))
                );
                self.line(&text);
            }
            Step::NewHigh { .. } | Step::Backstop { .. } | Step::Closed { .. } => {}
        }
        Ok(())
    }

    async fn on_cross(
        &mut self,
        engine: &mut Engine<'_>,
        firing: CrossFiring,
    ) -> anyhow::Result<()> {
        let CrossStep::Fired {
            slot,
            mark_usd,
            level_usd,
            client_order_id,
        } = firing.step
        else {
            return Ok(());
        };
        let target_mark = firing.target_mark;
        let order = engine.cross.order(&firing.id).expect("armed").clone();
        let reference = self.refs.get(&firing.id).cloned().unwrap_or_default();
        let text = format!(
            "{} {reference} {mark_usd} crossed {level_usd} → {} on {} (mark {}) · client order id {client_order_id:#034x}",
            self.style.hot("[cross] FIRED  "),
            match order.action {
                Action::Close { percent } => format!("close {percent}%"),
                Action::Stop { trigger } => format!("stop at {}", self.price(trigger)),
            },
            self.args.symbol,
            self.price(target_mark),
        );
        self.line(&text);
        for read_slot in (slot..).take(3) {
            let Some(steps) =
                engine
                    .cross
                    .on_position(&firing.id, read_slot, self.position, target_mark)
            else {
                break;
            };
            let mut again = false;
            for step in steps {
                match step {
                    CrossStep::Close { base_lots, .. } => {
                        let text = format!(
                            "{} {} of {} reduce-only",
                            self.style.key("[cross] CLOSE  "),
                            base_lots,
                            self.open_lots()
                        );
                        self.line(&text);
                        self.close(base_lots, target_mark, client_order_id).await?;
                        engine.cross.close_settled(&firing.id, read_slot + 1);
                        again = true;
                    }
                    CrossStep::PlaceStop { trigger, .. } => {
                        let text = format!(
                            "{} native stop at {}",
                            self.style.key("[cross] STOP   "),
                            self.price(trigger)
                        );
                        self.line(&text);
                        let landed = self.place_stop(trigger).await?;
                        engine.cross.stop_placed(&firing.id, read_slot, landed);
                    }
                    CrossStep::Breached { mark, trigger, .. } => {
                        let text = format!(
                            "{} {} mark {} is already through the stop {}: closing instead",
                            self.style.hot("[cross] BREACHED"),
                            self.args.symbol,
                            self.price(mark),
                            self.price(trigger)
                        );
                        self.line(&text);
                    }
                    CrossStep::Done { .. } => {
                        let text = self.style.dim(&format!(
                            "[cross] done: position {} is at or under what the order leaves; nothing more is sent",
                            self.position
                        ));
                        self.line(&text);
                    }
                    CrossStep::Flat { .. } => {
                        let text = self.style.dim(&format!(
                            "[cross] nothing to act on: the {} position is flat or flipped",
                            self.args.symbol
                        ));
                        self.line(&text);
                    }
                    CrossStep::Fired { .. } => {}
                }
            }
            if !again {
                break;
            }
        }
        Ok(())
    }

    /// `latest` is the last mark of the position's market: each close is priced from it,
    /// not from the crossing, so a retry follows the market.
    async fn on_backstop(
        &mut self,
        slot: u64,
        latest: Option<u64>,
        backstop: &mut Option<(Backstop, u64)>,
    ) -> anyhow::Result<()> {
        let Some((b, crossing)) = backstop.as_mut() else {
            return Ok(());
        };
        let mark = latest.unwrap_or(*crossing);
        match b.on_position(slot, self.position) {
            Some(Step::Backstop { base_lots, .. }) => {
                let before = self.position;
                let line = format!(
                    "{} the position is still {} lots {} slots after the crossing: the engine closes it reduce-only at mark {}",
                    self.style.hot("[backstop]     "),
                    self.position,
                    self.args.backstop_slots,
                    self.price(mark)
                );
                let text = self.close_text(base_lots, mark, u128::from(slot)).await?;
                // A retry that changed nothing, like the one before it, is counted, not shown.
                let key = if text.contains("no fill") {
                    "no fill".to_string()
                } else {
                    text.chars().filter(|c| !c.is_ascii_digit()).collect()
                };
                let unchanged = self.position == before;
                if unchanged
                    && let Some((last, n)) = self.quiet.as_mut()
                    && *last == key
                {
                    *n += 1;
                    return Ok(());
                }
                self.flush_quiet();
                self.line(&line);
                self.result(text);
                if unchanged {
                    self.quiet = Some((key, 0));
                }
            }
            Some(Step::Closed { .. }) => {
                self.flush_quiet();
                let text = self
                    .style
                    .dim("[backstop] position flat: nothing left to close");
                self.line(&text);
                *backstop = None;
            }
            _ => {}
        }
        Ok(())
    }
}

fn parse_cross(
    spec: &str,
    i: usize,
    target: u32,
    side: PositionSide,
    metadata: &phoenix_rise::api::PhoenixMetadata,
    symbol: &str,
) -> anyhow::Result<(CrossOrder, String)> {
    let parts: Vec<&str> = spec.split_whitespace().collect();
    let [reference, when, level, action, value] = parts[..] else {
        anyhow::bail!(
            "--cross \"{spec}\": expected \"REF below|above LEVEL close PCT|stop PRICE\""
        );
    };
    let reference_id = metadata
        .get_market(reference)
        .ok_or_else(|| anyhow::anyhow!("unknown market {reference}"))?
        .asset_id;
    let when = match when {
        "below" => When::AtOrBelow,
        "above" => When::AtOrAbove,
        other => anyhow::bail!("expected below or above, got {other}"),
    };
    let action = match action {
        "close" => Action::Close {
            percent: value.parse()?,
        },
        "stop" => Action::Stop {
            trigger: metadata
                .get_market_calculator(symbol)
                .expect("known market")
                .price_to_ticks(value.parse::<f64>()?)?
                .as_inner(),
        },
        other => anyhow::bail!("expected close or stop, got {other}"),
    };
    let order = CrossOrder {
        id: format!("cross-{i}"),
        reference: reference_id,
        when,
        level_usd: level.parse()?,
        target,
        side,
        action,
    };
    Ok((order, reference.to_string()))
}

/// Recorded marks in order, each with when it arrived (Unix milliseconds).
fn recorded(file: &str) -> anyhow::Result<Vec<(u64, MarkTick)>> {
    use det::Recordable as _;
    Ok(det::file::decode_log_file(&std::fs::read(file)?)?
        .into_iter()
        .filter(|r| r.source == det::Source::Event)
        .filter_map(|r| {
            let (&live, bytes) = r.payload.split_first()?;
            let tick = (live == 1).then(|| MarkTick::decode(bytes)).flatten()?;
            Some((r.arrived.unix_nanos / 1_000_000, tick))
        })
        .collect())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    pao::init_tls();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("register-page") {
        return register_page::run(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("liqguard") {
        return liqguard::run(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("live") {
        return livecheck::run(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("health") {
        return health::run(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("delegation") {
        return delegation::run(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("privy") {
        return pao::privy::cli(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("app") {
        return pao::app::run_cli(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("templates") {
        println!(
            "{}",
            serde_json::to_string_pretty(&pao::templates::templates())?
        );
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("account") {
        return pao::account::cli(&argv[1..]).await;
    }
    if argv.first().map(String::as_str) == Some("fees") {
        return pao::fees::run(argv[1..].to_vec()).await;
    }
    if argv.first().map(String::as_str) == Some("report") {
        return pao::runs::run(argv[1..].to_vec());
    }
    let args = parse(argv)?;
    let style = Style {
        tty: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    };
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let asset_id = metadata
        .get_market(&args.symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {}", args.symbol))?
        .asset_id;
    let rpc = SolanaRpc::from_env();
    let t = chain::trader(&rpc, args.trader).await?;
    let position = t
        .positions
        .iter()
        .find(|(id, _)| *id == u64::from(asset_id))
        .map_or(0, |(_, b)| *b);
    anyhow::ensure!(
        position != 0,
        "{} has no {} position",
        args.trader,
        args.symbol
    );
    let side = if position > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let co_address = get_conditional_orders_address(&args.trader)?;
    let stops = match chain::account_data(&rpc, co_address).await? {
        Some(co) => report::live_stops(
            &ConditionalOrders::try_from_account_bytes(&co)?,
            asset_id,
            side,
        ),
        None => Vec::new(),
    };
    let stop_index = stops.first().map(|(i, _)| *i);
    if args.trail_bps.is_some() && stop_index.is_none() {
        anyhow::bail!(
            "--trail ratchets the trader's live native stop, and {} has none on {}. `scout stops {}` lists traders that do",
            args.trader,
            args.symbol,
            args.symbol
        );
    }

    let specs: Vec<TrailingSpec> = args
        .trail_bps
        .map(|bps| TrailingSpec {
            id: "trail".into(),
            symbol: args.symbol.clone(),
            config: TrailConfig {
                side,
                trail: Trail::Bps(bps),
                min_step: 5,
                min_interval_slots: 25,
            },
            live_stop: stops.first().map(|(_, trigger)| *trigger),
        })
        .into_iter()
        .collect();
    let parsed = args
        .cross
        .iter()
        .enumerate()
        .map(|(i, c)| parse_cross(c, i, asset_id, side, &metadata, &args.symbol))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let orders: Vec<CrossOrder> = parsed.iter().map(|(o, _)| o.clone()).collect();
    let refs: BTreeMap<String, String> = parsed
        .iter()
        .map(|(o, r)| (o.id.clone(), r.clone()))
        .collect();
    let mut symbols = vec![args.symbol.clone()];
    for r in refs.values() {
        if !symbols.contains(r) {
            symbols.push(r.clone());
        }
    }

    let mut demo = Demo {
        args: &args,
        style,
        metadata: &metadata,
        executor: Executor::new(&metadata, store, args.builder),
        rpc,
        who: Delegation {
            trader_account: args.trader,
            signer: t.position_authority,
            subaccount_index: t.subaccount_index,
        },
        fee_payer: t.authority,
        asset_id,
        side,
        position,
        stop_index,
        co_address,
        elapsed_ms: 0,
        status_shown: false,
        tally: Tally::default(),
        refs,
        quiet: None,
    };

    let s = &demo.style;
    println!("{}", s.bold("PHOENIX ADVANCED ORDERS · shadow mode"));
    println!(
        "{}",
        s.dim("every transaction is built for real, signed by nobody, and simulated against Solana mainnet; nothing is sent")
    );
    println!();
    println!(
        "{} {}  {} {:?} {}",
        s.key("trader  "),
        args.trader,
        args.symbol,
        side,
        demo.lots(position.unsigned_abs())
    );
    println!(
        "{} {} (delegated by the owner: can trade; withdrawals stay with the owner wallet)",
        s.key("signer  "),
        t.position_authority
    );
    let fees = match chain::builder_can_receive_fees(&demo.rpc, args.builder).await? {
        Some(true) => "",
        Some(false) => {
            " · its trader account isn't onboarded, so fills that pay it fail (CapabilityDenied)"
        }
        None => " · it has no trader account, so Flight refuses it",
    };
    println!(
        "{} {}{fees}",
        s.key("builder "),
        if args.stand_in {
            format!(
                "{} · someone else's registered Flight builder, public key only, 5 bps",
                args.builder
            )
        } else {
            format!("{} · our registered Flight builder, 5 bps", args.builder)
        }
    );
    if let Some((i, t)) = stops.first() {
        println!(
            "{} native stop #{i} at {}",
            s.key("on chain"),
            demo.price(*t)
        );
    }
    println!("{}", s.key("armed"));
    if let Some(bps) = args.trail_bps {
        println!(
            "    [trail] {:?} {}, {:.2}% behind the best mark, ratcheting native stop #{} (min step 5 ticks, at most every 25 slots)",
            side,
            args.symbol,
            f64::from(bps) / 100.0,
            stop_index.expect("checked")
        );
    }
    for (o, spec) in orders.iter().zip(&args.cross) {
        println!("    [cross] {}: when {spec} on {}", o.id, args.symbol);
    }
    match &args.source {
        Source::Replay { file, speed } => println!(
            "{} replay {file} at {speed}x · marks are the recording's, simulations run against the account and book as they are now",
            s.key("source  ")
        ),
        Source::Live { secs } => println!(
            "{} live Phoenix mark feed for {secs}s ({})",
            s.key("source  "),
            symbols.join(", ")
        ),
    }
    println!();

    let calc_of = |sym: &str| metadata.get_market_calculator(sym);
    let mut engine = Engine::new(
        &specs,
        &orders,
        |sym| metadata.get_market(sym).map(|m| m.asset_id),
        |sym, p| calc_of(sym)?.price_to_ticks(p).ok().map(|t| t.as_inner()),
    )
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;

    let (mut replay, mut live, _feed) = match &args.source {
        Source::Replay { file, .. } => (Some(recorded(file)?.into_iter()), None, None),
        Source::Live { secs } => {
            let until = tokio::time::Instant::now() + Duration::from_secs(*secs);
            let (feed, rx) = pao::feed::subscribe(&symbols, until)?;
            (None, Some(rx), Some(feed))
        }
    };
    let speed = match args.source {
        Source::Replay { speed, .. } => speed.max(0.1),
        Source::Live { .. } => 1.0,
    };
    let start = tokio::time::Instant::now();
    let mut first_arrival = None;
    let mut marks: BTreeMap<String, f64> = BTreeMap::new();
    let mut backstop: Option<(Backstop, u64)> = None;
    let mut last_status = start;
    loop {
        let tick = match (&mut replay, &mut live) {
            (Some(r), _) => r.next().map(|(arrived, tick)| {
                let first = *first_arrival.get_or_insert(arrived);
                (arrived.saturating_sub(first), tick)
            }),
            (_, Some(rx)) => rx.recv().await.map(|tick| {
                (
                    u64::try_from(start.elapsed().as_millis()).unwrap_or(0),
                    tick,
                )
            }),
            _ => None,
        };
        let Some((elapsed_ms, tick)) = tick else {
            break;
        };
        if replay.is_some() {
            let due = start + Duration::from_millis((elapsed_ms as f64 / speed) as u64);
            tokio::time::sleep_until(due).await;
        }
        demo.elapsed_ms = elapsed_ms;
        marks.insert(tick.symbol.clone(), tick.mark_price);
        for step in engine.on_tick(&tick) {
            match step {
                EngineStep::Trail(entry) => demo.on_trail(entry, &mut backstop).await?,
                EngineStep::Cross(firing) => demo.on_cross(&mut engine, firing).await?,
            }
        }
        demo.on_backstop(tick.slot, engine.mark(&args.symbol), &mut backstop)
            .await?;
        if last_status.elapsed() >= Duration::from_millis(80) {
            demo.status(&engine, tick.slot, &marks);
            last_status = tokio::time::Instant::now();
        }
    }
    demo.flush_quiet();
    demo.clear_status();
    let calc = demo.calc();
    println!();
    println!(
        "{} {} transactions simulated, {} failed · builder fees {:.4} USDC · position {} → {} (simulated; nothing was sent)",
        demo.style.bold("summary"),
        demo.tally.sims,
        demo.tally.failed,
        calc.quote_lots_to_usd(QuoteLots::new(demo.tally.builder_fee_quote_lots)),
        position,
        demo.position
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> anyhow::Result<Args> {
        parse(s.split(' ').map(String::from).collect())
    }

    const TRADER: &str = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";

    #[test]
    fn a_replay_with_a_trail_parses() {
        let a = args(&format!(
            "demo {TRADER} SOL --trail 80 --replay data/marks/sol-btc-600s.det --speed 20"
        ))
        .unwrap();
        assert_eq!((a.symbol.as_str(), a.trail_bps), ("SOL", Some(80)));
        assert!(matches!(a.source, Source::Replay { speed, .. } if speed == 20.0));
        assert_eq!(a.builder, our_builder());
        assert_eq!(a.backstop_slots, pao::trailing::DEFAULT_BACKSTOP_SLOTS);
    }

    #[test]
    fn cross_orders_and_flags_parse_in_any_order() {
        let mut v: Vec<String> = ["demo", "--stand-in-builder", TRADER, "--live", "30", "SOL"]
            .map(String::from)
            .to_vec();
        v.extend(["--cross".into(), "BTC below 45700 close 50".into()]);
        v.extend(["--cross".into(), "BTC above 46050 stop 57".into()]);
        let a = parse(v).unwrap();
        assert_eq!(a.cross.len(), 2);
        assert_eq!(a.builder, stand_in_builder());
        assert!(matches!(a.source, Source::Live { secs: 30 }));
    }

    #[test]
    fn a_demo_needs_one_source_and_one_order() {
        assert!(args(&format!("demo {TRADER} SOL --trail 80")).is_err());
        assert!(
            args(&format!(
                "demo {TRADER} SOL --trail 80 --live 5 --replay x.det"
            ))
            .is_err()
        );
        assert!(args(&format!("demo {TRADER} SOL --live 5")).is_err());
        assert!(args(&format!("demo {TRADER} --trail 80 --live 5")).is_err());
    }

    #[test]
    fn a_cross_spec_becomes_an_order_on_the_shown_position() {
        let exchange = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/exchange/exchange.json"
        );
        let metadata = metadata_from_json(&std::fs::read(exchange).unwrap()).unwrap();
        let sol = metadata.get_market("SOL").unwrap().asset_id;
        let btc = metadata.get_market("BTC").unwrap().asset_id;
        let (o, reference) = parse_cross(
            "BTC above 46050 stop 57.25",
            3,
            sol,
            PositionSide::Short,
            &metadata,
            "SOL",
        )
        .unwrap();
        assert_eq!(reference, "BTC");
        assert_eq!(
            o,
            CrossOrder {
                id: "cross-3".into(),
                reference: btc,
                when: When::AtOrAbove,
                level_usd: 46_050.0,
                target: sol,
                side: PositionSide::Short,
                action: Action::Stop { trigger: 5_725 },
            }
        );
        assert!(
            parse_cross(
                "BTC sideways 1 close 5",
                0,
                sol,
                PositionSide::Long,
                &metadata,
                "SOL"
            )
            .is_err()
        );
        assert!(
            parse_cross(
                "BTC below 1 close",
                0,
                sol,
                PositionSide::Long,
                &metadata,
                "SOL"
            )
            .is_err()
        );
        assert!(
            parse_cross(
                "NOTAMARKET below 1 close 5",
                0,
                sol,
                PositionSide::Long,
                &metadata,
                "SOL"
            )
            .is_err()
        );
    }
}
