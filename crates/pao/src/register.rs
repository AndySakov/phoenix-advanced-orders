//! Registering a wallet as a Flight builder at 5 bps: the one transaction `pao register-page`
//! asks the wallet to sign, the check it must pass before the page offers to sign, and the
//! on-chain read afterwards. This module builds and simulates; the wallet signs and sends.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use phoenix_rise::ix::PhoenixIxError;
use phoenix_rise::ix::flight::{
    RegisterBuilderParams, create_register_builder_ix, get_flight_builder_state_address,
};
use phoenix_rise::ix::prelude::{
    RegisterTraderParams, create_register_trader_ix, get_trader_address,
};
use serde::Serialize;
use serde_json::{Value, json};
use solana_instruction::{AccountMeta, Instruction};
use solana_message::{Hash, Message};
use solana_pubkey::{Pubkey, pubkey};

use crate::rpc::SolanaRpc;

pub const FEE_BPS: u64 = 5;
pub const MAX_POSITIONS: u64 = 1;
/// The builder's trader account is at pda 0, sub 0: `Executor` names the builder there.
pub const PDA: u8 = 0;
/// `builder_state` is 216 bytes, `fee_bps` a u64 at 80.
const BUILDER_STATE_LEN: usize = 216;
const FEE_BPS_AT: usize = 80;

// The registration written out by hand, so `check` compares against something the SDK that
// builds the transaction didn't produce. Read from phoenix-rise 0.17.0 and mainnet.
pub const PHOENIX: Pubkey = pubkey!("EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih");
pub const FLIGHT: Pubkey = pubkey!("F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W");
pub const SYSTEM: Pubkey = pubkey!("11111111111111111111111111111111");
pub const COMPUTE_BUDGET: Pubkey = pubkey!("ComputeBudget111111111111111111111111111111");
/// Phantom's transaction-guard program: Phantom may add its assertion instructions.
pub const LIGHTHOUSE: Pubkey = pubkey!("L2TExMFKdjpN9kozasaurPirfHy9P8sbXoAN1qA3S95");
const PHOENIX_LOG_AUTHORITY: Pubkey = pubkey!("GdxfTLSsdSY37G6fZoYtdGDSfgFnbT2EmRpuePZxWShS");
const PHOENIX_GLOBAL_CONFIGURATION: Pubkey =
    pubkey!("2zskx2iyCvb6Stg7RBZkt1f6MrF4dpYtMG3yMvKwqtUZ");
const FLIGHT_GLOBAL_STATE: Pubkey = pubkey!("8nccjm9jfLCCLvwEsuWy9N6Afanv32FkCBSvryuZeQc5");
const REGISTER_TRADER: [u8; 8] = [0x4b, 0xf3, 0xe0, 0xa7, 0x01, 0x05, 0x33, 0x20];
const REGISTER_BUILDER: [u8; 8] = [0x6d, 0xc7, 0x6d, 0x24, 0x4f, 0xef, 0x68, 0xad];

/// `authority`'s trader account at pda 0, sub 0: seeds ["trader", authority, [pda, sub]].
pub fn pinned_trader_account(authority: Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"trader", authority.as_ref(), &[PDA, 0]], &PHOENIX).0
}

/// Seeds [Phoenix, authority, "builder_state"] against Flight.
pub fn pinned_builder_state(authority: Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[PHOENIX.as_ref(), authority.as_ref(), b"builder_state"],
        &FLIGHT,
    )
    .0
}

