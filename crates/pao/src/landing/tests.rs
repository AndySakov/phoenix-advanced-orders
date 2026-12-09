use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use solana_instruction::{AccountMeta, Instruction};
use solana_message::Message;

use super::*;

const PAYER: Pubkey = Pubkey::new_from_array([1; 32]);
const WRITABLE: Pubkey = Pubkey::new_from_array([2; 32]);
const READONLY: Pubkey = Pubkey::new_from_array([3; 32]);
const PROGRAM: Pubkey = Pubkey::new_from_array([4; 32]);
const H1: Hash = Hash::new_from_array([11; 32]);
const H2: Hash = Hash::new_from_array([12; 32]);
const H3: Hash = Hash::new_from_array([13; 32]);

fn fast() -> Timing {
    Timing {
        poll: Duration::from_millis(1),
        attempt_deadline: Duration::from_millis(300),
    }
}

fn tx_with(blockhash: Hash, compute: Vec<Instruction>) -> VersionedTransaction {
    let mut ixs = compute;
    ixs.push(Instruction::new_with_bytes(
        PROGRAM,
        &[9],
        vec![
            AccountMeta::new(PAYER, true),
            AccountMeta::new(WRITABLE, false),
            AccountMeta::new_readonly(READONLY, false),
        ],
    ));
    VersionedTransaction {
        signatures: vec![Signature::default()],
        message: VersionedMessage::Legacy(Message::new_with_blockhash(
            &ixs,
            Some(&PAYER),
            &blockhash,
        )),
    }
}

fn build(blockhash: Hash) -> VersionedTransaction {
    tx_with(
        blockhash,
        vec![ComputeBudgetInstruction::set_compute_unit_limit(200_000)],
    )
}

fn status(slot: u64, confirmation: Confirmation) -> SigStatus {
    SigStatus {
        slot,
        confirmation,
        err: None,
    }
}

/// What one send does: the RPC's answer, then what each status poll returns (the last one
/// repeats), and what a ledger search returns (by default the same as the current poll).
#[derive(Clone)]
struct Plan {
    send: Result<(), SendError>,
    polls: Vec<Option<SigStatus>>,
    history: Option<Option<SigStatus>>,
}

impl Plan {
    fn lands_after(polls: usize, s: SigStatus) -> Self {
        let mut v = vec![None; polls];
        v.push(Some(s));
        Self {
            send: Ok(()),
            polls: v,
            history: None,
        }
    }

    fn dropped() -> Self {
        Self {
            send: Ok(()),
            polls: vec![None],
            history: None,
        }
    }

    fn send(mut self, r: Result<(), SendError>) -> Self {
        self.send = r;
        self
    }

    fn history(mut self, s: Option<SigStatus>) -> Self {
        self.history = Some(s);
        self
    }
}

struct Fake {
    fees: Vec<u64>,
    hashes: VecDeque<(Hash, u64)>,
    /// Finalized height: starts at `height`, grows by `step` per `block_height` call.
    height: u64,
    step: u64,
    plans: VecDeque<Plan>,
    /// Status polls that fail before any succeeds.
    failing_polls: usize,
    live: HashMap<Signature, (Plan, usize)>,
    log: Vec<String>,
    sent: Vec<Vec<u8>>,
    fee_queries: Vec<Vec<Pubkey>>,
}

struct FakeRpc(Mutex<Fake>);

impl FakeRpc {
    fn new(hashes: &[(Hash, u64)], plans: Vec<Plan>) -> Self {
        Self(Mutex::new(Fake {
            fees: vec![],
            hashes: hashes.iter().copied().collect(),
            height: 100,
            step: 0,
            plans: plans.into(),
            failing_polls: 0,
            live: HashMap::new(),
            log: vec![],
            sent: vec![],
            fee_queries: vec![],
        }))
    }

    fn with(self, f: impl FnOnce(&mut Fake)) -> Self {
        f(&mut self.0.lock().unwrap());
        self
    }

    fn sent(&self) -> Vec<Vec<u8>> {
        self.0.lock().unwrap().sent.clone()
    }

    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().log.clone()
    }
}

fn short(s: &Signature) -> String {
    s.to_string()[..6].to_string()
}

impl LandingRpc for FakeRpc {
    async fn recent_fees(&self, accounts: &[Pubkey]) -> anyhow::Result<Vec<u64>> {
        let mut f = self.0.lock().unwrap();
        f.fee_queries.push(accounts.to_vec());
        Ok(f.fees.clone())
    }

    async fn latest_blockhash(&self) -> anyhow::Result<(Hash, u64)> {
        let mut f = self.0.lock().unwrap();
        let h = f.hashes.pop_front().expect("unexpected getLatestBlockhash");
        f.log.push(format!("blockhash {}", h.1));
        Ok(h)
    }

