//! `pao live check <trader>`: before live mode sends anything for a trader, shows that Privy
//! will sign each kind of transaction the runtime sends for it. Each transaction is built as
//! the runtime builds it, with the trader's Privy delegate wallet as position authority and
//! fee payer (the only key live mode can sign with), simulated against mainnet, then given to
//! Privy's `signTransaction`. Privy returns signed bytes and broadcasts nothing; the signed
//! bytes go to `simulateTransaction` with signature checks on, at most. Nothing is sent.
//!
//! ```text
//! pao live check <trader_account>
//! ```
//!
//! Needs `PRIVY_APP_ID` and `PRIVY_APP_SECRET`. Never creates a Privy wallet or policy: the
//! trader must already be delegated to its wallet.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use pao::executor::{
    COMPUTE_UNIT_LIMIT, Delegation, Executor, NativeStop, ReduceOnlyIoc, metadata_from_json,
    simulate_exact, store_from_json,
};
use pao::privy::{self, Signed};
use pao::rpc::SolanaRpc;
use pao::trailing::PositionSide;
use phoenix_rise::accounts::conditional_orders::ConditionalOrders;
use phoenix_rise::api::PhoenixMetadata;
use phoenix_rise::ix::prelude::get_conditional_orders_address;
use phoenix_rise::ix::types::Side;
use serde_json::json;
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_instruction::Instruction;
use solana_message::{Hash, Message};
use solana_pubkey::Pubkey;

const USAGE: &str = "usage: pao live check <trader_account>";

/// Live mode trades these markets only.
const MARKETS: [&str; 2] = ["SOL", "BTC"];
/// The priority fee the transactions carry, so the Compute Budget rule is exercised as live
/// mode uses it.
const PRIORITY_MICRO_LAMPORTS: u64 = 1_000;
/// Stops sit this far from the mark, so a stop built here could never trigger.
const STOP_DISTANCE: f64 = 0.3;
/// As the runtime: a native stop's IOC executes up to this far past its trigger, a close is
/// limited this far past the mark.
const STOP_SLIPPAGE_BPS: u32 = 200;
const CLOSE_SLIPPAGE: f64 = 0.01;

/// What the transactions act on.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub symbol: String,
    pub side: PositionSide,
    pub base_lots: u64,
    pub mark: f64,
    /// The live stop to cancel and ratchet, if the trader has one on `symbol`.
    pub stop_index: Option<u8>,
}

/// One transaction kind the runtime sends.
pub struct Case {
    pub name: &'static str,
    pub ixs: Vec<Instruction>,
}