/// [`instructions`] account by account, from the constants above.
pub fn pinned_instructions(authority: Pubkey) -> Vec<Instruction> {
    let trader = pinned_trader_account(authority);
    let mut trader_data = REGISTER_TRADER.to_vec();
    trader_data.extend(u32::try_from(MAX_POSITIONS).expect("1").to_le_bytes());
    trader_data.extend(0u32.to_le_bytes()); // trader preference bits
    trader_data.extend([PDA, 0]);
    let mut builder_data = REGISTER_BUILDER.to_vec();
    builder_data.extend([PDA, 0]);
    builder_data.extend(FEE_BPS.to_le_bytes());
    vec![
        Instruction {
            program_id: PHOENIX,
            accounts: vec![
                AccountMeta::new_readonly(PHOENIX, false),
                AccountMeta::new_readonly(PHOENIX_LOG_AUTHORITY, false),
                AccountMeta::new_readonly(PHOENIX_GLOBAL_CONFIGURATION, false),
                AccountMeta::new(authority, true), // payer
                AccountMeta::new_readonly(authority, false), // trader
                AccountMeta::new(trader, false),
                AccountMeta::new_readonly(SYSTEM, false),
            ],
            data: trader_data,
        },
        Instruction {
            program_id: FLIGHT,
            accounts: vec![
                AccountMeta::new_readonly(FLIGHT_GLOBAL_STATE, false),
                AccountMeta::new_readonly(PHOENIX, false),
                AccountMeta::new(authority, true), // builder authority
                AccountMeta::new(trader, false),
                AccountMeta::new(pinned_builder_state(authority), false),
                AccountMeta::new_readonly(SYSTEM, false),
            ],
            data: builder_data,
        },
    ]
}

pub fn register_trader(
    payer: Pubkey,
    authority: Pubkey,
    max_positions: u64,
    pda: u8,
) -> Result<Instruction, PhoenixIxError> {
    let params = RegisterTraderParams::builder()
        .payer(payer)
        .trader(authority)
        .trader_account(get_trader_address(&authority, pda, 0))
        .max_positions(max_positions)
        .trader_pda_index(pda)
        .subaccount_index(0)
        .build()?;
    Ok(create_register_trader_ix(params)?.into())
}

pub fn register_builder(authority: Pubkey, pda: u8) -> Result<Instruction, PhoenixIxError> {
    let params = RegisterBuilderParams::builder()
        .trader_authority(authority)
        .trader_account(get_trader_address(&authority, pda, 0))
        .trader_pda_index(pda)
        .fee_bps(FEE_BPS)
        .build()?;
    Ok(create_register_builder_ix(params)?.into())
}

/// `register_trader` (1 position, pda 0, sub 0) then `register_builder` at 5 bps on it, with
/// `authority` as payer, trader and builder authority.
pub fn instructions(authority: Pubkey) -> Result<Vec<Instruction>, PhoenixIxError> {
    Ok(vec![
        register_trader(authority, authority, MAX_POSITIONS, PDA)?,
        register_builder(authority, PDA)?,
    ])
}

/// The legacy transaction for [`instructions`], `authority` paying, one zeroed signature for
/// the wallet to fill. Nothing else: no compute-budget instruction.
pub fn transaction(authority: Pubkey, blockhash: Hash) -> Result<Vec<u8>, PhoenixIxError> {
    Ok(unsigned(&instructions(authority)?, authority, blockhash))
}

/// [`transaction`] from [`pinned_instructions`].
pub fn pinned_transaction(authority: Pubkey, blockhash: Hash) -> Vec<u8> {
    unsigned(&pinned_instructions(authority), authority, blockhash)
}

fn unsigned(ixs: &[Instruction], payer: Pubkey, blockhash: Hash) -> Vec<u8> {
    let message = Message::new_with_blockhash(ixs, Some(&payer), &blockhash);
    let mut tx = vec![message.header.num_required_signatures];
    tx.extend(std::iter::repeat_n(
        0u8,
        64 * usize::from(message.header.num_required_signatures),
    ));
    tx.extend(message.serialize());
    tx
}

/// A legacy transaction, read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub signers: Vec<Pubkey>,
    pub blockhash: Hash,
    /// Each instruction's program and data, in order.
    pub instructions: Vec<(Pubkey, Vec<u8>)>,
}