    async fn block_height(&self) -> anyhow::Result<u64> {
        let mut f = self.0.lock().unwrap();
        let h = f.height;
        f.height += f.step;
        Ok(h)
    }

    async fn signature_status(
        &self,
        signature: &Signature,
        history: bool,
    ) -> anyhow::Result<Option<SigStatus>> {
        let mut f = self.0.lock().unwrap();
        if history {
            f.log.push(format!("history {}", short(signature)));
        }
        if f.failing_polls > 0 {
            f.failing_polls -= 1;
            anyhow::bail!("rpc down");
        }
        let Some((plan, polls)) = f.live.get_mut(signature) else {
            return Ok(None);
        };
        let current = plan.polls[(*polls).min(plan.polls.len() - 1)].clone();
        if history {
            return Ok(plan.history.clone().unwrap_or(current));
        }
        *polls += 1;
        Ok(current)
    }

    async fn send(&self, tx: &[u8]) -> Result<(), SendError> {
        let mut f = self.0.lock().unwrap();
        let signature = Signature::from(<[u8; 64]>::try_from(&tx[1..65]).unwrap());
        f.log.push(format!("send {}", short(&signature)));
        f.sent.push(tx.to_vec());
        let plan = f.plans.pop_front().expect("unexpected send");
        let send = plan.send.clone();
        if !matches!(send, Err(SendError::Rejected(_))) {
            f.live.insert(signature, (plan, 0));
        }
        send
    }
}

/// Signs by filling every signature with a hash of the message, so a new blockhash gives a new
/// signature, as with a real key.
#[derive(Default)]
struct FakeSigner {
    tamper: bool,
    signed: Mutex<Vec<VersionedTransaction>>,
}

impl LiveSigner for FakeSigner {
    fn sign(
        &self,
        mut tx: VersionedTransaction,
    ) -> BoxFuture<'_, anyhow::Result<VersionedTransaction>> {
        Box::pin(async move {
            let h: [u8; 32] = {
                use sha2::Digest as _;
                sha2::Sha256::digest(tx.message.serialize()).into()
            };
            let mut sig = [0u8; 64];
            sig[..32].copy_from_slice(&h);
            sig[32..].copy_from_slice(&h);
            for s in &mut tx.signatures {
                *s = Signature::from(sig);
            }
            if self.tamper {
                tx.message.set_recent_blockhash(H3);
            }
            self.signed.lock().unwrap().push(tx.clone());
            Ok(tx)
        })
    }
}

impl FakeSigner {
    fn signed(&self) -> Vec<VersionedTransaction> {
        self.signed.lock().unwrap().clone()
    }
}

fn sig_of(tx: &VersionedTransaction) -> String {
    tx.signatures[0].to_string()
}

fn price_of(tx: &VersionedTransaction) -> Vec<u64> {
    let cb = compute_budget_index(&tx.message).unwrap();
    tx.message
        .instructions()
        .iter()
        .filter(|ix| ix.program_id_index == cb && ix.data[0] == SET_COMPUTE_UNIT_PRICE)
        .map(|ix| u64::from_le_bytes(ix.data[1..9].try_into().unwrap()))
        .collect()
}

fn land_error(r: anyhow::Result<Landed>) -> LandError {
    r.unwrap_err().downcast::<LandError>().unwrap()
}

#[tokio::test]
async fn confirmed_after_polling_sends_once() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(3, status(42, Confirmation::Confirmed))],
    );
    let signer = FakeSigner::default();
    let landed = land_with(&rpc, &signer, build, fast()).await.unwrap();
    let signed = signer.signed();
    assert_eq!(
        landed,
        Landed {
            signature: sig_of(&signed[0]),
            slot: 42,
            status: Status::Confirmed,
        }
    );
    assert_eq!(rpc.sent(), vec![wire(&signed[0])]);
    assert_eq!(*signed[0].message.recent_blockhash(), H1);
}

#[tokio::test]
async fn processed_is_not_landed_yet() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan {
            send: Ok(()),
            polls: vec![
                Some(status(41, Confirmation::Processed)),
                Some(status(41, Confirmation::Processed)),
                Some(status(41, Confirmation::Finalized)),
            ],
            history: None,
        }],
    );
    let landed = land_with(&rpc, &FakeSigner::default(), build, fast())
        .await
        .unwrap();
    assert_eq!((landed.slot, landed.status), (41, Status::Finalized));
}

#[tokio::test]
async fn landed_with_an_error_is_failed_and_not_retried() {
    let failed = SigStatus {
        slot: 43,
        confirmation: Confirmation::Confirmed,
        err: Some("{\"InstructionError\":[1,{\"Custom\":6001}]}".into()),
    };
    let rpc = FakeRpc::new(&[(H1, 150), (H2, 300)], vec![Plan::lands_after(0, failed)]);
    let landed = land_with(&rpc, &FakeSigner::default(), build, fast())
        .await
        .unwrap();
    assert_eq!((landed.slot, landed.status), (43, Status::Failed));
    assert_eq!(rpc.sent().len(), 1);
}

