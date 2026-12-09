use std::cell::RefCell;

use super::*;
use crate::executor::{Delegation, Executor, ReduceOnlyIoc};
use crate::landing::{LandError, Status, wire};
use crate::runtime::testing::{ROOT, metadata};

const TEMI: &str = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh";

fn temi() -> Pubkey {
    TEMI.parse().unwrap()
}

fn wallet() -> Pubkey {
    Pubkey::new_from_array([7; 32])
}

fn config() -> LiveConfig {
    LiveConfig::from_vars(None, Some(TEMI), None)
        .unwrap()
        .unwrap()
}

/// A close of 100 lots on a 482-lot SOL long that leaves 382, worth 10 USDC.
fn close_check() -> Check {
    Check {
        trader: temi(),
        symbol: "SOL".into(),
        side: PositionSide::Long,
        before: 482,
        after: Some(382),
        close_lots: Some(100),
        market_orders: vec![MarketOrder {
            side: Side::Ask,
            base_lots: 100,
            immediate_or_cancel: true,
            reduce_only: true,
        }],
        asset_id: 0,
        mark: Some(ChainMark {
            ticks: 6_100,
            set_at: 1_000,
            read_at: 1_000,
        }),
        conditional_orders: Vec::new(),
        cancels: Vec::new(),
        resting_after: Some(Vec::new()),
        notional_bound_usdc: 10.0,
        simulated_fill_usdc: 9.9,
    }
}

#[test]
fn live_mode_is_off_unless_traders_are_listed_and_the_kill_switch_is_off() {
    assert_eq!(LiveConfig::from_vars(None, None, None).unwrap(), None);
    assert_eq!(
        LiveConfig::from_vars(None, Some(" , "), None).unwrap(),
        None
    );
    assert_eq!(
        LiveConfig::from_vars(Some("0"), Some(TEMI), None).unwrap(),
        None
    );
    assert_eq!(
        LiveConfig::from_vars(Some("off"), Some(TEMI), None).unwrap(),
        None
    );
    let c = LiveConfig::from_vars(Some("1"), Some(&format!(" {TEMI} ,")), None)
        .unwrap()
        .unwrap();
    assert_eq!(c.traders, BTreeSet::from([temi()]));
    assert_eq!(c.max_usdc, 15.0);
    assert_eq!(c.short_traders(), ["27M9…BpUh"]);
    assert!(!c.is_live(&Pubkey::new_from_array([1; 32])));
}

#[test]
fn a_bad_trader_or_cap_refuses_to_start() {
    assert!(LiveConfig::from_vars(None, Some("not-an-address"), None).is_err());
    for bad in ["0", "-1", "NaN", "inf", "ten"] {
        assert!(
            LiveConfig::from_vars(None, Some(TEMI), Some(bad)).is_err(),
            "{bad}"
        );
    }
    let c = LiveConfig::from_vars(None, Some(TEMI), Some("5"))
        .unwrap()
        .unwrap();
    assert_eq!(c.max_usdc, 5.0);
}

#[test]
fn a_reduce_only_close_inside_every_limit_passes() {
    assert_eq!(check_limits(&config(), &close_check()), Ok(()));
}

#[test]
fn only_listed_traders_pass() {
    let c = Check {
        trader: Pubkey::new_from_array([1; 32]),
        ..close_check()
    };
    assert!(
        check_limits(&config(), &c)
            .unwrap_err()
            .contains("not a live trader")
    );
}

#[test]
fn only_the_live_markets_pass() {
    for (symbol, ok) in [
        ("SOL", true),
        ("BTC", true),
        ("ETH", true),
        ("SUI", true),
        ("BNB", false),
        ("ZEC", false),
        ("LINK", false),
        ("sol", false),
        ("AAPL", false),
        ("GOLD", false),
        ("kBONK", false),
    ] {
        let c = Check {
            symbol: symbol.into(),
            ..close_check()
        };
        assert_eq!(check_limits(&config(), &c).is_ok(), ok, "{symbol}");
    }
}

#[test]
fn reduce_only_refuses_anything_that_opens_grows_or_flips() {
    let refused = |c: Check, why: &str| {
        let e = check_limits(&config(), &c).unwrap_err();
        assert!(e.contains(why), "{e}");
    };
    refused(
        Check {
            before: 0,
            ..close_check()
        },
        "no SOL position",
    );
    refused(
        Check {
            side: PositionSide::Short,
            ..close_check()
        },
        "holds 482 lots",
    );
    refused(
        Check {
            close_lots: Some(483),
            ..close_check()
        },
        "the close is 483 lots",
    );
    refused(
        Check {
            after: Some(483),
            ..close_check()
        },
        "would grow",
    );
    refused(
        Check {
            after: Some(-10),
            ..close_check()
        },
        "would flip",
    );
    refused(
        Check {
            after: None,
            ..close_check()
        },
        "didn't return the position",
    );
    let order = close_check().market_orders[0];
    for (o, why) in [
        (
            MarketOrder {
                reduce_only: false,
                ..order
            },
            "without the ReduceOnly flag",
        ),
        (
            MarketOrder {
                side: Side::Bid,
                ..order
            },
            "would grow a long",
        ),
        (
            MarketOrder {
                immediate_or_cancel: false,
                ..order
            },
            "isn't immediate-or-cancel",
        ),
        (
            MarketOrder {
                base_lots: 483,
                ..order
            },
            "a market order for 483 lots",
        ),
    ] {
        refused(
            Check {
                market_orders: vec![o],
                ..close_check()
            },
            why,
        );
    }
}

#[test]
fn a_stop_move_leaving_the_position_alone_passes_and_a_short_closes_with_bids() {
    let stop = Check {
        close_lots: None,
        market_orders: vec![],
        after: Some(482),
        notional_bound_usdc: 0.0,
        simulated_fill_usdc: 0.0,
        ..close_check()
    };
    assert_eq!(check_limits(&config(), &stop), Ok(()));
    let short = Check {
        side: PositionSide::Short,
        before: -482,
        after: Some(-382),
        market_orders: vec![MarketOrder {
            side: Side::Bid,
            ..close_check().market_orders[0]
        }],
        ..close_check()
    };
    assert_eq!(check_limits(&config(), &short), Ok(()));
}

#[test]
fn the_notional_cap_refuses_past_15_usdc_bound_or_filled() {
    let at = |bound: f64, fill: f64| {
        check_limits(
            &config(),
            &Check {
                notional_bound_usdc: bound,
                simulated_fill_usdc: fill,
                ..close_check()
            },
        )
    };
    assert_eq!(at(15.0, 15.0), Ok(()));
    assert!(
        at(15.01, 1.0)
            .unwrap_err()
            .contains("could fill 15.01 USDC")
    );
    assert!(
        at(1.0, 15.01)
            .unwrap_err()
            .contains("filled in simulation 15.01")
    );
    assert!(at(f64::NAN, 1.0).is_err());
    assert!(at(f64::INFINITY, 1.0).is_err());
}

