//! `pao live check <trader>`: before live mode sends anything for a trader, shows whether each
//! kind of transaction the runtime sends for it would get through, up to Privy's signature.
//! It builds them with live mode's own functions (`ChainShadow::instructions`,
//! `live::live_transaction`), checks them with live mode's pre-sign checks
//! (`live::market_orders`, then `live::check_limits` on the simulation from
//! `runtime::simulate_live`), and asks Privy to sign them. Privy returns signed bytes and
//! broadcasts nothing; the signed bytes go to `simulateTransaction` with signature checks on,
//! at most. Nothing is sent.
//!
//! ```text
//! pao live check <trader_account> [--logs] [--sim-only] [--symbol ETH]
//! ```
//!
//! `--logs` prints each simulation's program logs. `--sim-only` builds and simulates with the
//! trader's position authority as signer and skips Privy. `--symbol` acts on that market's
//! position instead of the first live market's.
//!
//! Needs `PRIVY_APP_ID` and `PRIVY_APP_SECRET`, except with `--sim-only`. Never creates a Privy wallet or policy: the
//! trader must already be delegated to its wallet.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use pao::executor::{metadata_from_json, store_from_json};
use pao::live::{Check, LiveConfig, check_limits, live_transaction, market_orders};
use pao::privy::{self, Signed};
use pao::rpc::SolanaRpc;
use pao::runtime::{ChainShadow, MarkSource as _, Shadow as _, TraderInfo, Tx, simulate_live};
use pao::trailing::PositionSide;
use phoenix_rise::api::PhoenixMetadata;
use serde_json::json;
use solana_message::Hash;
use solana_pubkey::Pubkey;

const USAGE: &str =
    "usage: pao live check <trader_account> [--logs] [--sim-only] [--symbol SYMBOL]";

/// Stops and take-profits sit this far from the mark, so nothing built here could trigger.
const DISTANCE: f64 = 0.3;

/// What the transactions act on.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub symbol: String,
    pub side: PositionSide,
    pub base_lots: u64,
    pub mark_ticks: u64,
    /// The live stop the ratchets replace, if the trader has one on `symbol`.
    pub stop_index: Option<u8>,
}

/// Each kind of transaction the live runtime sends, as the runtime's [`Tx`].
pub fn txs(plan: &Plan) -> Vec<(&'static str, Tx)> {
    let away = |f: f64| (plan.mark_ticks as f64 * f).round() as u64;
    let (stop, take_profit) = match plan.side {
        PositionSide::Long => (away(1.0 - DISTANCE), away(1.0 + DISTANCE)),
        PositionSide::Short => (away(1.0 + DISTANCE), away(1.0 - DISTANCE)),
    };
    // Phoenix's conditional order indexes start at 1.
    let index = plan.stop_index.unwrap_or(1);
    let (symbol, side) = (plan.symbol.clone(), plan.side);
    vec![
        (
            "place stop",
            Tx::PlaceStop {
                symbol: symbol.clone(),
                side,
                trigger: stop,
                replace: None,
            },
        ),
        (
            "ratchet stop (cancel + place)",
            Tx::PlaceStop {
                symbol: symbol.clone(),
                side,
                trigger: stop,
                replace: Some(index),
            },
        ),
        (
            "place bracket",
            Tx::PlaceBracket {
                symbol: symbol.clone(),
                side,
                stop,
                take_profit,
                replace: None,
            },
        ),
        (
            "ratchet bracket (cancel + place)",
            Tx::PlaceBracket {
                symbol: symbol.clone(),
                side,
                stop,
                take_profit,
                replace: Some(index),
            },
        ),
        (
            "place take-profit",
            Tx::PlaceTakeProfits {
                symbol: symbol.clone(),
                side,
                legs: vec![(take_profit, plan.base_lots)],
                cancel: Vec::new(),
            },
        ),
        (
            "reduce-only IOC close",
            Tx::Close {
                symbol,
                side,
                base_lots: plan.base_lots,
                mark: plan.mark_ticks,
                client_order_id: 1,
            },
        ),
    ]
}

/// `tx`'s unsigned bytes exactly as `live::execute` builds them for `who`, paid and signed by
/// `wallet`, before landing adds the priority fee.
pub async fn build(
    shadow: &ChainShadow,
    who: &TraderInfo,
    tx: &Tx,
    wallet: Pubkey,
    blockhash: Hash,
) -> anyhow::Result<Vec<u8>> {
    Ok(pao::landing::wire(&live_transaction(
        &shadow.instructions(who, tx).await?,
        wallet,
        blockhash,
    )))
}

/// Privy's answer for one transaction.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// Signed, over the exact message asked for.
    Signed(Vec<u8>),
    Refused(String),
    /// Privy returned bytes whose message differs from the one asked for.
    Altered,
}

