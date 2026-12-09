use solana_instruction::{AccountMeta, Instruction};

use super::*;
use crate::executor::{Delegation, Executor, NativeStop, unsigned_transaction};
use crate::register::SYSTEM;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/exchange");
const WITHDRAW_FUNDS: [u8; 8] = [241, 36, 29, 111, 208, 31, 104, 217];

#[test]
fn discriminators_match_the_sdk() {
    use phoenix_rise::ix::{FlightInstruction, PhoenixInstruction};
    assert_eq!(
        PROXY_INSTRUCTION,
        FlightInstruction::ProxyInstruction.discriminant()
    );
    assert_eq!(
        PROXY_INSTRUCTION_WITH_FEE_OVERRIDE,
        FlightInstruction::ProxyInstructionWithFeeOverride.discriminant()
    );
    assert_eq!(
        CANCEL_CONDITIONAL_ORDER,
        PhoenixInstruction::CancelConditionalOrder.discriminant()
    );
    assert_eq!(
        CREATE_CONDITIONAL_ORDERS_ACCOUNT,
        PhoenixInstruction::CreateConditionalOrdersAccount.discriminant()
    );
    assert_eq!(
        WITHDRAW_FUNDS,
        PhoenixInstruction::WithdrawFunds.discriminant()
    );
}

#[test]
fn policy_body_allows_three_programs_by_id() {
    let p = policy_body();
    assert_eq!(p["chain_type"], "solana");
    let programs: Vec<&str> = p["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r["action"], "ALLOW");
            assert_eq!(r["method"], "signTransaction");
            r["conditions"][0]["value"].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        programs,
        [
            "ComputeBudget111111111111111111111111111111",
            "F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W",
            "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih",
        ]
    );
}

fn trader() -> Pubkey {
    crate::register::pinned_trader_account(crate::executor::our_builder())
}

/// A Flight-wrapped native stop on SOL for `trader()`, signed by `wallet` as position
/// authority, `payer` paying.
fn flight_place(wallet: Pubkey, payer: Pubkey) -> Vec<u8> {
    let metadata = crate::executor::metadata_from_json(
        &std::fs::read(format!("{DATA}/exchange.json")).unwrap(),
    )
    .unwrap();
    let store =
        crate::executor::store_from_json(&std::fs::read(format!("{DATA}/snapshot.json")).unwrap())
            .unwrap();
    let ex = Executor::new(&metadata, store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: trader(),
        signer: wallet,
        subaccount_index: 0,
    };
    let stop = NativeStop::with_slippage(crate::trailing::PositionSide::Long, 50_000, 50);
    let ix = ex
        .wrap(ex.place_stop(who, &metadata, "SOL", stop).unwrap(), who)
        .unwrap();
    assert_eq!(ix.program_id, FLIGHT);
    unsigned_transaction(&[ix], payer)
}

fn cancel(wallet: Pubkey) -> Vec<u8> {
    let metadata = crate::executor::metadata_from_json(
        &std::fs::read(format!("{DATA}/exchange.json")).unwrap(),
    )
    .unwrap();
    let store =
        crate::executor::store_from_json(&std::fs::read(format!("{DATA}/snapshot.json")).unwrap())
            .unwrap();
    let ex = Executor::new(&metadata, store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: trader(),
        signer: wallet,
        subaccount_index: 0,
    };
    unsigned_transaction(&[ex.cancel_stop(who, &metadata, "SOL", 1).unwrap()], wallet)
}

fn system_transfer(from: Pubkey) -> Vec<u8> {
    let mut data = vec![2, 0, 0, 0];
    data.extend(1_000_000u64.to_le_bytes());
    let ix = Instruction {
        program_id: SYSTEM,
        accounts: vec![
            AccountMeta::new(from, true),
            AccountMeta::new(Pubkey::new_unique(), false),
        ],
        data,
    };
    unsigned_transaction(&[ix], from)
}

fn phoenix_withdraw(signer: Pubkey) -> Vec<u8> {
    let ix = Instruction {
        program_id: PHOENIX,
        accounts: vec![
            AccountMeta::new_readonly(PHOENIX, false),
            AccountMeta::new_readonly(signer, true),
            AccountMeta::new(trader(), false),
        ],
        data: WITHDRAW_FUNDS
            .iter()
            .copied()
            .chain(1_000_000u64.to_le_bytes())
            .collect(),
    };
    unsigned_transaction(&[ix], signer)
}