/// A fake chain and signer: simulations as given, and every land call counted.
struct FakeWire {
    sim: LiveSim,
    land: Result<Landed, LandError>,
    landed: RefCell<Vec<Vec<u8>>>,
    /// What `settle` says for any send, and the (signature, last valid height) it was asked.
    settled: RefCell<bool>,
    asked: RefCell<Vec<(String, u64)>>,
}

impl FakeWire {
    fn ok(position_after: i64) -> Self {
        Self {
            sim: LiveSim {
                error: None,
                retry: false,
                units: Some(60_000),
                position_after: Some(position_after),
                fill_usdc: 9.9,
                logs: Vec::new(),
                resting_after: Some(Vec::new()),
                mark: Some(ChainMark {
                    ticks: 6_100,
                    set_at: 1_000,
                    read_at: 1_000,
                }),
            },
            land: Ok(Landed {
                signature: "5ig".into(),
                slot: 1,
                status: Status::Confirmed,
            }),
            landed: RefCell::default(),
            settled: RefCell::default(),
            asked: RefCell::default(),
        }
    }
}

impl Wire for FakeWire {
    async fn latest_blockhash(&self) -> anyhow::Result<Hash> {
        Ok(Hash::new_from_array([3; 32]))
    }

    async fn simulate(&self, _: &[u8], _: Pubkey, _: &str) -> anyhow::Result<LiveSim> {
        Ok(self.sim.clone())
    }

    async fn land(&self, _: Ticket, _: Pubkey, build: Build<'_>) -> anyhow::Result<Landed> {
        self.landed
            .borrow_mut()
            .push(wire(&build(Hash::new_from_array([4; 32]))));
        self.land.clone().map_err(Into::into)
    }

    async fn settled(&self, signature: &str, last_valid: u64) -> anyhow::Result<Option<bool>> {
        self.asked
            .borrow_mut()
            .push((signature.to_string(), last_valid));
        Ok(self.settled.borrow().then_some(true))
    }
}

/// No cap on how many sends a trader gets: 100 in a minute all go.
#[tokio::test]
async fn the_gate_never_refuses_a_send_for_how_many_came_before() {
    let wire = FakeWire::ok(382);
    let mut gate = Gate::new(config());
    let build = |h: Hash| live_transaction(&[], wallet(), h);
    let t0 = 1_000_000;
    for i in 0..100 {
        let r = gate.send(&wire, &close_check(), &build, t0 + i * 600).await;
        assert!(r.is_ok_and(|l| l.is_ok()), "send {i}");
    }
    assert_eq!(wire.landed.borrow().len(), 100);
}

#[tokio::test]
async fn the_gate_never_lands_what_a_limit_refuses() {
    let wire = FakeWire::ok(382);
    let mut gate = Gate::new(config());
    let build = |h: Hash| live_transaction(&[], wallet(), h);
    for c in [
        Check {
            trader: Pubkey::new_from_array([1; 32]),
            ..close_check()
        },
        Check {
            symbol: "BNB".into(),
            ..close_check()
        },
        Check {
            after: Some(500),
            ..close_check()
        },
        Check {
            notional_bound_usdc: 16.0,
            ..close_check()
        },
    ] {
        assert!(gate.send(&wire, &c, &build, 0).await.is_err());
    }
    assert!(wire.landed.borrow().is_empty());
}

/// Temi's SOL long, closed by the executor's own reduce-only IOC with the Privy wallet as
/// position authority.
async fn close_attempt_ixs(base_lots: u64) -> Vec<Instruction> {
    let store = crate::executor::store_from_json(
        &std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap(),
    )
    .unwrap();
    let ex = Executor::new(metadata(), store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: temi(),
        signer: wallet(),
        subaccount_index: 0,
    };
    let order = ReduceOnlyIoc {
        symbol: "SOL".into(),
        side: Side::Ask,
        base_lots,
        limit_price: 120.0,
        client_order_id: 9,
    };
    vec![
        ex.wrap(ex.reduce_only_ioc(who, &order).await.unwrap(), who)
            .unwrap(),
    ]
}

#[tokio::test]
async fn the_executors_close_decodes_as_a_reduce_only_ioc_and_a_cleared_flag_is_refused() {
    let tx = wire(&live_transaction(
        &close_attempt_ixs(100).await,
        wallet(),
        Hash::new_from_array([3; 32]),
    ));
    assert_eq!(
        market_orders(&tx),
        Ok(vec![MarketOrder {
            side: Side::Ask,
            base_lots: 100,
            immediate_or_cancel: true,
            reduce_only: true,
        }])
    );
    // The flags byte is the order packet's second to last, and the proxy is the last
    // instruction.
    let mut cleared = tx.clone();
    let at = cleared.len() - 2;
    assert_eq!(cleared[at], 128);
    cleared[at] = 0;
    let orders = market_orders(&cleared).unwrap();
    assert!(!orders[0].reduce_only);
    let e = check_limits(
        &config(),
        &Check {
            market_orders: orders,
            ..close_check()
        },
    )
    .unwrap_err();
    assert!(e.contains("without the ReduceOnly flag"), "{e}");
}

#[test]
fn a_transaction_with_a_second_signer_is_refused() {
    let ixs = vec![solana_instruction::Instruction {
        program_id: crate::register::COMPUTE_BUDGET,
        accounts: vec![solana_instruction::AccountMeta::new_readonly(
            Pubkey::new_from_array([9; 32]),
            true,
        )],
        data: vec![],
    }];
    let tx = wire(&live_transaction(
        &ixs,
        wallet(),
        Hash::new_from_array([3; 32]),
    ));
    assert_eq!(
        market_orders(&tx),
        Err("a live transaction has exactly one signer".into())
    );
}

fn close_tx() -> Tx {
    Tx::Close {
        symbol: "SOL".into(),
        side: PositionSide::Long,
        base_lots: 100,
        mark: 12_000,
        client_order_id: 9,
    }
}

#[tokio::test]
async fn execute_simulates_checks_and_lands_once_recording_the_signature() {
    let wire = FakeWire::ok(382);
    let mut gate = Gate::new(config());
    let tx = close_tx();
    let out = execute(
        &mut gate,
        &wire,
        Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: close_attempt_ixs(100).await,
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 10.0,
        },
    )
    .await;
    assert_eq!(
        out,
        Outcome {
            signature: Some("5ig".into()),
            status: Some("confirmed".into()),
            refused: None,
            error: None,
            retry: false,
        }
    );
    assert!(out.landed());
    let landed = wire.landed.borrow();
    assert_eq!(landed.len(), 1);
    // What land signs is the same instructions, the wallet paying, at land's blockhash.
    assert_eq!(market_orders(&landed[0]).unwrap()[0].base_lots, 100);
}