/// What live mode's signer does: refuses what [`market_orders`] refuses, then asks Privy to
/// sign `tx` as `wallet_id`, checking the message came back unchanged.
pub async fn ask(client: &privy::Client, wallet_id: &str, tx: &[u8]) -> anyhow::Result<Answer> {
    if let Err(e) = market_orders(tx) {
        return Ok(Answer::Refused(format!("refused before Privy: {e}")));
    }
    Ok(match client.sign_transaction(wallet_id, tx).await? {
        Signed::Signed(bytes) => {
            let head = 1 + 64 * usize::from(tx[0]);
            if bytes.len() == tx.len() && bytes[..1] == tx[..1] && bytes[head..] == tx[head..] {
                Answer::Signed(bytes)
            } else {
                Answer::Altered
            }
        }
        Signed::Refused { status, message } => Answer::Refused(format!("{status} {message}")),
    })
}

/// The trader's position on `only`, or else on the first live market it holds, its live stop,
/// and the mark. Without one: a 1-lot long on that market (SOL by default), so every
/// transaction still builds.
fn plan(
    metadata: &PhoenixMetadata,
    who: &TraderInfo,
    marks: &std::collections::BTreeMap<String, f64>,
    only: Option<&str>,
) -> anyhow::Result<Plan> {
    let (symbol, lots) = pao::live::LIVE_SYMBOLS
        .iter()
        .filter(|s| only.is_none_or(|o| o == **s))
        .find_map(|s| {
            who.positions
                .get(*s)
                .filter(|l| **l != 0)
                .map(|l| (s.to_string(), *l))
        })
        .unwrap_or_else(|| {
            let s = only.unwrap_or("SOL");
            println!("no {s} position: building for a 1-lot {s} long");
            (s.into(), 1)
        });
    let mark = marks
        .get(&symbol)
        .copied()
        .ok_or_else(|| anyhow::anyhow!("no {symbol} mark"))?;
    let calc = metadata
        .get_market_calculator(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    Ok(Plan {
        stop_index: who
            .stops
            .get(&symbol)
            .and_then(|s| s.first())
            .map(|(i, _)| *i),
        mark_ticks: calc.price_to_ticks(mark)?.as_inner(),
        side: if lots > 0 {
            PositionSide::Long
        } else {
            PositionSide::Short
        },
        base_lots: lots.unsigned_abs(),
        symbol,
    })
}

pub async fn run(args: Vec<String>) -> anyhow::Result<()> {
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut flag = |name: &str| {
        let had = args.contains(&name);
        args.retain(|a| *a != name);
        had
    };
    let (logs, sim_only) = (flag("--logs"), flag("--sim-only"));
    let only = match args.iter().position(|a| *a == "--symbol") {
        Some(i) if i + 1 < args.len() => {
            let s = args.remove(i + 1).to_uppercase();
            args.remove(i);
            anyhow::ensure!(
                pao::live::LIVE_SYMBOLS.contains(&s.as_str()),
                "{s} is not a live market (only {})",
                pao::live::LIVE_SYMBOLS.join(", ")
            );
            Some(s)
        }
        Some(_) => anyhow::bail!("{USAGE}"),
        None => None,
    };
    let ["check", trader] = args[..] else {
        anyhow::bail!("{USAGE}");
    };
    let trader: Pubkey = trader.parse()?;
    let client = if sim_only {
        None
    } else {
        Some(privy::Client::new(privy::Config::from_env().ok_or_else(
            || anyhow::anyhow!("PRIVY_APP_ID and PRIVY_APP_SECRET must be set"),
        )?))
    };
    // The cap the server would use; the allowlist is this trader, as if listed.
    let config = LiveConfig::from_vars(
        None,
        Some(&trader.to_string()),
        std::env::var("RATCHET_LIVE_MAX_USDC").ok().as_deref(),
    )?
    .ok_or_else(|| anyhow::anyhow!("no live config"))?;
    let rpc = SolanaRpc::from_env();
    let metadata: &'static PhoenixMetadata = Box::leak(Box::new(metadata_from_json(
        &std::fs::read("data/exchange/exchange.json")?,
    )?));
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;
    let builder = pao::executor::our_builder();
    let builder_account = phoenix_rise::ix::prelude::get_trader_address(&builder, 0, 0);
    let shadow = ChainShadow::new(metadata, store, builder);

    let who = shadow.trader(trader).await?;
    println!("trader  {trader}");
    let wallet = match &client {
        None => {
            println!(
                "signer  {} (the position authority; Privy skipped)",
                who.signer
            );
            None
        }
        Some(client) => {
            let wallet = client
                .find_wallet(&privy::external_id(trader))
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!("no Privy wallet for {trader}: press Enable trading in the app")
                })?;
            let address = wallet.pubkey()?;
            anyhow::ensure!(
                who.signer == address,
                "{trader}'s position authority is {}, not its Privy wallet {address}: press Enable trading in the app",
                who.signer
            );
            println!(
                "wallet  {address} (Privy {}, policies {:?})",
                wallet.id, wallet.policy_ids
            );
            Some(wallet)
        }
    };
    let address = who.signer;
    let marks = pao::runtime::LiveMarks::default()
        .latest(&pao::live::LIVE_SYMBOLS.map(String::from))
        .await;
    let plan = plan(metadata, &who, &marks, only.as_deref())?;
    println!(
        "acts on {} {:?} {} lots, mark {} ticks, {}, notional cap {:.2} USDC\n",
        plan.symbol,
        plan.side,
        plan.base_lots,
        plan.mark_ticks,
        plan.stop_index.map_or_else(
            || "no live stop: the ratchets cancel index 1 and should fail simulation".into(),
            |i| format!("live stop at index {i}"),
        ),
        config.max_usdc,
    );

    let latest = rpc
        .call("getLatestBlockhash", json!([{"commitment": "confirmed"}]))
        .await?;
    let blockhash = Hash::new_from_array(
        bs58::decode(latest["value"]["blockhash"].as_str().unwrap_or_default())
            .into_vec()?
            .try_into()
            .map_err(|_| anyhow::anyhow!("bad blockhash"))?,
    );
    let before = who.positions.get(&plan.symbol).copied().unwrap_or(0);
    let txs = txs(&plan);
    let mut signed = 0;
    for (name, tx) in &txs {
        println!("{name}");
        let bytes = build(&shadow, &who, tx, address, blockhash).await?;
        let decoded = market_orders(&bytes);
        println!(
            "  live checks  {}",
            decoded
                .as_ref()
                .map_or_else(|e| format!("REFUSE: {e}"), |_| "pass".into())
        );
        match simulate_live(
            &rpc,
            metadata,
            builder_account,
            &bytes,
            trader,
            &plan.symbol,
        )
        .await
        {
            Ok(sim) => {
                println!(
                    "  simulation   {} ({} units)",
                    sim.error
                        .as_ref()
                        .map_or_else(|| "ok".into(), |e| format!("FAILED {e}")),
                    sim.units.unwrap_or(0)
                );
                if logs {
                    for l in &sim.logs {
                        println!("    | {l}");
                    }
                }
                if sim.error.is_none()
                    && let Ok(orders) = &decoded
                {
                    let check = Check {
                        trader,
                        symbol: plan.symbol.clone(),
                        side: plan.side,
                        before,
                        after: sim.position_after,
                        close_lots: matches!(tx, Tx::Close { .. }).then_some(plan.base_lots),
                        market_orders: orders.clone(),
                        asset_id: metadata
                            .get_market(&plan.symbol)
                            .map_or(u32::MAX, |m| m.asset_id),
                        mark: sim.mark,
                        conditional_orders: pao::live::conditional_orders(&bytes)
                            .unwrap_or_default(),
                        cancels: pao::live::cancelled_orders(&bytes).unwrap_or_default(),
                        resting_after: sim.resting_after.clone(),
                        notional_bound_usdc: shadow.notional_bound(tx, before.unsigned_abs())?,
                        simulated_fill_usdc: sim.fill_usdc,
                    };
                    println!(
                        "  limits       {}",
                        check_limits(&config, &check)
                            .map_or_else(|e| format!("REFUSE: {e}"), |()| "pass".into())
                    );
                }
            }
            Err(e) => println!("  simulation   couldn't run: {e}"),
        }
        let (Some(client), Some(wallet)) = (&client, &wallet) else {
            continue;
        };
        match ask(client, &wallet.id, &bytes).await? {
            Answer::Signed(s) => {
                signed += 1;
                println!("  Privy        ALLOWED (signed, not sent)");
                println!("  signature    {}", verify(&rpc, &s).await);
            }
            Answer::Refused(why) => println!("  Privy        REFUSED: {why}"),
            Answer::Altered => println!("  Privy        signed a different message"),
        }
    }
    if client.is_none() {
        println!("\nPrivy skipped (--sim-only). Nothing was sent.");
        return Ok(());
    }
    println!(
        "\nPrivy signed {signed} of {}. Nothing was sent.",
        txs.len()
    );
    anyhow::ensure!(signed == txs.len(), "some transactions would not be signed");
    Ok(())
}

