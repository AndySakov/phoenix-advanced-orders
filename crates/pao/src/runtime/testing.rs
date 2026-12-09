//! A fake shadow and mark source, for tests here and in the app: the demo trader as `pao demo`
//! read it, simulations that succeed (or fail) without the network.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use phoenix_rise::api::PhoenixMetadata;
use solana_pubkey::Pubkey;

use super::*;

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

pub(crate) fn metadata() -> &'static PhoenixMetadata {
    static M: OnceLock<PhoenixMetadata> = OnceLock::new();
    M.get_or_init(|| {
        crate::executor::metadata_from_json(
            &std::fs::read(format!("{ROOT}/data/exchange/exchange.json")).unwrap(),
        )
        .unwrap()
    })
}

pub(crate) fn tape() -> Vec<(u64, MarkTick)> {
    recorded_marks(&std::fs::read(format!("{ROOT}/{DEMO_TAPE}")).unwrap()).unwrap()
}

pub(crate) fn trader() -> Pubkey {
    DEMO_TRADER.parse().unwrap()
}

/// The demo trader as `pao demo` read it on 2026-12-06: SOL long 482 lots, native stop #1
/// at 58.93. Closes fill completely at the mark; every stop placement lands.
pub(crate) struct Fake {
    pub info: RefCell<TraderInfo>,
    pub fills: bool,
    /// The most lots one close fills, when it fills; `None` fills the whole close.
    pub max_fill: Option<u64>,
    pub sims: RefCell<Vec<Tx>>,
    /// Closes are live and land, leaving this many lots on chain.
    pub chain_after: Option<i64>,
    /// `execute` hands closes to a landing that hasn't finished (`sending`).
    pub sending: bool,
    /// How many times `execute` ran.
    pub executes: RefCell<u32>,
    /// What `execute` makes of a placement for a live trader; `None`: shadow mode.
    pub placed: Option<crate::live::Outcome>,
    /// What `is_live` says for the trader.
    pub live: bool,
    /// Sends `execute` refuses first with this network failure, one each, before the rest go
    /// as `placed` (or, for a close, the simulation) says.
    pub unreached: RefCell<Vec<String>>,
    /// What `resolved` says for a send that may still land.
    pub resolved: RefCell<Option<bool>>,
    /// Reads of the trader that fail before one succeeds.
    pub failing_reads: std::cell::Cell<u32>,
    /// Sends held from an earlier run, and whether they have settled.
    pub restart: Restart,
}

/// What a test sees of sends an earlier run left pending.
#[derive(Clone, Default)]
pub(crate) struct Restart {
    /// Traders whose send the gate holds, as a live gate would from the store.
    pub holds: std::sync::Arc<std::sync::Mutex<Vec<Pubkey>>>,
    pub settled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Fake {
    pub(crate) fn new(fills: bool) -> Self {
        Self {
            info: RefCell::new(TraderInfo {
                trader: trader(),
                signer: Pubkey::new_from_array([7; 32]),
                fee_payer: Pubkey::new_from_array([8; 32]),
                subaccount_index: 0,
                positions: BTreeMap::from([("SOL".to_string(), 482)]),
                stops: BTreeMap::from([("SOL".to_string(), vec![(1, 5893)])]),
                take_profits: BTreeMap::new(),
                resting: BTreeMap::new(),
                entries: BTreeMap::new(),
                sequences: BTreeMap::new(),
                conditional_orders: true,
            }),
            fills,
            max_fill: None,
            sims: RefCell::default(),
            chain_after: None,
            sending: false,
            executes: RefCell::default(),
            placed: None,
            live: false,
            unreached: RefCell::default(),
            resolved: RefCell::default(),
            failing_reads: std::cell::Cell::new(0),
            restart: Restart::default(),
        }
    }
}

impl Shadow for Fake {
    fn is_live(&self, _: &Pubkey) -> bool {
        self.live
    }

    async fn resolved(&self, _: Pubkey, _: &str) -> Option<bool> {
        self.resolved.borrow_mut().take()
    }