#[tokio::test]
async fn execute_sends_nothing_when_the_simulation_fails_or_a_limit_refuses() {
    let tx = close_tx();
    let cases: [(FakeWire, i64, f64, &str); 3] = [
        (
            FakeWire {
                sim: LiveSim {
                    error: Some("InsufficientFundsForFee".into()),
                    ..LiveSim::default()
                },
                ..FakeWire::ok(382)
            },
            482,
            10.0,
            "the simulation failed: InsufficientFundsForFee",
        ),
        (FakeWire::ok(482 + 100), 482, 10.0, "would grow"),
        (FakeWire::ok(382), 482, 15.5, "notional cap"),
    ];
    for (wire, before, bound, why) in cases {
        let mut gate = Gate::new(config());
        let out = execute(
            &mut gate,
            &wire,
            Attempt {
                trader: temi(),
                signer: wallet(),
                tx: &tx,
                ixs: close_attempt_ixs(100).await,
                before,
                asset_id: 0,
                notional_bound_usdc: bound,
            },
        )
        .await;
        assert_eq!(out.signature, None);
        assert_eq!(out.status, None);
        assert!(
            out.refused.as_deref().is_some_and(|r| r.contains(why)),
            "{out:?}"
        );
        assert!(wire.landed.borrow().is_empty(), "{why}");
    }
}

#[tokio::test]
async fn a_landing_failure_is_reported_failed_not_landed() {
    assert!(
        !outcome(Err(LandError::Rejected {
            signature: "a".into(),
            message: "no".into()
        }
        .into()))
        .retry
    );
    let wire = FakeWire {
        land: Err(LandError::Expired {
            signatures: vec!["a".into(), "b".into()],
        }),
        ..FakeWire::ok(382)
    };
    let mut gate = Gate::new(config());
    let tx = close_tx();
    let out = execute(
        &mut gate,
        &wire,
        Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: close_attempt_ixs(100).await,
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 10.0,
        },
    )
    .await;
    assert!(!out.landed());
    assert_eq!(out.status.as_deref(), Some("failed"));
    assert_eq!(
        out.error.as_deref(),
        Some("blockhash expired twice without landing: a, b")
    );
    // The trader isn't left in flight: the next send goes through.
    let build = |h: Hash| live_transaction(&[], wallet(), h);
    assert!(gate.send(&wire, &close_check(), &build, 0).await.is_ok());
}

#[tokio::test]
async fn a_send_that_may_still_land_blocks_the_trader_until_the_chain_settles_it() {
    let wire = FakeWire {
        land: Err(LandError::Unknown {
            signature: "maybe".into(),
            last_valid_block_height: 300,
        }),
        ..FakeWire::ok(382)
    };
    let mut gate = Gate::new(config());
    let tx = close_tx();
    let out = execute(
        &mut gate,
        &wire,
        Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: close_attempt_ixs(100).await,
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 10.0,
        },
    )
    .await;
    assert_eq!(out.signature.as_deref(), Some("maybe"));
    assert_eq!(out.status.as_deref(), Some("sent"));
    assert!(!out.landed());
    let build = |h: Hash| live_transaction(&[], wallet(), h);
    let e = gate
        .send(&wire, &close_check(), &build, 0)
        .await
        .err()
        .unwrap();
    assert!(e.contains("maybe may still land"), "{e}");
    assert_eq!(wire.landed.borrow().len(), 1);
    // The gate asks about that signature with its blockhash's last valid height.
    assert_eq!(*wire.asked.borrow(), [("maybe".to_string(), 300)]);
    // Once settle says it landed or can never land, the trader is free again.
    *wire.settled.borrow_mut() = true;
    assert!(gate.send(&wire, &close_check(), &build, 0).await.is_ok());
    assert_eq!(wire.landed.borrow().len(), 2);
}

/// Landing's RPC: a 10,000 micro-lamport fee market, every send confirmed at once.
#[derive(Default)]
struct FakeLandingRpc {
    sent: RefCell<Vec<Vec<u8>>>,
}

impl crate::landing::LandingRpc for FakeLandingRpc {
    async fn recent_fees(&self, _: &[Pubkey]) -> anyhow::Result<Vec<u64>> {
        Ok(vec![10_000])
    }
    async fn latest_blockhash(&self) -> anyhow::Result<(Hash, u64)> {
        Ok((Hash::new_from_array([3; 32]), 1_000))
    }
    async fn block_height(&self) -> anyhow::Result<u64> {
        Ok(0)
    }
    async fn signature_status(
        &self,
        _: &Signature,
        _: bool,
    ) -> anyhow::Result<Option<crate::landing::SigStatus>> {
        Ok(Some(crate::landing::SigStatus {
            slot: 1,
            confirmation: crate::landing::Confirmation::Confirmed,
            err: None,
        }))
    }
    async fn send(&self, tx: &[u8]) -> Result<(), crate::landing::SendError> {
        self.sent.borrow_mut().push(tx.to_vec());
        Ok(())
    }
}

/// Records every transaction it simulates and answers with `sim`.
struct RecordingSim {
    sim: LiveSim,
    seen: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl SimulateExact for RecordingSim {
    fn simulate_exact<'a>(
        &'a self,
        tx: &'a [u8],
        _: Pubkey,
        _: &'a str,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<LiveSim>> {
        self.seen.lock().unwrap().push(tx.to_vec());
        let sim = self.sim.clone();
        Box::pin(async move { Ok(sim) })
    }
}