#[tokio::test]
async fn fee_is_the_75th_percentile_of_fees_on_the_writable_accounts() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(0, status(1, Confirmation::Confirmed))],
    )
    .with(|f| {
        f.fees = vec![
            100_000, 0, 50_000, 30_000, 20_000, 10_000, 90_000, 80_000, 70_000, 60_000, 40_000,
        ]
    });
    let signer = FakeSigner::default();
    land_with(&rpc, &signer, build, fast()).await.unwrap();
    assert_eq!(price_of(&signer.signed()[0]), vec![80_000]);
    assert_eq!(
        rpc.0.lock().unwrap().fee_queries,
        vec![vec![PAYER, WRITABLE]]
    );
}

#[test]
fn fee_never_goes_under_the_floor() {
    assert_eq!(pick_price(&[]), 10_000);
    assert_eq!(pick_price(&[0; 150]), 10_000);
    assert_eq!(pick_price(&[0, 0, 0, 9_999]), 10_000);
    assert_eq!(pick_price(&[0, 0, 0, 10_001]), 10_000);
    assert_eq!(pick_price(&[0, 0, 10_001, 10_001]), 10_001);
}

#[tokio::test]
async fn an_idle_market_still_pays_the_floor() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(0, status(1, Confirmation::Confirmed))],
    )
    .with(|f| f.fees = vec![0; 150]);
    let signer = FakeSigner::default();
    land_with(&rpc, &signer, build, fast()).await.unwrap();
    // 10_000 micro-lamports per CU * 200_000 CU = 2_000 lamports.
    assert_eq!(price_of(&signer.signed()[0]), vec![10_000]);
}

#[test]
fn the_cap_wins_over_the_floor() {
    assert_eq!(cap_price(pick_price(&[]), 100_000_000), 5_000);
}

#[tokio::test]
async fn the_signer_gets_the_exact_transaction_that_is_sent() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(0, status(1, Confirmation::Confirmed))],
    )
    .with(|f| f.fees = vec![25_000]);
    let seen = Mutex::new(Vec::new());
    let signer = Seeing(&seen, FakeSigner::default());
    land_with(&rpc, &signer, build, fast()).await.unwrap();
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen.len(), 1);
    let sent = from_wire(&rpc.sent()[0]).unwrap();
    assert_eq!(seen[0].message, sent.message);
    assert_eq!(*seen[0].message.recent_blockhash(), H1);
    assert_eq!(price_of(&seen[0]), vec![25_000]);
    assert_eq!(compute_limit(&seen[0].message), 200_000);
}

#[tokio::test]
async fn a_signer_that_refuses_ends_landing_with_nothing_sent() {
    let rpc = FakeRpc::new(&[(H1, 150), (H2, 300)], vec![]);
    let err = land_with(&rpc, &Refusing, build, fast()).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "simulation of the final transaction failed"
    );
    assert!(err.downcast_ref::<LandError>().is_none());
    assert!(rpc.sent().is_empty());
    assert_eq!(rpc.log(), vec!["blockhash 150".to_string()]);
}

/// Records what it is asked to sign, then signs like [`FakeSigner`].
struct Seeing<'a>(&'a Mutex<Vec<VersionedTransaction>>, FakeSigner);

impl LiveSigner for Seeing<'_> {
    fn sign(
        &self,
        tx: VersionedTransaction,
    ) -> BoxFuture<'_, anyhow::Result<VersionedTransaction>> {
        self.0.lock().unwrap().push(tx.clone());
        self.1.sign(tx)
    }
}

/// Refuses as a signer does when its simulation of the final transaction fails.
struct Refusing;

impl LiveSigner for Refusing {
    fn sign(&self, _: VersionedTransaction) -> BoxFuture<'_, anyhow::Result<VersionedTransaction>> {
        Box::pin(async { anyhow::bail!("simulation of the final transaction failed") })
    }
}

#[tokio::test]
async fn fee_is_capped_at_half_a_milli_sol_for_the_compute_limit() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(0, status(1, Confirmation::Confirmed))],
    )
    .with(|f| f.fees = vec![10_000_000]);
    let signer = FakeSigner::default();
    land_with(&rpc, &signer, build, fast()).await.unwrap();
    // 2_500_000 micro-lamports per CU * 200_000 CU = 500_000 lamports = 0.0005 SOL.
    assert_eq!(price_of(&signer.signed()[0]), vec![2_500_000]);
}

#[test]
fn cap_assumes_the_maximum_compute_limit_when_none_is_set() {
    let tx = tx_with(
        H1,
        vec![ComputeBudgetInstruction::set_compute_unit_price(1)],
    );
    assert_eq!(compute_limit(&tx.message), 1_400_000);
    assert_eq!(cap_price(u64::MAX, compute_limit(&tx.message)), 357_142);
    assert_eq!(cap_price(7, 200_000), 7);
}