/// The signed bytes simulated with signature checks on: the RPC verifies Privy's signature
/// over the exact message. Never sent.
async fn verify(rpc: &SolanaRpc, signed: &[u8]) -> String {
    let r = rpc
        .call(
            "simulateTransaction",
            json!([B64.encode(signed), {
                "encoding": "base64",
                "sigVerify": true,
                "replaceRecentBlockhash": false,
                "commitment": "confirmed",
            }]),
        )
        .await;
    match r {
        Ok(_) => "verified by the RPC".into(),
        Err(e) => format!("NOT verified: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/exchange");
    const TRADER: Pubkey = Pubkey::new_from_array([7; 32]);

    fn shadow() -> ChainShadow {
        let metadata: &'static PhoenixMetadata = Box::leak(Box::new(
            metadata_from_json(&std::fs::read(format!("{ROOT}/exchange.json")).unwrap()).unwrap(),
        ));
        let store =
            store_from_json(&std::fs::read(format!("{ROOT}/snapshot.json")).unwrap()).unwrap();
        ChainShadow::new(metadata, store, pao::executor::our_builder())
    }

    fn plan() -> Plan {
        Plan {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            base_lots: 70,
            mark_ticks: 14_000,
            stop_index: Some(1),
        }
    }

    async fn all_cases(wallet: Pubkey) -> Vec<Vec<u8>> {
        let who = TraderInfo {
            trader: TRADER,
            signer: wallet,
            fee_payer: Pubkey::new_from_array([8; 32]),
            subaccount_index: 0,
            positions: BTreeMap::from([("SOL".into(), 70)]),
            stops: BTreeMap::new(),
            take_profits: BTreeMap::new(),
            resting: BTreeMap::new(),
            entries: BTreeMap::new(),
            sequences: BTreeMap::new(),
            conditional_orders: true,
        };
        let shadow = shadow();
        let mut out = Vec::new();
        for (_, tx) in txs(&plan()) {
            out.push(
                build(&shadow, &who, &tx, wallet, Hash::new_from_array([9; 32]))
                    .await
                    .unwrap(),
            );
        }
        out
    }

    #[tokio::test]
    async fn every_kind_passes_live_modes_own_checks_with_the_delegate_as_only_signer() {
        let wallet = Pubkey::new_from_array([5; 32]);
        let txs = all_cases(wallet).await;
        assert_eq!(txs.len(), 6);
        for tx in &txs {
            assert_eq!(pao::register::decode(tx).unwrap().signers, vec![wallet]);
            market_orders(tx).unwrap();
        }
        let close = market_orders(&txs[5]).unwrap();
        assert_eq!(close.len(), 1);
        assert!(close[0].reduce_only && close[0].immediate_or_cancel);
        assert_eq!(close[0].base_lots, 70);
    }

    async fn fake_privy(policy: serde_json::Value) -> (privy::Client, privy::Wallet) {
        let fake = privy::fake::Fake::new("app", "secret");
        let url = fake.spawn().await.unwrap();
        let client = privy::Client::new(privy::Config::new("app".into(), "secret".into(), url));
        let policy = client.create_policy(&policy).await.unwrap();
        client
            .create_wallet(&policy, &privy::external_id(TRADER))
            .await
            .unwrap();
        let wallet = client
            .find_wallet(&privy::external_id(TRADER))
            .await
            .unwrap()
            .unwrap();
        (client, wallet)
    }

    #[tokio::test]
    async fn the_policy_privy_holds_signs_every_kind() {
        let (client, wallet) = fake_privy(privy::policy_body()).await;
        for tx in all_cases(wallet.pubkey().unwrap()).await {
            assert!(matches!(
                ask(&client, &wallet.id, &tx).await.unwrap(),
                Answer::Signed(_)
            ));
        }
    }

    #[tokio::test]
    async fn a_policy_without_the_phoenix_rule_is_reported_for_both_ratchets() {
        let mut policy = privy::policy_body();
        policy["rules"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["name"] != "Phoenix stop cancels");
        let (client, wallet) = fake_privy(policy).await;
        let mut refused = Vec::new();
        for (i, tx) in all_cases(wallet.pubkey().unwrap()).await.iter().enumerate() {
            if let Answer::Refused(_) = ask(&client, &wallet.id, tx).await.unwrap() {
                refused.push(i);
            }
        }
        assert_eq!(refused, vec![1, 3]);
    }

    #[tokio::test]
    async fn bytes_live_mode_would_refuse_never_reach_privy() {
        let (client, wallet) = fake_privy(privy::policy_body()).await;
        let mut tx = all_cases(wallet.pubkey().unwrap()).await.remove(0);
        tx[0] = 2;
        assert!(matches!(
            ask(&client, &wallet.id, &tx).await.unwrap(),
            Answer::Refused(why) if why.starts_with("refused before Privy")
        ));
    }
}