pub fn decode(tx: &[u8]) -> anyhow::Result<Decoded> {
    let mut r = Reader(tx);
    let sigs = r.shortvec()?;
    r.take(64 * sigs)?;
    let header = r.take(3)?;
    anyhow::ensure!(header[0] & 0x80 == 0, "versioned transaction");
    let n_keys = r.shortvec()?;
    let keys: Vec<Pubkey> = (0..n_keys)
        .map(|_| Ok(Pubkey::new_from_array(r.take(32)?.try_into()?)))
        .collect::<anyhow::Result<_>>()?;
    let blockhash = Hash::new_from_array(r.take(32)?.try_into()?);
    let n_ix = r.shortvec()?;
    let mut instructions = Vec::with_capacity(n_ix);
    for _ in 0..n_ix {
        let program = *keys
            .get(usize::from(r.take(1)?[0]))
            .ok_or_else(|| anyhow::anyhow!("program index out of range"))?;
        let n_accounts = r.shortvec()?;
        r.take(n_accounts)?;
        let n_data = r.shortvec()?;
        instructions.push((program, r.take(n_data)?.to_vec()));
    }
    anyhow::ensure!(r.0.is_empty(), "trailing bytes");
    let signers = usize::from(header[0]);
    anyhow::ensure!(
        sigs == signers && signers <= keys.len(),
        "signature count doesn't match the header"
    );
    Ok(Decoded {
        signers: keys[..signers].to_vec(),
        blockhash,
        instructions,
    })
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> anyhow::Result<&'a [u8]> {
        anyhow::ensure!(self.0.len() >= n, "transaction too short");
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn shortvec(&mut self) -> anyhow::Result<usize> {
        let mut value = 0usize;
        for i in 0..3 {
            let b = self.take(1)?[0];
            value |= usize::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        anyhow::bail!("bad shortvec")
    }
}

/// One instruction as the page lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Line {
    pub program: String,
    pub program_id: String,
    pub name: String,
    pub detail: String,
}

/// A transaction that is exactly the registration of `authority`, read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub blockhash: Hash,
    pub lines: Vec<Line>,
}

/// Accepts `tx` only if it is byte for byte [`pinned_transaction`] for `authority` at its own
/// blockhash, with its signature slot still empty. Anything else, an extra instruction,
/// another program, another fee or another authority, is refused with the reason.
pub fn check(tx: &[u8], authority: Pubkey) -> Result<Checked, String> {
    let d = decode(tx).map_err(|e| format!("not a legacy transaction: {e}"))?;
    let lines = d.instructions.iter().map(line).collect::<Vec<_>>();
    if d.signers != [authority] {
        return Err(format!(
            "signers are {:?}, not the connected wallet alone",
            d.signers.iter().map(Pubkey::to_string).collect::<Vec<_>>()
        ));
    }
    let [(trader_program, _), (builder_program, builder_data)] = &d.instructions[..] else {
        return Err(format!(
            "{} instructions; only register_trader and register_builder are allowed",
            d.instructions.len()
        ));
    };
    if *trader_program != PHOENIX || *builder_program != FLIGHT {
        return Err(format!(
            "programs are {trader_program} and {builder_program}, not Phoenix then Flight"
        ));
    }
    let fee = builder_data
        .get(10..18)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")));
    if fee != Some(FEE_BPS) {
        return Err(format!("fee_bps is {fee:?}, not {FEE_BPS}"));
    }
    if tx != pinned_transaction(authority, d.blockhash) {
        return Err(format!(
            "not exactly register_trader (1 position, pda {PDA}, sub 0) and register_builder ({FEE_BPS} bps) for {authority}"
        ));
    }
    Ok(Checked {
        blockhash: d.blockhash,
        lines,
    })
}

fn line((program, data): &(Pubkey, Vec<u8>)) -> Line {
    let disc = data.get(..8);
    let (program_name, name, detail) =
        if *program == PHOENIX && disc == Some(&REGISTER_TRADER[..]) && data.len() == 18 {
            (
                "Phoenix",
                "register_trader",
                format!(
                    "max_positions {}, trader_pda_index {}, subaccount_index {}",
                    u32::from_le_bytes(data[8..12].try_into().expect("4 bytes")),
                    data[16],
                    data[17]
                ),
            )
        } else if *program == FLIGHT && disc == Some(&REGISTER_BUILDER[..]) && data.len() == 18 {
            (
                "Flight",
                "register_builder",
                format!(
                    "fee_bps {}, trader_pda_index {}, subaccount_index {}",
                    u64::from_le_bytes(data[10..18].try_into().expect("8 bytes")),
                    data[8],
                    data[9]
                ),
            )
        } else {
            (
                "unknown",
                "unknown",
                format!("{} bytes of data", data.len()),
            )
        };
    Line {
        program: program_name.into(),
        program_id: program.to_string(),
        name: name.into(),
        detail,
    }
}