#[test]
fn an_existing_price_is_replaced_not_duplicated() {
    let mut tx = tx_with(
        H1,
        vec![
            ComputeBudgetInstruction::set_compute_unit_limit(200_000),
            ComputeBudgetInstruction::set_compute_unit_price(999),
        ],
    );
    let keys = tx.message.static_account_keys().to_vec();
    set_priority_fee(&mut tx, 5).unwrap();
    assert_eq!(price_of(&tx), vec![5]);
    assert_eq!(tx.message.static_account_keys(), keys.as_slice());
    assert_eq!(tx.message.instructions().len(), 3);
}

#[tokio::test]
async fn a_transaction_without_compute_budget_is_refused_before_signing() {
    let rpc = FakeRpc::new(&[(H1, 150)], vec![]);
    let signer = FakeSigner::default();
    let err = land_with(&rpc, &signer, |h| tx_with(h, vec![]), fast())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "the transaction has no ComputeBudget instruction"
    );
    assert!(signer.signed().is_empty());
    assert!(rpc.sent().is_empty());
}

#[tokio::test]
async fn a_build_that_ignores_the_blockhash_is_refused() {
    let rpc = FakeRpc::new(&[(H1, 150)], vec![]);
    let err = land_with(&rpc, &FakeSigner::default(), |_| build(H3), fast())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "the transaction doesn't use the blockhash it was built with"
    );
    assert!(rpc.sent().is_empty());
}

#[tokio::test]
async fn a_signer_that_changes_the_message_is_refused() {
    let rpc = FakeRpc::new(&[(H1, 150)], vec![]);
    let signer = FakeSigner {
        tamper: true,
        ..Default::default()
    };
    let err = land_with(&rpc, &signer, build, fast()).await.unwrap_err();
    assert_eq!(err.to_string(), "the signer changed the message");
    assert!(rpc.sent().is_empty());
}

#[tokio::test]
async fn expiry_retries_once_with_a_new_blockhash_after_checking_the_ledger() {
    let rpc = FakeRpc::new(
        &[(H1, 102), (H2, 300)],
        vec![
            Plan::dropped(),
            Plan::lands_after(1, status(77, Confirmation::Confirmed)),
        ],
    )
    .with(|f| f.step = 1);
    let signer = FakeSigner::default();
    let landed = land_with(&rpc, &signer, build, fast()).await.unwrap();
    let signed = signer.signed();
    assert_eq!(
        signed
            .iter()
            .map(|t| *t.message.recent_blockhash())
            .collect::<Vec<_>>(),
        vec![H1, H2]
    );
    assert_eq!(landed.signature, sig_of(&signed[1]));
    assert_eq!(landed.slot, 77);
    let (a, b) = (
        short(&signed[0].signatures[0]),
        short(&signed[1].signatures[0]),
    );
    assert_ne!(a, b);
    assert_eq!(
        rpc.log(),
        vec![
            "blockhash 102".to_string(),
            format!("send {a}"),
            format!("history {a}"),
            "blockhash 300".to_string(),
            format!("send {b}"),
        ]
    );
}

#[tokio::test]
async fn expiring_twice_gives_up_after_two_sends() {
    let rpc = FakeRpc::new(
        &[(H1, 99), (H2, 99), (H3, 99)],
        vec![Plan::dropped(), Plan::dropped()],
    );
    let signer = FakeSigner::default();
    let err = land_error(land_with(&rpc, &signer, build, fast()).await);
    let signed = signer.signed();
    assert_eq!(
        err,
        LandError::Expired {
            signatures: vec![sig_of(&signed[0]), sig_of(&signed[1])],
        }
    );
    assert_eq!(rpc.sent().len(), 2);
}

#[tokio::test]
async fn a_send_with_no_answer_is_never_resent_when_it_lands() {
    let rpc = FakeRpc::new(
        &[(H1, 150), (H2, 300)],
        vec![
            Plan::lands_after(2, status(50, Confirmation::Confirmed))
                .send(Err(SendError::Unknown("timed out".into()))),
        ],
    );
    let landed = land_with(&rpc, &FakeSigner::default(), build, fast())
        .await
        .unwrap();
    assert_eq!(landed.slot, 50);
    assert_eq!(rpc.sent().len(), 1);
}

#[tokio::test]
async fn found_only_in_the_ledger_after_expiry_counts_as_landed() {
    let rpc = FakeRpc::new(
        &[(H1, 99), (H2, 300)],
        vec![
            Plan::dropped()
                .send(Err(SendError::Unknown("connection reset".into())))
                .history(Some(status(51, Confirmation::Finalized))),
        ],
    );
    let landed = land_with(&rpc, &FakeSigner::default(), build, fast())
        .await
        .unwrap();
    assert_eq!((landed.slot, landed.status), (51, Status::Finalized));
    assert_eq!(rpc.sent().len(), 1);
}