/// Signs anything with a fixed signature, recording what it signed.
#[derive(Default)]
struct RecordingSigner {
    signed: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl LiveSigner for RecordingSigner {
    fn sign(
        &self,
        mut tx: VersionedTransaction,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<VersionedTransaction>> {
        Box::pin(async move {
            self.signed.lock().unwrap().push(wire(&tx));
            tx.signatures = vec![Signature::from([1; 64])];
            Ok(tx)
        })
    }
}

/// Lands a real 100-lot close through `landing::land_with`, which adds the priority fee
/// between building the transaction and signing it. Returns what was simulated, signed and
/// sent, the unsigned transaction as built, and the result.
async fn land_a_close(
    position_after: Option<i64>,
) -> (
    Vec<Vec<u8>>,
    Vec<Vec<u8>>,
    Vec<Vec<u8>>,
    Vec<u8>,
    anyhow::Result<Landed>,
) {
    let ixs = close_attempt_ixs(100).await;
    let mut gate = Gate::new(config());
    let ticket = gate
        .reserve(&FakeWire::ok(382), &close_check(), 0)
        .await
        .unwrap();
    let sim = RecordingSim {
        sim: LiveSim {
            position_after,
            fill_usdc: 10.0,
            ..LiveSim::default()
        },
        seen: Default::default(),
    };
    let privy = RecordingSigner::default();
    let rpc = FakeLandingRpc::default();
    let build = |h: Hash| live_transaction(&ixs, wallet(), h);
    let landed = crate::landing::land_with(
        &rpc,
        &SimulateFirst {
            ticket: &ticket,
            sim: &sim,
            signer: &privy,
        },
        build,
        crate::landing::Timing {
            poll: std::time::Duration::from_millis(1),
            attempt_deadline: std::time::Duration::from_secs(1),
        },
    )
    .await;
    let built = wire(&build(Hash::new_from_array([3; 32])));
    (
        sim.seen.into_inner().unwrap(),
        privy.signed.into_inner().unwrap(),
        rpc.sent.into_inner(),
        built,
        landed,
    )
}

#[tokio::test]
async fn the_transaction_simulated_is_the_one_signed_and_sent_priority_fee_included() {
    let (simulated, signed, sent, built, landed) = land_a_close(Some(382)).await;
    assert_eq!(landed.unwrap().status, Status::Confirmed);
    assert_eq!(simulated.len(), 1);
    assert_eq!(sent.len(), 1);
    // Byte for byte: the simulated transaction is the one Privy signed, and the sent one is
    // it with the signature filled in.
    assert_eq!(signed, simulated);
    assert_eq!(sent[0][65..], simulated[0][65..]);
    assert_eq!(sent[0][1..65], [1; 64]);
    // And it isn't the transaction as built: landing added the priority fee first.
    assert_ne!(simulated[0], built);
    assert!(simulated[0].len() > built.len());
}

#[tokio::test]
async fn nothing_is_signed_or_sent_when_the_final_transaction_breaks_a_limit() {
    // With the fee in, the close would leave the position bigger than before.
    let (simulated, signed, sent, _, landed) = land_a_close(Some(582)).await;
    let e = format!("{:#}", landed.unwrap_err());
    assert!(e.contains("refused to sign the final transaction"), "{e}");
    assert_eq!(simulated.len(), 1);
    assert!(signed.is_empty());
    assert!(sent.is_empty());
}

#[test]
fn live_all_makes_every_trader_live_and_the_kill_switch_still_wins() {
    let stranger = Pubkey::new_from_array([42; 32]);
    assert!(!config().is_live(&stranger));
    let all = LiveConfig::from_vars_all(None, None, None, Some("1"))
        .unwrap()
        .unwrap();
    assert!(all.all);
    assert!(all.is_live(&stranger) && all.is_live(&temi()));
    // Off unless set.
    assert_eq!(
        LiveConfig::from_vars_all(None, None, None, None).unwrap(),
        None
    );
    assert_eq!(
        LiveConfig::from_vars_all(None, Some(TEMI), None, Some("0"))
            .unwrap()
            .map(|c| c.is_live(&stranger)),
        Some(false)
    );
    for kill in ["0", "false", "off"] {
        assert_eq!(
            LiveConfig::from_vars_all(Some(kill), Some(TEMI), None, Some("1")).unwrap(),
            None,
            "{kill}"
        );
    }
    assert!(LiveConfig::from_vars_all(None, None, None, Some("yes")).is_err());
}

#[tokio::test]
async fn a_send_an_earlier_run_left_pending_holds_the_trader_until_it_settles() {
    let wire = FakeWire::ok(382);
    let mut gate = Gate::new(config());
    gate.hold(temi(), "before-restart".into(), 300);
    assert!(!gate.release(&wire, temi()).await);
    let build = |h: Hash| live_transaction(&[], wallet(), h);
    let e = gate
        .send(&wire, &close_check(), &build, 0)
        .await
        .err()
        .unwrap();
    assert!(e.contains("before-restart may still land"), "{e}");
    assert_eq!(wire.landed.borrow().len(), 0);
    *wire.settled.borrow_mut() = true;
    assert!(gate.release(&wire, temi()).await);
    assert_eq!(
        *wire.asked.borrow(),
        [
            ("before-restart".to_string(), 300),
            ("before-restart".to_string(), 300),
            ("before-restart".to_string(), 300)
        ]
    );
    assert!(gate.send(&wire, &close_check(), &build, 0).await.is_ok());
    assert_eq!(wire.landed.borrow().len(), 1);
}

#[tokio::test]
async fn a_trader_with_a_send_in_flight_is_not_released() {
    let wire = FakeWire::ok(382);
    let mut gate = Gate::new(config());
    let _ticket = gate.reserve(&wire, &close_check(), 0).await.unwrap();
    assert!(!gate.release(&wire, temi()).await);
    gate.settle(
        temi(),
        &Ok(Landed {
            signature: "5ig".into(),
            slot: 1,
            status: Status::Confirmed,
        }),
    );
    assert!(gate.release(&wire, temi()).await);
}

/// A long's stop as Ratchet builds it: falling trigger, selling, sized in lots.
fn stop_order(base_lots: u64) -> ConditionalOrder {
    ConditionalOrder {
        asset_id: 0,
        greater: None,
        less: Some(TriggerLeg {
            greater_than: false,
            side: Side::Ask,
            trigger: 6_000,
            execution: 5_880,
        }),
        base_lots: Some(base_lots),
        percent: None,
    }
}

fn stop_check(order: ConditionalOrder, resting: Vec<RestingLeg>) -> Check {
    Check {
        after: Some(482),
        close_lots: None,
        market_orders: Vec::new(),
        conditional_orders: vec![order],
        resting_after: Some(resting),
        ..close_check()
    }
}

fn falling(base_lots: Option<u64>) -> RestingLeg {
    RestingLeg {
        greater_than: false,
        bid: false,
        base_lots,
    }
}

#[test]
fn a_conditional_order_is_checked_in_the_bytes() {
    let ok = stop_check(stop_order(482), vec![falling(Some(482))]);
    assert_eq!(check_limits(&config(), &ok), Ok(()));
    let refused = |o: ConditionalOrder| {
        check_limits(&config(), &stop_check(o, vec![falling(Some(1))])).unwrap_err()
    };
    let leg = stop_order(482).less.unwrap();
    assert_eq!(
        refused(ConditionalOrder {
            asset_id: 1,
            ..stop_order(482)
        }),
        "a conditional order for asset 1 in a SOL transaction (asset 0)"
    );
    assert_eq!(
        refused(ConditionalOrder {
            less: Some(TriggerLeg {
                side: Side::Bid,
                execution: 6_120,
                ..leg
            }),
            ..stop_order(482)
        }),
        "reduce-only: a conditional Bid order would grow the position"
    );
    assert_eq!(
        refused(ConditionalOrder {
            less: Some(TriggerLeg {
                greater_than: true,
                ..leg
            }),
            ..stop_order(482)
        }),
        "a conditional order's trigger direction doesn't match its leg"
    );
    assert_eq!(
        refused(ConditionalOrder {
            less: Some(TriggerLeg {
                execution: 6_100,
                ..leg
            }),
            ..stop_order(482)
        }),
        "a conditional order executes at 6100 for a trigger at 6000: the limit is on the wrong side"
    );
    assert_eq!(
        refused(ConditionalOrder {
            greater: Some(TriggerLeg {
                greater_than: true,
                trigger: 5_900,
                execution: 5_800,
                ..leg
            }),
            ..stop_order(482)
        }),
        "a conditional order's rising trigger 5900 is not above its falling one 6000"
    );
    assert_eq!(
        refused(stop_order(483)),
        "reduce-only: a conditional order for 483 lots, the position 482"
    );
    assert_eq!(
        refused(ConditionalOrder {
            base_lots: None,
            percent: Some(100),
            ..stop_order(482)
        }),
        "notional cap: a conditional order sized as a percent of the position could fill more \
         than the cap once the position grows"
    );
    assert_eq!(
        refused(ConditionalOrder {
            greater: None,
            less: None,
            ..stop_order(482)
        }),
        "a conditional order without a trigger"
    );
}

#[test]
fn the_legs_firing_the_same_way_add_up_to_the_position_at_most() {
    let check = |resting| check_limits(&config(), &stop_check(stop_order(200), resting));
    assert_eq!(check(vec![falling(Some(200)), falling(Some(282))]), Ok(()));
    assert_eq!(
        check(vec![falling(Some(200)), falling(Some(283))]),
        Err("the conditional orders firing on a fall add up to 483 lots, the position 482".into())
    );
    assert_eq!(
        check(vec![falling(Some(200)), falling(None)]),
        Err("the conditional orders firing on a fall add up to 682 lots, the position 482".into())
    );
    // A take-profit ladder fires the other way and has its own 100%.
    let rising = RestingLeg {
        greater_than: true,
        ..falling(Some(482))
    };
    assert_eq!(check(vec![falling(Some(482)), rising]), Ok(()));
    assert_eq!(
        check(vec![
            falling(Some(200)),
            RestingLeg {
                bid: true,
                ..falling(Some(1))
            }
        ]),
        Err("reduce-only: a resting conditional order would grow the position".into())
    );
}

/// A leg closing a `long` (selling) or a short (buying), with its IOC 2% past the trigger.
fn leg(long: bool, rises: bool, trigger: u64) -> TriggerLeg {
    TriggerLeg {
        greater_than: rises,
        side: if long { Side::Ask } else { Side::Bid },
        trigger,
        execution: if long {
            trigger * 98 / 100
        } else {
            trigger * 102 / 100
        },
    }
}

/// The limits on one conditional order with `leg`, for a 482-lot position, with `mark` on
/// chain set at slot `set` and read at slot 1000.
fn against_mark(long: bool, l: TriggerLeg, mark: u64, set: u64) -> Result<(), String> {
    let (greater, less) = if l.greater_than {
        (Some(l), None)
    } else {
        (None, Some(l))
    };
    let before = if long { 482 } else { -482 };
    check_limits(
        &config(),
        &Check {
            side: if long {
                PositionSide::Long
            } else {
                PositionSide::Short
            },
            before,
            after: Some(before),
            mark: Some(ChainMark {
                ticks: mark,
                set_at: set,
                read_at: 1_000,
            }),
            ..stop_check(
                ConditionalOrder {
                    greater,
                    less,
                    ..stop_order(482)
                },
                Vec::new(),
            )
        },
    )
}

#[test]
fn every_trigger_sits_at_least_a_tenth_of_a_percent_from_the_mark_on_its_side() {
    let at = |long, rises, trigger| against_mark(long, leg(long, rises, trigger), 10_000, 1_000);
    // A long: stop below, take-profit above. 0.1% of a 10000-tick mark is 10 ticks: exactly
    // that passes, a tick less doesn't.
    assert_eq!(at(true, false, 9_990), Ok(()));
    assert_eq!(
        at(true, false, 9_991),
        Err(
            "a long's stop must sit at least 0.10% below the mark: its trigger is 9991 ticks, \
             the mark 10000 (0.09% below)"
                .into()
        )
    );
    assert_eq!(
        at(true, false, 10_000),
        Err(
            "a long's stop must sit at least 0.10% below the mark: its trigger is 10000 ticks, \
             the mark 10000 (at the mark)"
                .into()
        )
    );
    assert_eq!(
        at(true, false, 10_050),
        Err(
            "a long's stop must sit at least 0.10% below the mark: its trigger is 10050 ticks, \
             the mark 10000 (0.50% above)"
                .into()
        )
    );
    assert_eq!(at(true, true, 10_010), Ok(()));
    assert_eq!(
        at(true, true, 10_009),
        Err(
            "a long's take-profit must sit at least 0.10% above the mark: its trigger is 10009 \
             ticks, the mark 10000 (0.09% above)"
                .into()
        )
    );
    // A short: stop above, take-profit below.
    assert_eq!(at(false, true, 10_010), Ok(()));
    assert_eq!(
        at(false, true, 10_009),
        Err(
            "a short's stop must sit at least 0.10% above the mark: its trigger is 10009 ticks, \
             the mark 10000 (0.09% above)"
                .into()
        )
    );
    assert_eq!(
        at(false, true, 9_999),
        Err(
            "a short's stop must sit at least 0.10% above the mark: its trigger is 9999 ticks, \
             the mark 10000 (0.01% below)"
                .into()
        )
    );
    assert_eq!(at(false, false, 9_990), Ok(()));
    assert_eq!(
        at(false, false, 9_991),
        Err(
            "a short's take-profit must sit at least 0.10% below the mark: its trigger is 9991 \
             ticks, the mark 10000 (0.09% below)"
                .into()
        )
    );
    // A mark that isn't a round number: 0.1% of 5953 ticks is 5.953, so 6 ticks, not 5.
    assert_eq!(
        against_mark(true, leg(true, false, 5_947), 5_953, 1_000),
        Ok(())
    );
    assert!(against_mark(true, leg(true, false, 5_948), 5_953, 1_000).is_err());
}

#[test]
fn a_trigger_needs_a_fresh_mark_on_chain() {
    let stop = leg(true, false, 9_000);
    assert_eq!(against_mark(true, stop, 10_000, 950), Ok(()));
    assert_eq!(
        against_mark(true, stop, 10_000, 949),
        Err(
            "the mark on chain is 51 slots old (at most 50): too stale to check the order's \
             triggers against"
                .into()
        )
    );
    assert_eq!(
        against_mark(true, stop, 0, 1_000),
        Err("no mark price on chain to check the order's triggers against".into())
    );
    let unread = Check {
        mark: None,
        ..stop_check(stop_order(482), Vec::new())
    };
    assert_eq!(
        check_limits(&config(), &unread),
        Err("no mark price on chain to check the order's triggers against".into())
    );
}

/// Temi's SOL long's stop at `trigger`, as the executor builds it, sized at 482 lots.
async fn stop_attempt_ixs(trigger: u64) -> Vec<Instruction> {
    let store = crate::executor::store_from_json(
        &std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap(),
    )
    .unwrap();
    let ex = Executor::new(metadata(), store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: temi(),
        signer: wallet(),
        subaccount_index: 0,
    };
    let stop =
        crate::executor::NativeStop::with_slippage(PositionSide::Long, trigger, 200).sized(482);
    vec![
        ex.wrap(ex.place_stop(who, metadata(), "SOL", stop).unwrap(), who)
            .unwrap(),
    ]
}

/// A stop placed when the mark on chain was 6100 ticks: armed, then signed after the mark
/// fell to `at_signing`. What the signing simulation reads decides, not the mark at arming.
async fn sign_a_stop_after_the_mark_moved(
    at_signing: ChainMark,
) -> (Vec<Vec<u8>>, anyhow::Result<Landed>) {
    let ixs = stop_attempt_ixs(6_000).await;
    let tx = Tx::PlaceStop {
        symbol: "SOL".into(),
        side: PositionSide::Long,
        trigger: 6_000,
        replace: None,
    };
    let mut gate = Gate::new(config());
    let mut wire = FakeWire::ok(482);
    wire.sim.fill_usdc = 0.0;
    wire.sim.resting_after = Some(vec![falling(Some(482))]);
    let ticket = prepare(
        &mut gate,
        &wire,
        &Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: ixs.clone(),
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 0.0,
        },
    )
    .await
    .unwrap_or_else(|o| panic!("armed at a 6100 mark: {o:?}"));
    let sim = RecordingSim {
        sim: LiveSim {
            mark: Some(at_signing),
            ..wire.sim.clone()
        },
        seen: Default::default(),
    };
    let privy = RecordingSigner::default();
    let rpc = FakeLandingRpc::default();
    let landed = crate::landing::land_with(
        &rpc,
        &SimulateFirst {
            ticket: &ticket,
            sim: &sim,
            signer: &privy,
        },
        |h: Hash| live_transaction(&ixs, wallet(), h),
        crate::landing::Timing {
            poll: std::time::Duration::from_millis(1),
            attempt_deadline: std::time::Duration::from_secs(1),
        },
    )
    .await;
    (privy.signed.into_inner().unwrap(), landed)
}

#[tokio::test]
async fn the_mark_a_stop_is_signed_against_is_read_on_chain_at_signing() {
    // Still 0.1% clear of the stop at signing (0.1% of 6007 rounds up to 7 ticks): signed.
    let (signed, landed) = sign_a_stop_after_the_mark_moved(ChainMark {
        ticks: 6_007,
        set_at: 1_009,
        read_at: 1_010,
    })
    .await;
    assert_eq!(landed.unwrap().status, Status::Confirmed);
    assert_eq!(signed.len(), 1);
    // The mark fell to 6006 between arming and signing: the stop is now 6 ticks, 0.0999%,
    // under it.
    let (signed, landed) = sign_a_stop_after_the_mark_moved(ChainMark {
        ticks: 6_006,
        set_at: 1_009,
        read_at: 1_010,
    })
    .await;
    let e = landed.unwrap_err();
    assert!(
        format!("{e:#}").contains(
            "held back by the mark on chain: refused to sign the final transaction: a long's \
             stop must sit at least 0.10% below the mark: its trigger is 6000 ticks, the mark \
             6006 (0.09% below)"
        ),
        "{e:#}"
    );
    assert!(signed.is_empty());
    // The mark moves: the order tries again rather than stop.
    assert!(outcome(Err(e)).retry);
    // The mark at signing hasn't moved for 60 slots: refused, whatever it says.
    let (signed, landed) = sign_a_stop_after_the_mark_moved(ChainMark {
        ticks: 6_100,
        set_at: 950,
        read_at: 1_010,
    })
    .await;
    let e = landed.unwrap_err();
    assert!(
        format!("{e:#}").contains("the mark on chain is 60 slots old"),
        "{e:#}"
    );
    assert!(signed.is_empty());
    assert!(outcome(Err(e)).retry);
}

#[tokio::test]
async fn a_stop_is_not_armed_against_a_mark_the_simulation_did_not_read_and_waits_for_one() {
    let tx = Tx::PlaceStop {
        symbol: "SOL".into(),
        side: PositionSide::Long,
        trigger: 6_000,
        replace: None,
    };
    let mut wire = FakeWire::ok(482);
    wire.sim.fill_usdc = 0.0;
    wire.sim.resting_after = Some(vec![falling(Some(482))]);
    wire.sim.mark = None;
    let refused = prepare(
        &mut Gate::new(config()),
        &wire,
        &Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: stop_attempt_ixs(6_000).await,
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 0.0,
        },
    )
    .await
    .err()
    .expect("refused");
    assert_eq!(
        refused.refused.as_deref(),
        Some(
            "held back by the mark on chain: no mark price on chain to check the order's \
             triggers against"
        )
    );
    assert!(refused.retry);
}