/// An account the transaction creates, as the simulation left it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Created {
    pub name: String,
    pub address: String,
    pub bytes: usize,
    pub lamports: u64,
    /// `getMinimumBalanceForRentExemption(bytes)`: what `lamports` must be.
    pub rent_exempt_minimum: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SimulationView {
    pub slot: u64,
    pub err: Option<Value>,
    pub units_consumed: Option<u64>,
    pub logs: Vec<String>,
}

/// What the page shows before offering to sign. `transaction` is set only when nothing is
/// refused.
#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub authority: String,
    pub trader_account: String,
    pub builder_state: String,
    pub blockhash: Option<String>,
    pub instructions: Vec<Line>,
    pub creates: Vec<Created>,
    pub balance_before: Option<u64>,
    pub balance_after: Option<u64>,
    pub lamports_out: Option<u64>,
    pub network_fee: Option<u64>,
    pub builder_fee_bps: Option<u64>,
    pub simulation: Option<SimulationView>,
    pub refusals: Vec<String>,
    pub transaction: Option<String>,
}

/// Builds the registration of `authority` with a fresh blockhash, simulates exactly those
/// bytes (signature checks off, blockhash kept), and decides whether to offer signing.
pub async fn prepare(rpc: &SolanaRpc, authority: Pubkey) -> anyhow::Result<Review> {
    let builder_state = get_flight_builder_state_address(&authority)?;
    let trader = get_trader_address(&authority, PDA, 0);
    let before = accounts(rpc, &[authority, trader, builder_state]).await?;
    let mut review = Review {
        authority: authority.to_string(),
        trader_account: trader.to_string(),
        builder_state: builder_state.to_string(),
        blockhash: None,
        instructions: Vec::new(),
        creates: Vec::new(),
        balance_before: before[0].as_ref().map(|a| a.lamports),
        balance_after: None,
        lamports_out: None,
        network_fee: None,
        builder_fee_bps: None,
        simulation: None,
        refusals: Vec::new(),
        transaction: None,
    };
    if before[2].is_some() {
        review.refusals.push(format!(
            "{authority} is already a Flight builder: builder_state {builder_state} exists"
        ));
        return Ok(review);
    }
    if before[1].is_some() {
        review.refusals.push(format!(
            "{authority} already has a Phoenix trader account at pda 0 ({trader}), so \
             register_trader would fail. This page only registers a builder on a new account; \
             using the existing one is a different transaction."
        ));
        return Ok(review);
    }

    let latest = rpc
        .call("getLatestBlockhash", json!([{"commitment": "confirmed"}]))
        .await?;
    let blockhash: [u8; 32] = bs58::decode(
        latest["value"]["blockhash"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("no blockhash"))?,
    )
    .into_vec()?
    .try_into()
    .map_err(|_| anyhow::anyhow!("blockhash isn't 32 bytes"))?;
    let tx = transaction(authority, Hash::new_from_array(blockhash))?;
    let checked = match check(&tx, authority) {
        Ok(c) => c,
        Err(e) => {
            review.refusals.push(e);
            return Ok(review);
        }
    };
    review.blockhash = Some(checked.blockhash.to_string());
    review.instructions = checked.lines;

    let fee = rpc
        .call(
            "getFeeForMessage",
            json!([B64.encode(&tx[1 + 64..]), {"commitment": "confirmed"}]),
        )
        .await?["value"]
        .as_u64();
    review.network_fee = fee;

    let read = [authority, trader, builder_state];
    let sim = crate::executor::simulate_exact(rpc, &tx, &read).await?;
    let after_lamports = |i: usize| sim.lamports.get(i).copied().flatten();
    review.balance_after = after_lamports(0);
    review.lamports_out = review
        .balance_before
        .zip(review.balance_after)
        .map(|(b, a)| b.saturating_sub(a));
    let names = ["trader account", "builder_state"];
    let was = [&before[1], &before[2]];
    for (i, (name, was)) in names.iter().zip(was).enumerate() {
        if let (None, Some(data), Some(lamports)) = (
            was,
            sim.accounts.get(i + 1).cloned().flatten(),
            after_lamports(i + 1),
        ) {
            let minimum = rpc
                .call("getMinimumBalanceForRentExemption", json!([data.len()]))
                .await?
                .as_u64();
            review.creates.push(Created {
                name: (*name).into(),
                address: read[i + 1].to_string(),
                bytes: data.len(),
                lamports,
                rent_exempt_minimum: minimum,
            });
        }
    }
    review.builder_fee_bps = sim
        .accounts
        .get(2)
        .cloned()
        .flatten()
        .and_then(|d| fee_bps(&d));
    let invoked = invoked_programs(&sim.logs);
    review.simulation = Some(SimulationView {
        slot: sim.slot,
        err: sim.err.clone(),
        units_consumed: sim.units_consumed,
        logs: sim.logs,
    });

    review.refusals.extend(refusals(&review, &invoked));
    if review.refusals.is_empty() {
        review.transaction = Some(B64.encode(&tx));
    }
    Ok(review)
}