#[tokio::test]
async fn processed_at_expiry_waits_and_ends_unknown_without_resending() {
    let rpc = FakeRpc::new(
        &[(H1, 99), (H2, 300)],
        vec![Plan {
            send: Ok(()),
            polls: vec![Some(status(60, Confirmation::Processed))],
            history: None,
        }],
    );
    let signer = FakeSigner::default();
    let err = land_error(land_with(&rpc, &signer, build, fast()).await);
    assert_eq!(
        err,
        LandError::Unknown {
            signature: sig_of(&signer.signed()[0]),
            last_valid_block_height: 99,
        }
    );
    assert_eq!(rpc.sent().len(), 1);
    assert_eq!(
        settle(&rpc, &sig_of(&signer.signed()[0]), 99)
            .await
            .unwrap(),
        Settled::Pending
    );
}

#[tokio::test]
async fn no_status_and_no_expiry_by_the_deadline_is_unknown() {
    let rpc = FakeRpc::new(&[(H1, 150), (H2, 300)], vec![Plan::dropped()]);
    let signer = FakeSigner::default();
    let started = tokio::time::Instant::now();
    let err = land_error(land_with(&rpc, &signer, build, fast()).await);
    assert!(started.elapsed() >= fast().attempt_deadline);
    let signature = sig_of(&signer.signed()[0]);
    assert_eq!(
        err,
        LandError::Unknown {
            signature: signature.clone(),
            last_valid_block_height: 150,
        }
    );
    assert_eq!(rpc.sent().len(), 1);
    assert!(!rpc.log().iter().any(|l| l.starts_with("history")));

    assert_eq!(
        settle(&rpc, &signature, 150).await.unwrap(),
        Settled::Pending
    );
    rpc.0.lock().unwrap().height = 151;
    assert_eq!(
        settle(&rpc, &signature, 150).await.unwrap(),
        Settled::Expired
    );
    assert_eq!(rpc.sent().len(), 1);
}

#[tokio::test]
async fn an_unknown_send_that_lands_later_settles_as_landed() {
    let rpc = FakeRpc::new(
        &[(H1, 150), (H2, 300)],
        vec![Plan {
            send: Ok(()),
            polls: vec![None],
            history: None,
        }],
    );
    let signer = FakeSigner::default();
    let err = land_error(land_with(&rpc, &signer, build, fast()).await);
    let LandError::Unknown {
        signature,
        last_valid_block_height: last_valid,
    } = err
    else {
        panic!("{err:?}")
    };
    let sig: Signature = signature.parse().unwrap();
    rpc.0.lock().unwrap().live.get_mut(&sig).unwrap().0.history =
        Some(Some(status(160, Confirmation::Finalized)));
    rpc.0.lock().unwrap().height = 151;
    assert_eq!(
        settle(&rpc, &signature, last_valid).await.unwrap(),
        Settled::Landed(Landed {
            signature: signature.clone(),
            slot: 160,
            status: Status::Finalized,
        })
    );
}

#[tokio::test]
async fn settle_never_calls_a_failed_lookup_expired() {
    let rpc = FakeRpc::new(&[], vec![]).with(|f| {
        f.height = 1_000;
        f.failing_polls = usize::MAX;
    });
    let sig = Signature::from([5; 64]).to_string();
    assert!(settle(&rpc, &sig, 10).await.is_err());
    assert!(settle(&rpc, "not a signature", 10).await.is_err());
}

#[tokio::test]
async fn failing_status_polls_are_tolerated() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(0, status(5, Confirmation::Confirmed))],
    )
    .with(|f| f.failing_polls = 3);
    let landed = land_with(&rpc, &FakeSigner::default(), build, fast())
        .await
        .unwrap();
    assert_eq!(landed.slot, 5);
}

#[tokio::test]
async fn a_status_lookup_failure_at_expiry_is_not_taken_as_dropped() {
    let rpc = FakeRpc::new(&[(H1, 99), (H2, 300)], vec![Plan::dropped()])
        .with(|f| f.failing_polls = usize::MAX);
    let err = land_error(land_with(&rpc, &FakeSigner::default(), build, fast()).await);
    assert!(matches!(err, LandError::Unknown { .. }));
    assert_eq!(rpc.sent().len(), 1);
}

#[tokio::test]
async fn a_refused_send_is_not_retried() {
    let rpc = FakeRpc::new(
        &[(H1, 150), (H2, 300)],
        vec![Plan::dropped().send(Err(SendError::Rejected(
            "Transaction simulation failed: custom program error: 0x1771".into(),
        )))],
    );
    let signer = FakeSigner::default();
    let err = land_error(land_with(&rpc, &signer, build, fast()).await);
    assert_eq!(
        err,
        LandError::Rejected {
            signature: sig_of(&signer.signed()[0]),
            message: "Transaction simulation failed: custom program error: 0x1771".into(),
        }
    );
    assert_eq!(rpc.sent().len(), 1);
}