/// A trigger too near the mark waits for the mark to move; a broken limit is final, even
/// with the trigger near the mark too.
#[test]
fn a_trigger_near_the_mark_waits_and_a_broken_limit_does_not() {
    let near = Check {
        mark: Some(ChainMark {
            ticks: 6_005,
            set_at: 1_000,
            read_at: 1_000,
        }),
        ..stop_check(stop_order(482), Vec::new())
    };
    assert_eq!(
        check(&config(), &near),
        Err(Refusal::Mark(
            "a long's stop must sit at least 0.10% below the mark: its trigger is 6000 ticks, \
             the mark 6005 (0.08% below)"
                .into()
        ))
    );
    let over = Check {
        notional_bound_usdc: 16.0,
        ..near
    };
    assert_eq!(
        check(&config(), &over),
        Err(Refusal::Final(
            "notional cap: could fill 16.00 USDC, the cap is 15.00".into()
        ))
    );
}

mod restart {
    use std::sync::Arc;

    use super::*;
    use crate::persist::{Store, test_dir};

    fn cut_off() -> String {
        solana_transaction::Signature::from([7; 64]).to_string()
    }

    /// A saved signature that doesn't parse can't be checked on chain: it is reported and
    /// dropped, and nothing is sent until it has surely expired.
    #[tokio::test]
    async fn a_saved_send_that_cant_be_checked_sends_nothing_until_it_has_expired() {
        let dir = known("gate-garbled");
        Store::open(&dir)
            .unwrap()
            .put_pending(
                &temi().to_string(),
                crate::persist::PendingSend {
                    signature: "garbled".into(),
                    last_valid_block_height: 300,
                },
            )
            .unwrap();
        let store = Arc::new(Store::open(&dir).unwrap());
        let wire = FakeWire::ok(382);
        let mut gate = Gate::new(config()).with_store(store.clone(), 1_000);
        assert!(
            gate.send(&wire, &close_check(), &build, 1_000 + BLIND_MS - 1)
                .await
                .is_err()
        );
        assert_eq!(
            store.problems(),
            [format!(
                "the pending send garbled of {} can't be checked on chain: nothing is sent for 3 \
                 minutes, until it has expired",
                temi()
            )]
        );
        assert_eq!(Store::open(&dir).unwrap().pending(), BTreeMap::new());
        assert!(
            gate.send(&wire, &close_check(), &build, 1_000 + BLIND_MS)
                .await
                .is_ok()
        );
    }