/// Why a simulated registration can't be offered for signing, if it can't: `invoked` is every
/// program the simulation's logs show.
pub fn refusals(review: &Review, invoked: &[Pubkey]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(sim) = &review.simulation else {
        return vec!["not simulated".into()];
    };
    if let Some(err) = &sim.err {
        out.push(format!("simulation failed: {err}"));
        return out;
    }
    let allowed = [PHOENIX, FLIGHT, SYSTEM];
    for p in invoked.iter().filter(|p| !allowed.contains(p)) {
        out.push(format!("the simulation invoked another program, {p}"));
    }
    if review.creates.len() != 2 {
        out.push(format!(
            "expected the trader account and builder_state to be created, got {}",
            review.creates.len()
        ));
    }
    if review.builder_fee_bps != Some(FEE_BPS) {
        out.push(format!(
            "builder_state after the simulation has fee_bps {:?}, not {FEE_BPS}",
            review.builder_fee_bps
        ));
    }
    for c in &review.creates {
        if c.rent_exempt_minimum != Some(c.lamports) {
            out.push(format!(
                "the {} would hold {} lamports, not its rent-exempt minimum {:?}",
                c.name, c.lamports, c.rent_exempt_minimum
            ));
        }
    }
    let rent: u64 = review.creates.iter().map(|c| c.lamports).sum();
    match (review.lamports_out, review.network_fee) {
        (Some(out_), Some(fee)) if out_ == rent + fee => {}
        (out_, fee) => out.push(format!(
            "lamports leaving the wallet ({out_:?}) aren't the new accounts' rent ({rent}) plus the network fee ({fee:?})"
        )),
    }
    out
}