#[tokio::test]
async fn blockhash_not_found_waits_for_expiry_then_retries() {
    let rpc = FakeRpc::new(
        &[(H1, 101), (H2, 300)],
        vec![
            Plan::dropped().send(Err(SendError::BlockhashNotFound(
                "Blockhash not found".into(),
            ))),
            Plan::lands_after(0, status(9, Confirmation::Confirmed)),
        ],
    )
    .with(|f| f.step = 1);
    let signer = FakeSigner::default();
    let landed = land_with(&rpc, &signer, build, fast()).await.unwrap();
    assert_eq!(landed.signature, sig_of(&signer.signed()[1]));
    let log = rpc.log();
    let history = log.iter().position(|l| l.starts_with("history")).unwrap();
    let second_send = log.iter().rposition(|l| l.starts_with("send")).unwrap();
    assert!(history < second_send);
    assert_eq!(rpc.sent().len(), 2);
}

#[test]
fn wire_is_shortvec_signatures_then_message() {
    let mut tx = build(H1);
    tx.signatures = vec![Signature::from([5; 64])];
    let bytes = wire(&tx);
    assert_eq!(bytes[0], 1);
    assert_eq!(&bytes[1..65], &[5; 64]);
    assert_eq!(&bytes[65..], tx.message.serialize().as_slice());
    let decoded = crate::register::decode(&bytes).unwrap();
    assert_eq!(decoded.blockhash, H1);
    assert_eq!(decoded.signers, vec![PAYER]);
}

#[test]
fn landed_serializes_as_the_ui_contract() {
    let l = Landed {
        signature: "abc".into(),
        slot: 7,
        status: Status::Finalized,
    };
    assert_eq!(
        serde_json::to_value(&l).unwrap(),
        json!({"signature": "abc", "slot": 7, "status": "finalized"})
    );
}

mod http {
    use std::sync::Arc;

    use axum::Json;
    use axum::extract::State;
    use axum::routing::post;

    use super::*;

    type Seen = Arc<Mutex<Vec<Value>>>;