    /// A store whose state was written by an earlier run, so its pending sends are known.
    fn known(name: &str) -> std::path::PathBuf {
        let dir = test_dir(name);
        Store::open(&dir).unwrap();
        dir
    }

    fn build(h: Hash) -> solana_transaction::versioned::VersionedTransaction {
        live_transaction(&[], wallet(), h)
    }

    /// The server dies after landing recorded and sent a transaction, before any status came
    /// back. The next run's gate, built from the same store, sends nothing for the trader
    /// until the chain settles that signature, then clears its record.
    #[tokio::test]
    async fn a_send_cut_off_by_a_restart_holds_the_trader_in_the_next_run_until_it_settles() {
        let dir = known("gate-restart");
        let wire = FakeWire::ok(382);
        {
            let mut gate = Gate::new(config()).with_store(Arc::new(Store::open(&dir).unwrap()), 0);
            let ticket = gate.reserve(&wire, &close_check(), 0).await.unwrap();
            ticket.record(&cut_off(), 300).unwrap();
        }
        let store = Arc::new(Store::open(&dir).unwrap());
        let mut gate = Gate::new(config()).with_store(store.clone(), 0);
        let e = gate
            .send(&wire, &close_check(), &build, 1)
            .await
            .err()
            .unwrap();
        assert!(
            e.contains(&format!("an earlier send {} may still land", cut_off())),
            "{e}"
        );
        assert_eq!(wire.landed.borrow().len(), 0);
        assert_eq!(*wire.asked.borrow(), [(cut_off(), 300)]);

        *wire.settled.borrow_mut() = true;
        assert!(gate.release(&wire, temi()).await);
        assert_eq!(store.pending(), BTreeMap::new());
        assert_eq!(Store::open(&dir).unwrap().pending(), BTreeMap::new());
        assert!(gate.send(&wire, &close_check(), &build, 2).await.is_ok());
        assert_eq!(wire.landed.borrow().len(), 1);
    }