#[test]
fn local_check_allows_a_flight_place_and_refuses_transfers_and_withdraws() {
    let w = Pubkey::new_unique();
    assert_eq!(check(&flight_place(w, Pubkey::new_unique())), Ok(()));
    let e = check(&system_transfer(w)).unwrap_err();
    assert!(e.contains("11111111111111111111111111111111"), "{e}");
    let e = check(&phoenix_withdraw(w)).unwrap_err();
    assert!(e.contains("Phoenix stop cancels"), "{e}");
    assert_eq!(check(&cancel(w)), Ok(()));
    let mut bad = cancel(w);
    *bad.last_mut().unwrap() = 2; // disable_second = 2 is not a bool
    assert!(check(&bad).is_err());
}

#[test]
fn local_check_refuses_a_flight_proxy_carrying_anything_but_a_placement() {
    let w = Pubkey::new_unique();
    let ix = Instruction {
        program_id: FLIGHT,
        accounts: vec![AccountMeta::new_readonly(w, true)],
        data: PROXY_INSTRUCTION
            .iter()
            .chain(&WITHDRAW_FUNDS)
            .copied()
            .chain([0; 8])
            .collect(),
    };
    let e = check(&unsigned_transaction(&[ix], w)).unwrap_err();
    assert!(e.contains("Flight order placement"), "{e}");
}