/// Each kind of transaction the runtime sends for `who`, built by the runtime's executor.
pub async fn cases(
    ex: &Executor<'_>,
    metadata: &PhoenixMetadata,
    who: Delegation,
    plan: &Plan,
) -> anyhow::Result<Vec<Case>> {
    let symbol = plan.symbol.as_str();
    let calc = metadata
        .get_market_calculator(symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    let ticks = |p: f64| -> anyhow::Result<u64> { Ok(calc.price_to_ticks(p)?.as_inner()) };
    let (stop_price, tp_price, order_side, limit_price) = match plan.side {
        PositionSide::Long => (
            plan.mark * (1.0 - STOP_DISTANCE),
            plan.mark * (1.0 + STOP_DISTANCE),
            Side::Ask,
            plan.mark * (1.0 - CLOSE_SLIPPAGE),
        ),
        PositionSide::Short => (
            plan.mark * (1.0 + STOP_DISTANCE),
            plan.mark * (1.0 - STOP_DISTANCE),
            Side::Bid,
            plan.mark * (1.0 + CLOSE_SLIPPAGE),
        ),
    };
    let (stop_ticks, tp_ticks) = (ticks(stop_price)?, ticks(tp_price)?);
    let stop = NativeStop::with_slippage(plan.side, stop_ticks, STOP_SLIPPAGE_BPS);
    let tp = NativeStop::with_slippage(plan.side, tp_ticks, STOP_SLIPPAGE_BPS);
    let index = plan.stop_index.unwrap_or(1);
    let close = ReduceOnlyIoc {
        symbol: plan.symbol.clone(),
        side: order_side,
        base_lots: plan.base_lots,
        limit_price,
        client_order_id: 1,
    };
    Ok(vec![
        Case {
            name: "place stop (Flight proxy_instruction)",
            ixs: vec![ex.wrap(ex.place_stop(who, metadata, symbol, stop)?, who)?],
        },
        Case {
            name: "ratchet stop (Phoenix cancel + Flight place)",
            ixs: ex.ratchet(who, metadata, symbol, index, stop)?,
        },
        Case {
            name: "cancel stop (Phoenix cancel_conditional_order)",
            ixs: vec![ex.cancel_stop(who, metadata, symbol, index)?],
        },
        Case {
            name: "place bracket (Flight proxy_instruction)",
            ixs: vec![ex.wrap(ex.place_bracket(who, metadata, symbol, stop, tp)?, who)?],
        },
        Case {
            name: "place take-profit (Flight proxy_instruction)",
            ixs: vec![ex.wrap(
                ex.place_take_profit(
                    who,
                    metadata,
                    symbol,
                    plan.side,
                    tp_ticks,
                    tp.execution_ticks,
                    plan.base_lots,
                )?,
                who,
            )?],
        },
        Case {
            name: "reduce-only IOC close (Flight proxy_instruction)",
            ixs: vec![ex.wrap(ex.reduce_only_ioc(who, &close).await?, who)?],
        },
    ])
}

/// A legacy transaction with zeroed signatures, paid by `payer`, with the compute limit and
/// priority fee first: the bytes Privy is asked to sign.
pub fn transaction(ixs: &[Instruction], payer: Pubkey, blockhash: Hash) -> Vec<u8> {
    let mut all = vec![
        ComputeBudgetInstruction::set_compute_unit_limit(COMPUTE_UNIT_LIMIT),
        ComputeBudgetInstruction::set_compute_unit_price(PRIORITY_MICRO_LAMPORTS),
    ];
    all.extend_from_slice(ixs);
    let message = Message::new_with_blockhash(&all, Some(&payer), &blockhash);
    let n = message.header.num_required_signatures;
    let mut tx = vec![n];
    tx.extend(std::iter::repeat_n(0u8, 64 * usize::from(n)));
    tx.extend(message.serialize());
    tx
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

/// Asks Privy to sign `tx` as `wallet_id`, checking the message came back unchanged.
pub async fn ask(client: &privy::Client, wallet_id: &str, tx: &[u8]) -> anyhow::Result<Answer> {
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

pub async fn run(args: Vec<String>) -> anyhow::Result<()> {
    let ["check", trader] = &args.iter().map(String::as_str).collect::<Vec<_>>()[..] else {
        anyhow::bail!("{USAGE}");
    };
    let trader: Pubkey = trader.parse()?;
    let config = privy::Config::from_env()
        .ok_or_else(|| anyhow::anyhow!("PRIVY_APP_ID and PRIVY_APP_SECRET must be set"))?;
    let client = privy::Client::new(config);
    let rpc = SolanaRpc::from_env();
    let metadata = metadata_from_json(&std::fs::read("data/exchange/exchange.json")?)?;
    let store = store_from_json(&std::fs::read("data/exchange/snapshot.json")?)?;

    let t = pao::chain::trader(&rpc, trader).await?;
    let wallet = client
        .find_wallet(&privy::external_id(trader))
        .await?
        .ok_or_else(|| {
            anyhow::anyhow!("no Privy wallet for {trader}: delegate it in the app first")
        })?;
    let address = wallet.pubkey()?;
    anyhow::ensure!(
        t.position_authority == address,
        "{trader}'s position authority is {}, not its Privy wallet {address}: delegate it in the app first",
        t.position_authority
    );
    println!("trader  {trader}");
    println!(
        "wallet  {address} (Privy {}, policies {:?})",
        wallet.id, wallet.policy_ids
    );

    let plan = plan(&rpc, &metadata, &t).await?;
    println!(
        "acts on {} {:?} {} lots, mark {:.4}, {}\n",
        plan.symbol,
        plan.side,
        plan.base_lots,
        plan.mark,
        plan.stop_index.map_or_else(
            || "no live stop: cancel and ratchet target index 1 and should fail simulation".into(),
            |i| format!("live stop at index {i}"),
        )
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
    let ex = Executor::new(&metadata, store, pao::executor::our_builder());
    let who = Delegation {
        trader_account: trader,
        signer: address,
        subaccount_index: t.subaccount_index,
    };
    let mut allowed = 0;
    let cases = cases(&ex, &metadata, who, &plan).await?;
    for case in &cases {
        let tx = transaction(&case.ixs, address, blockhash);
        println!("{}", case.name);
        println!(
            "  local check  {}",
            privy::check(&tx).map_or_else(|e| format!("REFUSES: {e}"), |()| "allows".into())
        );
        match simulate_exact(&rpc, &tx, &[]).await {
            Ok(s) => println!(
                "  simulation   {} ({} units)",
                s.err.map_or_else(|| "ok".into(), |e| format!("FAILED {e}")),
                s.units_consumed.unwrap_or(0)
            ),
            Err(e) => println!("  simulation   couldn't run: {e}"),
        }
        match ask(&client, &wallet.id, &tx).await? {
            Answer::Signed(signed) => {
                allowed += 1;
                println!("  Privy        ALLOWED (signed, not sent)");
                println!("  signature    {}", verify(&rpc, &signed).await);
            }
            Answer::Refused(why) => println!("  Privy        REFUSED: {why}"),
            Answer::Altered => println!("  Privy        signed a different message"),
        }
    }
    println!(
        "\nPrivy allowed {allowed} of {}. Nothing was sent.",
        cases.len()
    );
    anyhow::ensure!(
        allowed == cases.len(),
        "the Privy policy refused some transactions"
    );
    Ok(())
}

/// The trader's SOL or BTC position (the first open one), its live stop, and the mark.
/// Without a position: a 1-lot SOL long, so every transaction still builds.
async fn plan(
    rpc: &SolanaRpc,
    metadata: &PhoenixMetadata,
    t: &pao::chain::TraderView,
) -> anyhow::Result<Plan> {
    let position = MARKETS.iter().find_map(|s| {
        let asset = u64::from(metadata.get_market(s)?.asset_id);
        t.positions
            .iter()
            .find(|(a, lots)| *a == asset && *lots != 0)
            .map(|(_, lots)| (s.to_string(), *lots))
    });
    let (symbol, lots) = position.unwrap_or_else(|| {
        println!("no SOL or BTC position: building for a 1-lot SOL long");
        ("SOL".into(), 1)
    });
    let side = if lots > 0 {
        PositionSide::Long
    } else {
        PositionSide::Short
    };
    let market = metadata
        .get_market(&symbol)
        .ok_or_else(|| anyhow::anyhow!("unknown {symbol}"))?;
    let co = get_conditional_orders_address(&t.trader_account)?;
    let stop_index = match pao::chain::account_data(rpc, co).await? {
        Some(data) => pao::report::live_stops(
            &ConditionalOrders::try_from_account_bytes(&data)?,
            market.asset_id,
            side,
        )
        .first()
        .map(|(i, _)| *i),
        None => None,
    };
    Ok(Plan {
        mark: mark(&symbol).await?,
        symbol,
        side,
        base_lots: lots.unsigned_abs(),
        stop_index,
    })
}

async fn mark(symbol: &str) -> anyhow::Result<f64> {
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let (_feed, mut rx) = pao::feed::subscribe(&[symbol.to_string()], until)?;
    while let Some(t) = rx.recv().await {
        if t.mark_price > 0.0 {
            return Ok(t.mark_price);
        }
    }
    anyhow::bail!("no {symbol} mark from Phoenix within 15 s")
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
    use super::*;

    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/exchange");

    fn metadata() -> &'static PhoenixMetadata {
        Box::leak(Box::new(
            metadata_from_json(&std::fs::read(format!("{ROOT}/exchange.json")).unwrap()).unwrap(),
        ))
    }

    fn executor(metadata: &'static PhoenixMetadata) -> Executor<'static> {
        let store =
            store_from_json(&std::fs::read(format!("{ROOT}/snapshot.json")).unwrap()).unwrap();
        Executor::new(metadata, store, pao::executor::our_builder())
    }

    fn plan() -> Plan {
        Plan {
            symbol: "SOL".into(),
            side: PositionSide::Long,
            base_lots: 70,
            mark: 140.0,
            stop_index: Some(1),
        }
    }

    async fn all_cases(wallet: Pubkey) -> Vec<Vec<u8>> {
        let metadata = metadata();
        let trader = Pubkey::new_from_array([7; 32]);
        let who = Delegation {
            trader_account: trader,
            signer: wallet,
            subaccount_index: 0,
        };
        cases(&executor(metadata), metadata, who, &plan())
            .await
            .unwrap()
            .iter()
            .map(|c| transaction(&c.ixs, wallet, Hash::new_from_array([9; 32])))
            .collect()
    }

    #[tokio::test]
    async fn every_kind_the_runtime_sends_is_one_signature_from_the_delegate() {
        let wallet = Pubkey::new_from_array([5; 32]);
        let txs = all_cases(wallet).await;
        assert_eq!(txs.len(), 6);
        for tx in &txs {
            let d = pao::register::decode(tx).unwrap();
            assert_eq!(d.signers, vec![wallet]);
            privy::check(tx).unwrap();
        }
    }

    async fn fake_privy(policy: serde_json::Value) -> (privy::Client, privy::Wallet) {
        let fake = privy::fake::Fake::new("app", "secret");
        let url = fake.spawn().await.unwrap();
        let client = privy::Client::new(privy::Config::new("app".into(), "secret".into(), url));
        let policy = client.create_policy(&policy).await.unwrap();
        let trader = Pubkey::new_from_array([7; 32]);
        client
            .create_wallet(&policy, &privy::external_id(trader))
            .await
            .unwrap();
        let wallet = client
            .find_wallet(&privy::external_id(trader))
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
    async fn a_policy_without_the_phoenix_rule_is_reported_for_cancel_and_ratchet() {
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
        assert_eq!(refused, vec![1, 2]);
    }
}