    #[tokio::test]
    async fn settling_a_send_clears_its_record_unless_it_may_still_land() {
        let store = Arc::new(Store::open(known("gate-settle")).unwrap());
        let wire = FakeWire::ok(382);
        let mut gate = Gate::new(config()).with_store(store.clone(), 0);

        let ticket = gate.reserve(&wire, &close_check(), 0).await.unwrap();
        ticket.record("unknown", 300).unwrap();
        let unknown: anyhow::Result<Landed> = Err(LandError::Unknown {
            signature: "unknown".into(),
            last_valid_block_height: 300,
        }
        .into());
        gate.settle(temi(), &unknown);
        assert_eq!(store.pending()[&temi().to_string()].signature, "unknown");

        *wire.settled.borrow_mut() = true;
        let ticket = gate.reserve(&wire, &close_check(), 1).await.unwrap();
        ticket.record("landed", 400).unwrap();
        gate.settle(
            temi(),
            &Ok(Landed {
                signature: "landed".into(),
                slot: 1,
                status: Status::Confirmed,
            }),
        );
        assert_eq!(store.pending(), BTreeMap::new());
    }

    #[tokio::test]
    async fn an_unreadable_record_sends_nothing_until_any_send_it_held_has_expired() {
        let dir = test_dir("gate-blind");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pending.json"), b"{\"T\": {\"signature\": ").unwrap();
        let store = Arc::new(Store::open(&dir).unwrap());
        assert!(store.pending_unreadable());
        let wire = FakeWire::ok(382);
        let mut gate = Gate::new(config()).with_store(store, 1_000);
        let e = gate
            .send(&wire, &close_check(), &build, 1_000 + BLIND_MS - 1)
            .await
            .err()
            .unwrap();
        assert_eq!(
            e,
            "the record of live sends that may still land was missing or unreadable at startup; nothing is sent for 1 more seconds, until any such send has expired"
        );
        assert_eq!(wire.landed.borrow().len(), 0);
        assert!(
            gate.send(&wire, &close_check(), &build, 1_000 + BLIND_MS)
                .await
                .is_ok()
        );
    }
}

/// Privy couldn't be reached to sign: nothing went out, so the order tries again. A refusal
/// to sign is Privy's answer, not the network's.
#[test]
fn an_unreachable_signer_is_the_networks_fault() {
    let unreachable = outcome(Err(anyhow::Error::new(crate::rpc::Unreachable(
        "Privy sign: 503 overloaded".into(),
    ))));
    assert_eq!(
        (unreachable.retry, unreachable.error.as_deref()),
        (true, Some("Privy sign: 503 overloaded"))
    );
    assert!(!outcome(Err(anyhow::anyhow!("Privy refused to sign (400): policy"))).retry);
}

/// The signing simulation's RPC fails reading the mark.
struct MarkDown;

impl SimulateExact for MarkDown {
    fn simulate_exact<'a>(
        &'a self,
        _: &'a [u8],
        _: Pubkey,
        _: &'a str,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<LiveSim>> {
        Box::pin(async {
            Err(
                anyhow::Error::new(crate::rpc::Unreachable("503 from the RPC".into()))
                    .context("couldn't read the SOL mark on chain"),
            )
        })
    }
}

#[tokio::test]
async fn a_mark_the_rpc_could_not_read_at_signing_is_tried_again() {
    let ixs = stop_attempt_ixs(6_000).await;
    let tx = Tx::PlaceStop {
        symbol: "SOL".into(),
        side: PositionSide::Long,
        trigger: 6_000,
        replace: None,
    };
    let mut wire = FakeWire::ok(482);
    wire.sim.fill_usdc = 0.0;
    wire.sim.resting_after = Some(vec![falling(Some(482))]);
    let ticket = prepare(
        &mut Gate::new(config()),
        &wire,
        &Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: ixs.clone(),
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 0.0,
        },
    )
    .await
    .unwrap_or_else(|o| panic!("{o:?}"));
    let privy = RecordingSigner::default();
    let signed = SimulateFirst {
        ticket: &ticket,
        sim: &MarkDown,
        signer: &privy,
    }
    .sign(live_transaction(
        &ixs,
        wallet(),
        Hash::new_from_array([3; 32]),
    ))
    .await;
    let out = outcome(signed.map(|_| unreachable!("nothing is signed")));
    assert_eq!(
        (out.retry, out.error.as_deref()),
        (
            true,
            Some("couldn't read the SOL mark on chain: 503 from the RPC")
        )
    );
    assert!(privy.signed.into_inner().unwrap().is_empty());
}