    async fn release(&self, trader: Pubkey) -> bool {
        let held = self.restart.holds.lock().unwrap().contains(&trader);
        !held
            || self
                .restart
                .settled
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn execute(&self, who: &TraderInfo, tx: &Tx) -> SimResult {
        *self.executes.borrow_mut() += 1;
        if self.sending && matches!(tx, Tx::Close { .. }) {
            self.sims.borrow_mut().push(tx.clone());
            return SimResult {
                ok: true,
                live: Some(crate::live::Outcome {
                    signature: None,
                    status: Some(super::chain::SENDING.into()),
                    refused: None,
                    error: None,
                    retry: false,
                }),
                ..SimResult::default()
            };
        }
        if !self.unreached.borrow().is_empty() {
            self.sims.borrow_mut().push(tx.clone());
            let why = self.unreached.borrow_mut().remove(0);
            return SimResult {
                ok: false,
                error: Some(format!("Live: not sent: {why}")),
                live: Some(crate::live::Outcome::unreached(why)),
                ..SimResult::default()
            };
        }
        if let (Some(out), false) = (&self.placed, matches!(tx, Tx::Close { .. })) {
            self.sims.borrow_mut().push(tx.clone());
            let sending = out.status.as_deref() == Some(super::chain::SENDING);
            return SimResult {
                ok: sending || out.landed(),
                error: out.refused.as_ref().map(|r| format!("Live: not sent: {r}")),
                live: Some(out.clone()),
                ..SimResult::default()
            };
        }
        self.simulate(who, tx).await
    }

    async fn trader(&self, t: Pubkey) -> anyhow::Result<TraderInfo> {
        if self.failing_reads.get() > 0 {
            self.failing_reads.set(self.failing_reads.get() - 1);
            anyhow::bail!("rpc down");
        }
        let info = self.info.borrow();
        anyhow::ensure!(t == info.trader, "no account {t}");
        Ok(info.clone())
    }

    async fn simulate(&self, _: &TraderInfo, tx: &Tx) -> SimResult {
        self.sims.borrow_mut().push(tx.clone());
        if let (
            Tx::Close {
                base_lots, mark, ..
            },
            Some(after),
        ) = (tx, self.chain_after)
        {
            self.info
                .borrow_mut()
                .positions
                .insert(tx.symbol().into(), after);
            return SimResult {
                ok: true,
                units: Some(60_000),
                fill: Some(FillLots {
                    base_lots: *base_lots,
                    quote_lots: base_lots * mark * 100,
                    phoenix_fee: 0,
                    builder_fee: 0,
                }),
                live: Some(crate::live::Outcome {
                    signature: Some("5ig".into()),
                    status: Some("confirmed".into()),
                    refused: None,
                    error: None,
                    retry: false,
                }),
                ..SimResult::default()
            };
        }
        match tx {
            Tx::PlaceBracket { stop, .. } => SimResult {
                ok: true,
                units: Some(52_860),
                stop_after: Some(*stop),
                ..SimResult::default()
            },
            Tx::PlaceStop { trigger, .. } => SimResult {
                ok: true,
                units: Some(52_235),
                stop_after: Some(*trigger),
                ..SimResult::default()
            },
            Tx::Close {
                base_lots, mark, ..
            } if self.fills => SimResult {
                ok: true,
                units: Some(60_000),
                fill: Some(FillLots {
                    base_lots: self.max_fill.map_or(*base_lots, |m| m.min(*base_lots)),
                    // SOL: a base lot is 0.01 SOL, a tick 0.01 USDC, a quote lot 1e-6 USDC.
                    quote_lots: self.max_fill.map_or(*base_lots, |m| m.min(*base_lots))
                        * mark
                        * 100,
                    phoenix_fee: 0,
                    builder_fee: 0,
                }),
                ..SimResult::default()
            },
            Tx::PlaceTakeProfits { legs, .. } if self.fills => SimResult {
                ok: true,
                units: Some(40_000 * legs.len() as u64),
                ..SimResult::default()
            },
            Tx::Cancel { .. } => SimResult {
                ok: true,
                units: Some(20_000),
                ..SimResult::default()
            },
            Tx::PlaceTakeProfits { .. } => SimResult {
                ok: false,
                error: Some("FAILED at instruction 0 (fake refusal)".into()),
                ..SimResult::default()
            },
            Tx::Close { .. } => SimResult {
                ok: false,
                units: Some(40_000),
                error: Some("FAILED at instruction 1 TraderCapabilityDenied".into()),
                ..SimResult::default()
            },
        }
    }
}

pub(crate) type Feed = (Vec<String>, tokio::sync::mpsc::Sender<MarkTick>);

/// Hands the runtime's tick sender back to the test, which plays the live feed.
pub(crate) struct TestMarks(pub std::sync::mpsc::Sender<Feed>);

impl MarkSource for TestMarks {
    fn subscribe(
        &mut self,
        symbols: &[String],
        out: tokio::sync::mpsc::Sender<MarkTick>,
    ) -> anyhow::Result<()> {
        self.0.send((symbols.to_vec(), out))?;
        Ok(())
    }

    async fn latest(&mut self, _: &[String]) -> BTreeMap<String, f64> {
        BTreeMap::new()
    }
}

pub(crate) fn spawn_runtime() -> (Runtime, std::sync::mpsc::Receiver<Feed>) {
    spawn_runtime_with(true)
}

/// A runtime on the fake shadow whose closes fill, or fail, by `fills`.
pub(crate) fn spawn_runtime_with(fills: bool) -> (Runtime, std::sync::mpsc::Receiver<Feed>) {
    let (feeds, subscribed) = std::sync::mpsc::channel();
    let demo = DemoConfig {
        tape: std::sync::Arc::new(tape()),
        trader: trader(),
    };
    let rt = Runtime::spawn(
        move || Ok((Fake::new(fills), TestMarks(feeds))),
        metadata(),
        demo,
    )
    .unwrap();
    (rt, subscribed)
}

/// A runtime whose trader is live and whose every placement gets `placed`.
pub(crate) fn spawn_live_runtime(
    placed: crate::live::Outcome,
) -> (Runtime, std::sync::mpsc::Receiver<Feed>) {
    let (feeds, subscribed) = std::sync::mpsc::channel();
    let demo = DemoConfig {
        tape: std::sync::Arc::new(tape()),
        trader: trader(),
    };
    let rt = Runtime::spawn(
        move || {
            Ok((
                Fake {
                    placed: Some(placed),
                    live: true,
                    ..Fake::new(true)
                },
                TestMarks(feeds),
            ))
        },
        metadata(),
        demo,
    )
    .unwrap();
    (rt, subscribed)
}

/// A runtime on the fake shadow (closes fill) that resumes from and keeps to `store`.
pub(crate) fn spawn_stored(
    store: std::sync::Arc<crate::persist::Store>,
    restart: Restart,
) -> (Runtime, std::sync::mpsc::Receiver<Feed>) {
    let (feeds, subscribed) = std::sync::mpsc::channel();
    let demo = DemoConfig {
        tape: std::sync::Arc::new(tape()),
        trader: trader(),
    };
    let rt = Runtime::spawn_stored(
        move || {
            let mut fake = Fake::new(true);
            fake.restart = restart;
            Ok((fake, TestMarks(feeds)))
        },
        metadata(),
        demo,
        Some(store),
    )
    .unwrap();
    (rt, subscribed)
}