/// Every program a simulation's logs show invoked, at any depth, in first-seen order.
pub fn invoked_programs(logs: &[String]) -> Vec<Pubkey> {
    let mut out = Vec::new();
    for l in logs {
        let Some(rest) = l.strip_prefix("Program ") else {
            continue;
        };
        let mut words = rest.split(' ');
        if let (Some(id), Some("invoke")) = (words.next(), words.next())
            && let Ok(p) = id.parse::<Pubkey>()
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// What the landed transaction did beyond the reviewed one: instructions from programs other
/// than Phoenix and Flight, and more lamports out than reviewed.
pub fn landed_warnings(
    programs: &[String],
    lamports_out: Option<u64>,
    reviewed_out: Option<u64>,
) -> Vec<String> {
    let mut out = Vec::new();
    for p in programs {
        match p.parse::<Pubkey>() {
            Ok(k) if k == PHOENIX || k == FLIGHT => {}
            Ok(k) if k == COMPUTE_BUDGET => {
                out.push("the wallet added a ComputeBudget instruction (a priority fee)".into());
            }
            Ok(k) if k == LIGHTHOUSE => out.push(
                "the wallet added a Lighthouse instruction (Phantom's transaction guard)".into(),
            ),
            _ => out.push(format!("the landed transaction also called {p}")),
        }
    }
    out.dedup();
    if let (Some(landed), Some(reviewed)) = (lamports_out, reviewed_out)
        && landed > reviewed
    {
        out.push(format!(
            "{landed} lamports left the wallet, {} more than the {reviewed} reviewed",
            landed - reviewed
        ));
    }
    out
}

pub fn fee_bps(builder_state: &[u8]) -> Option<u64> {
    (builder_state.len() == BUILDER_STATE_LEN).then(|| {
        u64::from_le_bytes(
            builder_state[FEE_BPS_AT..FEE_BPS_AT + 8]
                .try_into()
                .expect("8 bytes"),
        )
    })
}

pub struct AccountView {
    pub lamports: u64,
    pub owner: Pubkey,
    pub data: Vec<u8>,
}

async fn accounts(rpc: &SolanaRpc, keys: &[Pubkey]) -> anyhow::Result<Vec<Option<AccountView>>> {
    let addresses: Vec<String> = keys.iter().map(Pubkey::to_string).collect();
    let r = rpc
        .call(
            "getMultipleAccounts",
            json!([addresses, {"encoding": "base64", "commitment": "confirmed"}]),
        )
        .await?;
    let values = r["value"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("getMultipleAccounts: no value"))?;
    anyhow::ensure!(
        values.len() == keys.len(),
        "getMultipleAccounts: wrong length"
    );
    values
        .iter()
        .map(|v| {
            if v.is_null() {
                return Ok(None);
            }
            Ok(Some(AccountView {
                lamports: v["lamports"].as_u64().unwrap_or(0),
                owner: v["owner"].as_str().unwrap_or_default().parse()?,
                data: v["data"][0]
                    .as_str()
                    .map(|d| B64.decode(d))
                    .transpose()?
                    .unwrap_or_default(),
            }))
        })
        .collect()
}

/// The registration as it landed: the transaction's status and what `builder_state` holds.
#[derive(Clone, Debug, Serialize)]
pub struct Landed {
    pub signature: String,
    pub confirmation: Option<String>,
    pub err: Option<Value>,
    pub programs: Vec<String>,
    pub lamports_out: Option<u64>,
    /// Programs the wallet added, and amounts above what was reviewed: shown even when
    /// `registered`.
    pub warnings: Vec<String>,
    pub builder_state: String,
    pub builder_state_owner: Option<String>,
    pub fee_bps: Option<u64>,
    /// `builder_state` exists, is Flight's, and holds fee_bps 5.
    pub registered: bool,
}

/// Reads the sent transaction and `authority`'s `builder_state` back from chain. `reviewed_out`
/// is the amount the page showed before signing.
pub async fn verify(
    rpc: &SolanaRpc,
    authority: Pubkey,
    signature: &str,
    reviewed_out: Option<u64>,
) -> anyhow::Result<Landed> {
    anyhow::ensure!(
        bs58::decode(signature)
            .into_vec()
            .is_ok_and(|s| s.len() == 64),
        "not a signature"
    );
    let builder_state = get_flight_builder_state_address(&authority)?;
    let status = &rpc
        .call(
            "getSignatureStatuses",
            json!([[signature], {"searchTransactionHistory": true}]),
        )
        .await?["value"][0];
    let confirmation = status["confirmationStatus"].as_str().map(str::to_string);
    let mut landed = Landed {
        signature: signature.into(),
        confirmation: confirmation.clone(),
        err: (!status["err"].is_null()).then(|| status["err"].clone()),
        programs: Vec::new(),
        lamports_out: None,
        warnings: Vec::new(),
        builder_state: builder_state.to_string(),
        builder_state_owner: None,
        fee_bps: None,
        registered: false,
    };
    if confirmation.is_none() {
        return Ok(landed);
    }
    let tx = rpc
        .call(
            "getTransaction",
            json!([signature, {"encoding": "json", "commitment": "confirmed", "maxSupportedTransactionVersion": 0}]),
        )
        .await?;
    let keys = tx["transaction"]["message"]["accountKeys"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    landed.programs = tx["transaction"]["message"]["instructions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|ix| {
            let i = usize::try_from(ix["programIdIndex"].as_u64()?).ok()?;
            Some(keys.get(i)?.as_str()?.to_string())
        })
        .collect();
    landed.lamports_out = tx["meta"]["preBalances"][0]
        .as_u64()
        .zip(tx["meta"]["postBalances"][0].as_u64())
        .map(|(pre, post)| pre.saturating_sub(post));
    landed.warnings = landed_warnings(&landed.programs, landed.lamports_out, reviewed_out);
    if let Some(state) = accounts(rpc, &[builder_state]).await?.pop().flatten() {
        landed.builder_state_owner = Some(state.owner.to_string());
        landed.fee_bps = fee_bps(&state.data);
        landed.registered = state.owner == FLIGHT && landed.fee_bps == Some(FEE_BPS);
    }
    Ok(landed)
}