/// A whole close of the 482-lot long behind a cancel of its crossed stop (index 1), cleared
/// with a full fill, then signed when the final simulation leaves `after` lots.
async fn sign_a_whole_close_that_cancels_the_stop(
    after: i64,
) -> (Vec<Vec<u8>>, anyhow::Result<Landed>) {
    let store = crate::executor::store_from_json(
        &std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap(),
    )
    .unwrap();
    let ex = Executor::new(metadata(), store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: temi(),
        signer: wallet(),
        subaccount_index: 0,
    };
    let mut ixs = vec![ex.cancel_stop(who, metadata(), "SOL", 1).unwrap()];
    ixs.extend(close_attempt_ixs(482).await);
    let tx = Tx::Close {
        symbol: "SOL".into(),
        side: PositionSide::Long,
        base_lots: 482,
        mark: 6_000,
        client_order_id: 9,
    };
    let mut gate = Gate::new(config());
    let wire = FakeWire::ok(0);
    let ticket = prepare(
        &mut gate,
        &wire,
        &Attempt {
            trader: temi(),
            signer: wallet(),
            tx: &tx,
            ixs: ixs.clone(),
            before: 482,
            asset_id: 0,
            notional_bound_usdc: 10.0,
        },
    )
    .await
    .unwrap_or_else(|o| panic!("a full fill clears: {o:?}"));
    let sim = RecordingSim {
        sim: LiveSim {
            position_after: Some(after),
            ..wire.sim.clone()
        },
        seen: Default::default(),
    };
    let privy = RecordingSigner::default();
    let landed = crate::landing::land_with(
        &FakeLandingRpc::default(),
        &SimulateFirst {
            ticket: &ticket,
            sim: &sim,
            signer: &privy,
        },
        |h: Hash| live_transaction(&ixs, wallet(), h),
        crate::landing::Timing {
            poll: std::time::Duration::from_millis(1),
            attempt_deadline: std::time::Duration::from_secs(1),
        },
    )
    .await;
    (privy.signed.into_inner().unwrap(), landed)
}

/// The book thinned between the shadow simulation and signing: the IOC would fill 382 of the
/// 482 lots with the stop already cancelled. The final simulation catches it and nothing is
/// signed, so the stop stays on what the close can't take.
#[tokio::test]
async fn a_close_that_cancels_the_stop_isnt_signed_if_it_would_fill_short() {
    let (signed, landed) = sign_a_whole_close_that_cancels_the_stop(0).await;
    assert_eq!(landed.unwrap().status, Status::Confirmed);
    assert_eq!(signed.len(), 1);
    let (signed, landed) = sign_a_whole_close_that_cancels_the_stop(100).await;
    let e = format!("{:#}", landed.unwrap_err());
    assert!(
        e.contains(
            "refused to sign the final transaction: the close cancels the position's stop but \
             would leave 100 of 482 lots open without it: its IOC fills short"
        ),
        "{e}"
    );
    assert!(signed.is_empty());
}

#[test]
fn a_close_that_cancels_a_stop_must_leave_the_position_flat() {
    let c = Check {
        cancels: vec![1],
        ..close_check()
    };
    assert_eq!(
        check_limits(&config(), &c),
        Err(
            "the close cancels the position's stop but would leave 382 of 482 lots open \
             without it: its IOC fills short"
                .into()
        )
    );
    let flat = Check {
        after: Some(0),
        close_lots: Some(482),
        market_orders: vec![MarketOrder {
            base_lots: 482,
            ..c.market_orders[0]
        }],
        ..c
    };
    assert_eq!(check_limits(&config(), &flat), Ok(()));
    // A partial close cancels nothing and may leave lots.
    assert_eq!(check_limits(&config(), &close_check()), Ok(()));
}

#[tokio::test]
async fn a_cancel_is_decoded_with_its_index() {
    let store = crate::executor::store_from_json(
        &std::fs::read(format!("{ROOT}/data/exchange/snapshot.json")).unwrap(),
    )
    .unwrap();
    let ex = Executor::new(metadata(), store, crate::executor::our_builder());
    let who = Delegation {
        trader_account: temi(),
        signer: wallet(),
        subaccount_index: 0,
    };
    let mut ixs = vec![
        ex.cancel_stop(who, metadata(), "SOL", 3).unwrap(),
        ex.cancel_stop(who, metadata(), "SOL", 7).unwrap(),
    ];
    ixs.extend(close_attempt_ixs(10).await);
    let tx = wire(&live_transaction(
        &ixs,
        wallet(),
        Hash::new_from_array([3; 32]),
    ));
    assert_eq!(cancelled_orders(&tx), Ok(vec![3, 7]));
    let close = wire(&live_transaction(
        &close_attempt_ixs(10).await,
        wallet(),
        Hash::new_from_array([3; 32]),
    ));
    assert_eq!(cancelled_orders(&close), Ok(Vec::new()));
}

/// A transaction that only cancels (no market order, no conditional order in its bytes) on a
/// position of `before` lots, which the simulation leaves alone.
fn cancel_check(before: i64) -> Check {
    Check {
        before,
        after: Some(before),
        close_lots: None,
        market_orders: Vec::new(),
        conditional_orders: Vec::new(),
        mark: None,
        notional_bound_usdc: 0.0,
        simulated_fill_usdc: 0.0,
        ..close_check()
    }
}

#[test]
fn a_cancel_only_transaction_passes_on_a_flat_flipped_or_over_the_cap_position() {
    assert_eq!(check_limits(&config(), &cancel_check(0)), Ok(()));
    assert_eq!(check_limits(&config(), &cancel_check(-5)), Ok(()));
    // 48,200 lots of SOL at 61 is about 29,400 USDC, far over the 15 USDC cap.
    assert_eq!(check_limits(&config(), &cancel_check(48_200)), Ok(()));
}

#[test]
fn a_cancel_only_transaction_is_refused_if_its_simulation_moves_or_fills_anything() {
    let refused = |c: Check| check_limits(&config(), &c).unwrap_err();
    assert_eq!(
        refused(Check {
            after: Some(-3),
            ..cancel_check(0)
        }),
        "a transaction that only cancels moved the position from 0 to -3 lots in simulation"
    );
    assert_eq!(
        refused(Check {
            simulated_fill_usdc: 0.5,
            ..cancel_check(0)
        }),
        "a transaction that only cancels could fill 0.00 USDC (filled 0.50 in simulation), the \
         cap is 15.00"
    );
    assert_eq!(
        refused(Check {
            notional_bound_usdc: 1.0,
            ..cancel_check(0)
        }),
        "a transaction that only cancels could fill 1.00 USDC (filled 0.00 in simulation), the \
         cap is 15.00"
    );
    assert_eq!(
        refused(Check {
            after: None,
            ..cancel_check(0)
        }),
        "the simulation didn't return the position after"
    );
    assert_eq!(
        refused(Check {
            trader: wallet(),
            ..cancel_check(0)
        }),
        format!("{} is not a live trader", wallet())
    );
}

#[test]
fn a_transaction_that_places_a_conditional_order_still_needs_the_position() {
    let refused = |before: i64| {
        check_limits(
            &config(),
            &Check {
                conditional_orders: vec![stop_order(10)],
                ..cancel_check(before)
            },
        )
        .unwrap_err()
    };
    assert_eq!(refused(0), "no SOL position to reduce");
    assert_eq!(
        refused(-5),
        "the order is for a Long position but the account holds -5 lots"
    );
}