async fn fake_privy(dir: &std::path::Path) -> (fake::Fake, Privy) {
    let f = fake::Fake::new("app-test", "secret-test");
    let url = f.spawn().await.unwrap();
    let p = Privy::new(
        Config::new("app-test".into(), "secret-test".into(), url),
        dir,
    )
    .unwrap();
    (f, p)
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pao-privy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[tokio::test]
async fn one_wallet_per_trader_with_the_policy_and_it_survives_a_restart() {
    let dir = tmp("store");
    let (f, p) = fake_privy(&dir).await;
    let a = p.wallet_for(trader()).await.unwrap();
    let again = p.wallet_for(trader()).await.unwrap();
    assert_eq!(a.address, again.address);
    assert_eq!(f.wallet_count(), 1);
    let w = p.client().get_wallet(&a.wallet_id).await.unwrap();
    assert_eq!(w.policy_ids, std::slice::from_ref(&a.policy_id));

    let other = p.wallet_for(Pubkey::new_unique()).await.unwrap();
    assert_ne!(other.address, a.address);
    assert_eq!(other.policy_id, a.policy_id);
    assert_eq!(f.wallet_count(), 2);

    // Same store file, same fake: the wallet is read back, not created again.
    let p2 = Privy::new(p.client.config.clone(), &dir).unwrap();
    assert_eq!(p2.known(trader()).await.unwrap().address, a.address);
    assert_eq!(p2.wallet_for(trader()).await.unwrap().address, a.address);
    assert_eq!(f.wallet_count(), 2);
}

#[tokio::test]
async fn privy_refuses_a_system_transfer_and_signs_a_flight_place() {
    let (_f, p) = fake_privy(&tmp("sign")).await;
    let w = p.wallet_for(trader()).await.unwrap();
    let wallet: Pubkey = w.address.parse().unwrap();

    match p
        .client()
        .sign_transaction(&w.wallet_id, &system_transfer(wallet))
        .await
        .unwrap()
    {
        Signed::Refused { status, message } => {
            assert_eq!(status, 400);
            assert!(message.contains("not allowed by any rule"), "{message}");
        }
        s => panic!("signed a system transfer: {s:?}"),
    }

    let payer = Pubkey::new_unique();
    let tx = flight_place(wallet, payer);
    let Signed::Signed(signed) = p
        .client()
        .sign_transaction(&w.wallet_id, &tx)
        .await
        .unwrap()
    else {
        panic!("refused a Flight place")
    };
    assert_eq!(signed.len(), tx.len());
    assert_eq!(tx[0], 2, "fee payer and wallet sign");
    assert_eq!(
        &signed[1..65],
        &[0u8; 64][..],
        "the fee payer's slot stays empty"
    );
    assert_ne!(
        &signed[65..129],
        &[0u8; 64][..],
        "the wallet's slot is filled"
    );
    assert_eq!(&signed[129..], &tx[129..], "the message is unchanged");

    assert!(matches!(
        p.client()
            .sign_transaction(&w.wallet_id, &cancel(wallet))
            .await
            .unwrap(),
        Signed::Signed(_)
    ));
}

#[tokio::test]
async fn privy_refuses_a_phoenix_withdraw_by_discriminator() {
    let (_f, p) = fake_privy(&tmp("withdraw-privy")).await;
    let w = p.wallet_for(trader()).await.unwrap();
    let tx = phoenix_withdraw(w.address.parse().unwrap());
    match p
        .client()
        .sign_transaction(&w.wallet_id, &tx)
        .await
        .unwrap()
    {
        Signed::Refused {
            status: 400,
            message,
        } => {
            assert!(message.contains("not allowed by any rule"), "{message}")
        }
        s => panic!("signed a withdraw: {s:?}"),
    }
}

#[test]
fn phoenix_rule_lists_its_discriminators_in_hex() {
    let p = policy_body();
    let c = &p["rules"][2]["conditions"][1];
    assert_eq!(c["field_source"], "solana_instruction_data");
    assert_eq!(c["field"], "discriminator");
    assert_eq!(
        c["value"],
        serde_json::json!(["0x52681933f83642b8", "0xc906703de70f39f8"])
    );
    let ix = &c["idl"]["instructions"][0];
    assert_eq!(ix["name"], "cancel_conditional_order");
    assert_eq!(
        ix["args"][2],
        serde_json::json!({"name": "disable_second", "type": "bool"})
    );
    assert_eq!(
        p["rules"][1]["conditions"].as_array().unwrap().len(),
        1,
        "Flight: program id"
    );
    assert_eq!(
        p["rules"][0]["conditions"].as_array().unwrap().len(),
        1,
        "compute budget: any"
    );
}

#[tokio::test]
async fn a_phoenix_withdraw_never_reaches_privy() {
    let (_f, p) = fake_privy(&tmp("withdraw")).await;
    let w = p.wallet_for(trader()).await.unwrap();
    let wallet: Pubkey = w.address.parse().unwrap();
    match p.sign(trader(), &phoenix_withdraw(wallet)).await.unwrap() {
        Signed::Refused { status: 0, message } => {
            assert!(message.starts_with("refused before Privy"), "{message}")
        }
        s => panic!("withdraw went to Privy: {s:?}"),
    }
}

#[tokio::test]
async fn a_wrong_secret_is_an_error_without_the_secret_in_it() {
    let f = fake::Fake::new("app-test", "secret-test");
    let url = f.spawn().await.unwrap();
    let c = Client::new(Config::new("app-test".into(), "hunter2-wrong".into(), url));
    let e = c
        .create_policy(&policy_body())
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("401"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
}

#[test]
fn config_debug_hides_the_secret() {
    let c = Config::new("app".into(), "hunter2".into(), PRIVY_API.into());
    assert!(!format!("{c:?}").contains("hunter2"));
}

#[tokio::test]
async fn a_wallet_found_on_another_policy_is_moved_onto_ours() {
    let dir = tmp("repolicy");
    let (f, p) = fake_privy(&dir).await;
    let a = p.wallet_for(trader()).await.unwrap();
    let mut other = policy_body();
    other["name"] = serde_json::json!("an older policy");
    let older = p.client().create_policy(&other).await.unwrap();
    p.client().set_policy(&a.wallet_id, &older).await.unwrap();
    p.store.lock().await.wallets.clear();

    let b = p.wallet_for(trader()).await.unwrap();
    assert_eq!(b.wallet_id, a.wallet_id);
    assert_eq!(b.policy_id, a.policy_id);
    assert_eq!(
        p.client()
            .get_wallet(&b.wallet_id)
            .await
            .unwrap()
            .policy_ids,
        [a.policy_id]
    );
    assert_eq!(f.wallet_count(), 1);
}

#[tokio::test]
async fn wallet_creation_stops_at_the_cap_but_known_traders_still_work() {
    let (f, p) = fake_privy(&tmp("cap")).await;
    let p = p.with_new_wallet_cap(1);
    let a = p.wallet_for(trader()).await.unwrap();
    let e = p
        .wallet_for(Pubkey::new_unique())
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("quota"), "{e}");
    assert_eq!(p.wallet_for(trader()).await.unwrap().wallet_id, a.wallet_id);
    assert_eq!(f.wallet_count(), 1);
}

/// The live bug: a second server (its own store, so its own policy id) asked Privy for the
/// same trader's wallet with the same idempotency key and a new body, and Privy refused it.
#[tokio::test]
async fn a_second_server_with_its_own_store_reuses_the_traders_wallet() {
    let f = fake::Fake::new("app-test", "secret-test");
    let url = f.spawn().await.unwrap();
    let config = Config::new("app-test".into(), "secret-test".into(), url);
    let first = Privy::new(config.clone(), &tmp("server-a")).unwrap();
    let a = first.wallet_for(trader()).await.unwrap();

    let second = Privy::new(config, &tmp("server-b")).unwrap();
    {
        // Another server may hold a policy created from a different body.
        let mut s = second.store.lock().await;
        s.policy = Some(serde_json::json!({"older": true}));
        s.policy_id = Some("fake-policy-elsewhere".into());
    }
    let b = second.wallet_for(trader()).await.unwrap();
    assert_eq!(b.wallet_id, a.wallet_id);
    assert_eq!(b.address, a.address);
    assert_eq!(f.wallet_count(), 1);
    assert_eq!(
        second.wallet_for(trader()).await.unwrap().wallet_id,
        a.wallet_id
    );
}

#[tokio::test]
async fn an_adopted_older_wallet_is_reused_instead_of_a_second_one() {
    let f = fake::Fake::new("app-test", "secret-test");
    let url = f.spawn().await.unwrap();
    let config = Config::new("app-test".into(), "secret-test".into(), url);
    let older = f.wallet_without_external_id();
    let p = Privy::new(config.clone(), &tmp("adopt-a")).unwrap();
    let w = p.adopt(trader(), &older).await.unwrap();
    assert_eq!(
        w.external_id.as_deref(),
        Some(external_id(trader()).as_str())
    );
    // Adopting again is a no-op; adopting it for another trader is refused.
    p.adopt(trader(), &older).await.unwrap();
    assert!(p.adopt(Pubkey::new_unique(), &older).await.is_err());

    let elsewhere = Privy::new(config, &tmp("adopt-b")).unwrap();
    let v = elsewhere.wallet_for(trader()).await.unwrap();
    assert_eq!(v.wallet_id, older);
    assert_eq!(f.wallet_count(), 1);
}

#[test]
fn a_fee_override_other_than_zero_is_refused() {
    let wallet = Pubkey::new_from_array([5; 32]);
    let budget =
        solana_compute_budget_interface::ComputeBudgetInstruction::set_compute_unit_limit(1);
    let place = |fee: &[u8]| Instruction {
        program_id: FLIGHT,
        accounts: vec![AccountMeta::new(wallet, true)],
        data: [
            &PROXY_INSTRUCTION_WITH_FEE_OVERRIDE[..],
            fee,
            &PLACE_MARKET_ORDER[..],
            &[0; 4],
        ]
        .concat(),
    };
    let tx = |fee: &[u8]| unsigned_transaction(&[budget.clone(), place(fee)], wallet);
    check(&tx(&ZERO_FEE_OVERRIDE)).unwrap();
    let mut five = ZERO_FEE_OVERRIDE;
    five[1] = 5;
    assert!(check(&tx(&five)).is_err());
    assert!(check(&tx(&[0])).is_err(), "no override at all");
    assert_eq!(
        proxied(&place(&ZERO_FEE_OVERRIDE).data).map(|d| d[..8].to_vec()),
        Some(PLACE_MARKET_ORDER.to_vec())
    );
}

/// Privy at `status`, whatever is asked.
async fn privy_answering(status: u16) -> Client {
    let app = axum::Router::new().fallback(move || async move {
        (
            axum::http::StatusCode::from_u16(status).unwrap(),
            axum::Json(serde_json::json!({"error": "busy"})),
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Client::new(Config::new("app".into(), "secret".into(), url))
}

/// A sign Privy couldn't take (unreachable, 429, 5xx) is the network's failure, so the send
/// may be tried again; a 4xx refusal stays Privy's answer.
#[tokio::test]
async fn a_sign_privy_could_not_take_is_transient() {
    let down = Client::new(Config::new(
        "app".into(),
        "secret".into(),
        "http://127.0.0.1:9".into(),
    ));
    for client in [down, privy_answering(429).await, privy_answering(503).await] {
        let e = client.sign_transaction("w", &[0]).await.unwrap_err();
        assert!(crate::rpc::transient(&e), "{e:#}");
    }
    assert!(matches!(
        privy_answering(400).await.sign_transaction("w", &[0]).await,
        Ok(Signed::Refused { status: 400, .. })
    ));
}

/// Privy not answering in time, or answering a sign with a cut-off body, is the network's
/// failure: nothing was signed, so the send may go again.
#[tokio::test]
async fn a_sign_privy_did_not_answer_in_time_or_whole_is_transient() {
    let config = |url: String| Config::new("app".into(), "secret".into(), url);
    let silent = Client::with_timeout(
        config(crate::rpc::tests::silent().await),
        std::time::Duration::from_millis(200),
    );
    let e = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        silent.sign_transaction("w", &[0]),
    )
    .await
    .expect("the sign should time out by itself")
    .unwrap_err();
    assert!(crate::rpc::transient(&e), "{e:#}");
    let cut = Client::new(config(
        crate::rpc::tests::cut_off(r#"{"data":{"signed_transaction":"AAAA"}}"#).await,
    ));
    let e = cut.sign_transaction("w", &[0]).await.unwrap_err();
    assert!(crate::rpc::transient(&e), "{e:#}");
}