    /// A JSON-RPC server that answers each method with a fixed `result` or `error`.
    async fn serve(answers: Vec<(&'static str, Value)>) -> (String, Seen) {
        let seen: Seen = Arc::default();
        let answers: Arc<HashMap<&'static str, Value>> = Arc::new(answers.into_iter().collect());
        let app = axum::Router::new()
            .route(
                "/",
                post(
                    |State((answers, seen)): State<(Arc<HashMap<&'static str, Value>>, Seen)>,
                     Json(req): Json<Value>| async move {
                        seen.lock().unwrap().push(req.clone());
                        let answer = answers[req["method"].as_str().unwrap()].clone();
                        let mut body = json!({"jsonrpc": "2.0", "id": 1});
                        body.as_object_mut()
                            .unwrap()
                            .extend(answer.as_object().unwrap().clone());
                        Json(body)
                    },
                ),
            )
            .with_state((answers, seen.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    #[tokio::test]
    async fn reads_parse_the_rpc_shapes() {
        let hash = H2.to_string();
        let (url, seen) = serve(vec![
            (
                "getRecentPrioritizationFees",
                json!({"result": [{"slot": 1, "prioritizationFee": 0}, {"slot": 2, "prioritizationFee": 1500}]}),
            ),
            (
                "getLatestBlockhash",
                json!({"result": {"context": {"slot": 9}, "value": {"blockhash": hash, "lastValidBlockHeight": 3090}}}),
            ),
            ("getBlockHeight", json!({"result": 2950})),
            (
                "getSignatureStatuses",
                json!({"result": {"context": {"slot": 9}, "value": [{"slot": 8, "confirmations": 3, "err": {"InstructionError": [0, "Custom"]}, "confirmationStatus": "confirmed"}]}}),
            ),
        ])
        .await;
        let rpc = Rpc::new(url);
        assert_eq!(rpc.recent_fees(&[WRITABLE]).await.unwrap(), vec![0, 1500]);
        assert_eq!(rpc.latest_blockhash().await.unwrap(), (H2, 3090));
        assert_eq!(rpc.block_height().await.unwrap(), 2950);
        let sig = Signature::from([5; 64]);
        assert_eq!(
            rpc.signature_status(&sig, true).await.unwrap(),
            Some(SigStatus {
                slot: 8,
                confirmation: Confirmation::Confirmed,
                err: Some("{\"InstructionError\":[0,\"Custom\"]}".into()),
            })
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0]["params"], json!([[WRITABLE.to_string()]]));
        assert_eq!(seen[2]["params"], json!([{"commitment": "finalized"}]));
        assert_eq!(
            seen[3]["params"],
            json!([[sig.to_string()], {"searchTransactionHistory": true}])
        );
    }

    #[tokio::test]
    async fn an_unknown_signature_is_none() {
        let (url, _) = serve(vec![(
            "getSignatureStatuses",
            json!({"result": {"context": {"slot": 9}, "value": [null]}}),
        )])
        .await;
        let status = Rpc::new(url)
            .signature_status(&Signature::from([5; 64]), false)
            .await
            .unwrap();
        assert_eq!(status, None);
    }

    #[tokio::test]
    async fn send_raw_sends_base64_and_classifies_answers() {
        let (ok, seen) = serve(vec![("sendTransaction", json!({"result": "5sig"}))]).await;
        assert_eq!(send_raw(&ok, &[1, 2, 3]).await, Ok(()));
        assert_eq!(
            seen.lock().unwrap()[0]["params"],
            json!(["AQID", {"encoding": "base64", "preflightCommitment": "confirmed"}])
        );

        let (refused, _) = serve(vec![(
            "sendTransaction",
            json!({"error": {"code": -32002, "message": "Transaction simulation failed: Error processing Instruction 1"}}),
        )])
        .await;
        assert!(matches!(
            send_raw(&refused, &[1]).await,
            Err(SendError::Rejected(m)) if m.contains("-32002")
        ));

        let (stale, _) = serve(vec![(
            "sendTransaction",
            json!({"error": {"code": -32002, "message": "Transaction simulation failed: Blockhash not found"}}),
        )])
        .await;
        assert!(matches!(
            send_raw(&stale, &[1]).await,
            Err(SendError::BlockhashNotFound(_))
        ));

        // Nothing listens: the request was never written.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/", l.local_addr().unwrap())
        };
        assert!(matches!(
            send_raw(&closed, &[1]).await,
            Err(SendError::Rejected(m)) if m.starts_with("couldn't connect")
        ));
    }

    /// A read before the send that the node couldn't serve (behind, overloaded, 5xx) is the
    /// network's failure, so the send may go again later; a bad call is not.
    #[tokio::test]
    async fn a_read_the_node_could_not_serve_is_the_networks_fault() {
        let (url, _) = serve(vec![(
            "getLatestBlockhash",
            json!({"error": {"code": -32005, "message": "Node is behind by 120 slots"}}),
        )])
        .await;
        let e = Rpc::new(url).latest_blockhash().await.unwrap_err();
        assert!(crate::rpc::transient(&e), "{e:#}");
        let (url, _) = serve(vec![(
            "getLatestBlockhash",
            json!({"error": {"code": -32602, "message": "Invalid params"}}),
        )])
        .await;
        let e = Rpc::new(url).latest_blockhash().await.unwrap_err();
        assert!(!crate::rpc::transient(&e), "{e:#}");
        let cut = crate::rpc::tests::cut_off(
            r#"{"jsonrpc":"2.0","id":1,"result":{"value":{"blockhash":"x"}}}"#,
        )
        .await;
        let e = Rpc::new(cut).latest_blockhash().await.unwrap_err();
        assert!(crate::rpc::transient(&e), "{e:#}");
    }

    /// Only the preflight's refusals prove the RPC didn't forward: any other error may come
    /// after forwarding, so landing settles it by signature status instead of sending again.
    #[tokio::test]
    async fn an_error_that_may_follow_forwarding_is_unknown() {
        for error in [
            json!({"code": -32005, "message": "Node is unhealthy"}),
            json!({"code": -32000, "message": "upstream timeout"}),
            json!({"code": 429, "message": "Too many requests"}),
            json!({"message": "proxy error"}),
        ] {
            let (url, _) = serve(vec![("sendTransaction", json!({ "error": error }))]).await;
            assert!(
                matches!(send_raw(&url, &[1]).await, Err(SendError::Unknown(_))),
                "{error}"
            );
        }
        assert!(matches!(
            classify(
                &json!({"code": -32003, "message": "Transaction signature verification failure"})
            ),
            SendError::Rejected(_)
        ));
    }

    #[tokio::test]
    async fn the_landing_client_refuses_send_transaction_through_call() {
        let rpc = Rpc::new("http://127.0.0.1:9/");
        let err = rpc.call("sendTransaction", json!([])).await.unwrap_err();
        assert_eq!(err.to_string(), "sends go through send_raw");
    }
}

#[test]
fn landing_with_the_http_client_can_be_spawned() {
    fn spawnable<T: Send + 'static>(_: impl FnOnce() -> T) {}
    spawnable(|| async {
        let signer = FakeSigner::default();
        land(&Rpc::new("http://127.0.0.1:9/"), &signer, build).await
    });
}

#[test]
fn from_wire_reads_back_what_live_mode_builds() {
    let unsigned = crate::executor::unsigned_transaction(
        &[Instruction::new_with_bytes(
            PROGRAM,
            &[9],
            vec![AccountMeta::new(PAYER, true)],
        )],
        PAYER,
    );
    let tx = from_wire(&unsigned).unwrap();
    assert_eq!(tx.signatures, vec![Signature::default()]);
    assert_eq!(wire(&tx), unsigned);
    let mut signed = tx.clone();
    signed.signatures = vec![Signature::from([5; 64])];
    assert_eq!(from_wire(&wire(&signed)).unwrap(), signed);
    assert!(from_wire(&unsigned[..unsigned.len() - 1]).is_err());
    let mut trailing = unsigned.clone();
    trailing.push(0);
    assert!(from_wire(&trailing).is_err());
}

/// Read-only calls against a real RPC (`RPC`, or public mainnet). Sends nothing. Run with
/// `PAO_MAINNET_SMOKE=1 cargo test -p pao --lib landing::tests::mainnet_smoke -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "reads mainnet; set PAO_MAINNET_SMOKE=1"]
async fn mainnet_smoke() {
    if std::env::var("PAO_MAINNET_SMOKE").as_deref() != Ok("1") {
        eprintln!("PAO_MAINNET_SMOKE is not 1: skipped");
        return;
    }
    crate::init_tls();
    let rpc = Rpc::from_env();

    let (blockhash, last_valid) = rpc.latest_blockhash().await.unwrap();
    let height = rpc.block_height().await.unwrap();
    eprintln!("blockhash {blockhash}, valid to {last_valid}, finalized height {height}");
    assert_ne!(blockhash, Hash::default());
    assert!(last_valid > height && last_valid - height < 400);

    // Phoenix's global configuration: written by every Phoenix trade.
    let phoenix: Pubkey = "2zskx2iyCvb6Stg7RBZkt1f6MrF4dpYtMG3yMvKwqtUZ"
        .parse()
        .unwrap();
    let tx = build(blockhash);
    let fees = rpc.recent_fees(&[phoenix]).await.unwrap();
    let nonzero = fees.iter().filter(|f| **f > 0).count();
    eprintln!("{} slots of fees on Phoenix, {nonzero} nonzero", fees.len());
    assert!(!fees.is_empty());
    let price = cap_price(pick_price(&fees), compute_limit(&tx.message));
    eprintln!("price {price} micro-lamports/CU, for 200k CU");
    assert!(price * 200_000 <= MAX_PRIORITY_FEE_LAMPORTS * 1_000_000);

    let recent = rpc
        .call(
            "getSignaturesForAddress",
            json!([COMPUTE_BUDGET.to_string(), {"limit": 1, "commitment": "finalized"}]),
        )
        .await
        .unwrap();
    let signature: Signature = recent[0]["signature"].as_str().unwrap().parse().unwrap();
    let s = rpc
        .signature_status(&signature, true)
        .await
        .unwrap()
        .unwrap();
    eprintln!("{signature}: {s:?}");
    assert_ne!(s.confirmation, Confirmation::Processed);
    assert!(s.slot > 0);
    let landed = landed(&signature, &s).unwrap();
    assert_eq!(landed.signature, signature.to_string());

    let never = Signature::from([7; 64]);
    assert_eq!(rpc.signature_status(&never, false).await.unwrap(), None);
    assert_eq!(rpc.signature_status(&never, true).await.unwrap(), None);

    assert!(matches!(
        settle(&rpc, &signature.to_string(), last_valid)
            .await
            .unwrap(),
        Settled::Landed(_)
    ));
    let never = never.to_string();
    assert_eq!(
        settle(&rpc, &never, height - 1).await.unwrap(),
        Settled::Expired
    );
    assert_eq!(
        settle(&rpc, &never, last_valid).await.unwrap(),
        Settled::Pending
    );
}

#[tokio::test]
async fn each_signature_is_recorded_before_it_is_sent() {
    let rpc = FakeRpc::new(
        &[(H1, 150)],
        vec![Plan::lands_after(1, status(42, Confirmation::Confirmed))],
    );
    let signer = FakeSigner::default();
    let recorded = Mutex::new(Vec::new());
    let record = |sig: &str, last_valid: u64| {
        recorded
            .lock()
            .unwrap()
            .push((sig.to_string(), last_valid, rpc.sent().len()));
        Ok(())
    };
    land_inner(&rpc, &signer, build, fast(), &record)
        .await
        .unwrap();
    let signed = signer.signed();
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![(sig_of(&signed[0]), 150, 0)]
    );
}

#[tokio::test]
async fn a_signature_that_cant_be_recorded_is_not_sent() {
    let rpc = FakeRpc::new(&[(H1, 150)], vec![]);
    let refuse = |_: &str, _: u64| anyhow::bail!("disk full");
    let err = land_inner(&rpc, &FakeSigner::default(), build, fast(), &refuse)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "disk full");
    assert_eq!(rpc.sent(), Vec::<Vec<u8>>::new());
}
