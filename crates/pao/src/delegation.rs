//! Delegating a trader account to the app key, and taking it back: the one transaction the
//! app asks the owner's wallet to sign for each, the checks it must pass before the app offers
//! it for signing, and the on-chain read afterwards. This module builds and simulates; the
//! wallet signs and sends.
//!
//! Delegate: `delegate_trader` (position authority -> app key), then
//! `update_trader_preference_bits` turning on DisablePositionAuthoritySwap, so the app key can
//! place and cancel orders but can't swap the account's collateral. Revoke: `delegate_trader`
//! (position authority -> owner). Neither moves funds: the owner pays the network fee only.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use phoenix_rise::accounts::trader::Trader;
use phoenix_rise::ix::PhoenixIxError;
use phoenix_rise::ix::prelude::{
    DelegateTraderParams, TraderPreferenceToggleTarget, UpdateTraderPreferenceBitsParams,
    create_delegate_trader_ix, create_update_trader_preference_bits_ix,
};
use serde::Serialize;
use serde_json::{Value, json};
use solana_instruction::{AccountMeta, Instruction};
use solana_message::{Hash, Message};
use solana_pubkey::{Pubkey, pubkey};

use crate::register::{COMPUTE_BUDGET, LIGHTHOUSE, PHOENIX, decode, invoked_programs};
use crate::rpc::SolanaRpc;

// Written out by hand, so `check` compares against something the SDK that builds the
// transaction didn't produce. Read from phoenix-rise 0.17.0: discriminants are the first 8
// bytes of sha256("global:<name>").
const PHOENIX_LOG_AUTHORITY: Pubkey = pubkey!("GdxfTLSsdSY37G6fZoYtdGDSfgFnbT2EmRpuePZxWShS");
const PHOENIX_GLOBAL_CONFIGURATION: Pubkey =
    pubkey!("2zskx2iyCvb6Stg7RBZkt1f6MrF4dpYtMG3yMvKwqtUZ");
pub const DELEGATE_TRADER: [u8; 8] = [0x03, 0xa4, 0xc0, 0x6a, 0x77, 0x5b, 0x7a, 0xe0];
pub const UPDATE_TRADER_PREFERENCE_BITS: [u8; 8] = [0x03, 0xf9, 0x75, 0x9e, 0xed, 0x1f, 0x5a, 0x99];
/// borsh `Vec<{ target: u8, set: bool }>` with one toggle: target 1 (PositionAuthoritySwap),
/// set false (the capability off, so the account's DISABLE_POSITION_AUTHORITY_SWAP bit on).
const DISABLE_SWAP_TOGGLES: [u8; 6] = [1, 0, 0, 0, 1, 0];
/// The trader account's preference bit that stops its position authority swapping collateral.
pub const DISABLE_POSITION_AUTHORITY_SWAP: u32 = 1 << 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Make `app_key` the position authority and disable position-authority swaps.
    Delegate { app_key: Pubkey },
    /// Make the owner the position authority again. Preference bits stay as they are.
    Revoke,
}

impl Action {
    pub fn new_position_authority(self, owner: Pubkey) -> Pubkey {
        match self {
            Action::Delegate { app_key } => app_key,
            Action::Revoke => owner,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Action::Delegate { .. } => "delegate",
            Action::Revoke => "revoke",
        }
    }
}

/// The instructions for `action`, account by account, from the constants above.
pub fn pinned_instructions(owner: Pubkey, trader: Pubkey, action: Action) -> Vec<Instruction> {
    let mut out = vec![Instruction {
        program_id: PHOENIX,
        accounts: vec![
            AccountMeta::new_readonly(PHOENIX, false),
            AccountMeta::new_readonly(PHOENIX_LOG_AUTHORITY, false),
            AccountMeta::new_readonly(PHOENIX_GLOBAL_CONFIGURATION, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(trader, false),
            AccountMeta::new_readonly(action.new_position_authority(owner), false),
        ],
        data: DELEGATE_TRADER.to_vec(),
    }];
    if let Action::Delegate { .. } = action {
        let mut data = UPDATE_TRADER_PREFERENCE_BITS.to_vec();
        data.extend(DISABLE_SWAP_TOGGLES);
        out.push(Instruction {
            program_id: PHOENIX,
            accounts: vec![
                AccountMeta::new_readonly(PHOENIX, false),
                AccountMeta::new_readonly(PHOENIX_LOG_AUTHORITY, false),
                AccountMeta::new_readonly(PHOENIX_GLOBAL_CONFIGURATION, false),
                AccountMeta::new_readonly(owner, true),
                AccountMeta::new_readonly(owner, false), // permission slot: the signer itself
                AccountMeta::new(trader, false),
            ],
            data,
        });
    }
    out
}

/// The same instructions from the SDK.
pub fn instructions(
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
) -> Result<Vec<Instruction>, PhoenixIxError> {
    let delegate = DelegateTraderParams::builder()
        .trader_wallet(owner)
        .trader_account(trader)
        .new_position_authority(action.new_position_authority(owner))
        .build()?;
    let mut out = vec![create_delegate_trader_ix(delegate)?.into()];
    if let Action::Delegate { .. } = action {
        let prefs = UpdateTraderPreferenceBitsParams::builder()
            .trader_wallet(owner)
            .trader_account(trader)
            .toggle(TraderPreferenceToggleTarget::PositionAuthoritySwap, false)
            .build()?;
        out.push(create_update_trader_preference_bits_ix(prefs)?.into());
    }
    Ok(out)
}

/// The legacy transaction for [`instructions`], `owner` paying, one zeroed signature for the
/// wallet to fill. Nothing else: no compute-budget instruction.
pub fn transaction(
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
    blockhash: Hash,
) -> Result<Vec<u8>, PhoenixIxError> {
    Ok(unsigned(
        &instructions(owner, trader, action)?,
        owner,
        blockhash,
    ))
}

/// [`transaction`] from [`pinned_instructions`].
pub fn pinned_transaction(
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
    blockhash: Hash,
) -> Vec<u8> {
    unsigned(
        &pinned_instructions(owner, trader, action),
        owner,
        blockhash,
    )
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

/// One instruction as the app lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Line {
    pub program: String,
    pub name: String,
    pub detail: String,
}

/// Accepts `tx` only if it is byte for byte [`pinned_transaction`] at its own blockhash, with
/// its signature slot still empty. Anything else is refused with the reason.
pub fn check(
    tx: &[u8],
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
) -> Result<Vec<Line>, String> {
    let d = decode(tx).map_err(|e| format!("not a legacy transaction: {e}"))?;
    if d.signers != [owner] {
        return Err(format!(
            "signers are {:?}, not the connected wallet alone",
            d.signers.iter().map(Pubkey::to_string).collect::<Vec<_>>()
        ));
    }
    if let Some((p, _)) = d.instructions.iter().find(|(p, _)| *p != PHOENIX) {
        return Err(format!("calls {p}; only Phoenix is allowed"));
    }
    if tx != pinned_transaction(owner, trader, action, d.blockhash) {
        return Err(format!(
            "not exactly the {} transaction for trader {trader} and wallet {owner}",
            action.name()
        ));
    }
    let new = action.new_position_authority(owner);
    Ok(d.instructions
        .iter()
        .map(|(_, data)| match data.get(..8) {
            Some(disc) if disc == DELEGATE_TRADER => Line {
                program: "Phoenix".into(),
                name: "delegate_trader".into(),
                detail: match action {
                    Action::Delegate { .. } => format!("position authority of {trader} -> {new}"),
                    Action::Revoke => format!(
                        "position authority of {trader} -> {new} (your wallet). Swaps stay \
                         disabled for a position authority; that setting never applies to \
                         your wallet itself"
                    ),
                },
            },
            Some(disc) if disc == UPDATE_TRADER_PREFERENCE_BITS => Line {
                program: "Phoenix".into(),
                name: "update_trader_preference_bits".into(),
                detail: "disable swaps signed by the position authority; other bits unchanged"
                    .into(),
            },
            _ => unreachable!("matched the pinned transaction"),
        })
        .collect())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

impl Check {
    fn new(name: &str, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SimulationView {
    pub ok: bool,
    pub error: Option<String>,
    pub units: Option<u64>,
    pub logs: Vec<String>,
}

/// What the app shows before offering to sign. `tx_base64` is set only when `signable`: every
/// check passed and the simulation succeeded.
#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub action: String,
    pub owner: String,
    pub trader: String,
    pub new_position_authority: String,
    pub tx_base64: Option<String>,
    pub instructions: Vec<Line>,
    pub checks: Vec<Check>,
    pub simulation: SimulationView,
    pub lamports_out: Option<u64>,
    pub network_fee: Option<u64>,
    pub signable: bool,
    /// The trader's Privy wallet and its policy, when the delegate key is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privy: Option<crate::privy::WalletView>,
}

/// A trader account's owner wallet, position authority and preference bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub authority: Pubkey,
    pub position_authority: Pubkey,
    pub preference_bits: u32,
    pub pda_index: u8,
    pub subaccount_index: u8,
}

pub fn state(trader_account_data: &[u8]) -> anyhow::Result<State> {
    let t = Trader::try_from_account_bytes(trader_account_data)?;
    let h = t.header();
    Ok(State {
        authority: Pubkey::new_from_array(*h.authority()),
        position_authority: Pubkey::new_from_array(*h.position_authority()),
        preference_bits: h.trader_preference_bits(),
        pda_index: h.trader_pda_index,
        subaccount_index: h.trader_subaccount_index,
    })
}

/// seeds ["trader", authority, [pda, sub]] against Phoenix.
pub fn pinned_trader_address(authority: Pubkey, pda: u8, sub: u8) -> Pubkey {
    Pubkey::find_program_address(&[b"trader", authority.as_ref(), &[pda, sub]], &PHOENIX).0
}

/// Checks on the trader account before building anything. The transaction is built only if
/// they all pass.
pub fn account_checks(
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
    account: Option<(&Pubkey, &[u8])>,
) -> Vec<Check> {
    let Some((program, data)) = account else {
        return vec![Check::new(
            "trader account exists",
            false,
            format!("no account at {trader}"),
        )];
    };
    if *program != PHOENIX {
        return vec![Check::new(
            "trader account is Phoenix's",
            false,
            format!("{trader} is owned by {program}, not Phoenix"),
        )];
    }
    let s = match state(data) {
        Ok(s) => s,
        Err(e) => {
            return vec![Check::new(
                "trader account is Phoenix's",
                false,
                format!("{trader} isn't a trader account: {e}"),
            )];
        }
    };
    let mut out = vec![Check::new(
        "connected wallet owns the trader",
        s.authority == owner,
        format!("trader {trader} is owned by {}", s.authority),
    )];
    let derived = pinned_trader_address(s.authority, s.pda_index, s.subaccount_index);
    out.push(Check::new(
        "trader address",
        derived == trader,
        format!(
            "pda {} sub {} of {} derives {derived}",
            s.pda_index, s.subaccount_index, s.authority
        ),
    ));
    if let Action::Delegate { app_key } = action {
        out.push(Check::new(
            "app key isn't the wallet",
            app_key != owner,
            format!("app key {app_key}"),
        ));
    }
    out
}

/// Checks on the simulation's result: `before` and `after` are the trader account's state,
/// `owner_out` the lamports the simulation took from the owner and the network fee,
/// `trader_lamports` the trader account's balance before and after.
pub fn simulation_checks(
    owner: Pubkey,
    action: Action,
    before: &State,
    after: Option<&State>,
    invoked: &[Pubkey],
    (owner_out, network_fee): (Option<u64>, Option<u64>),
    trader_lamports: (Option<u64>, Option<u64>),
) -> Vec<Check> {
    let mut out = Vec::new();
    let others: Vec<String> = invoked
        .iter()
        .filter(|p| **p != PHOENIX)
        .map(Pubkey::to_string)
        .collect();
    out.push(Check::new(
        "only Phoenix runs",
        others.is_empty(),
        if others.is_empty() {
            "the simulation invoked Phoenix and nothing else".into()
        } else {
            format!("the simulation also invoked {}", others.join(", "))
        },
    ));
    let new = action.new_position_authority(owner);
    out.push(Check::new(
        "position authority after",
        after.is_some_and(|a| a.position_authority == new),
        match after {
            Some(a) => format!("{} (wanted {new})", a.position_authority),
            None => "trader account not read back".into(),
        },
    ));
    let want_bits = match action {
        Action::Delegate { .. } => before.preference_bits | DISABLE_POSITION_AUTHORITY_SWAP,
        Action::Revoke => before.preference_bits,
    };
    out.push(Check::new(
        match action {
            Action::Delegate { .. } => "swap disabled, other preference bits kept",
            Action::Revoke => "preference bits unchanged",
        },
        after.is_some_and(|a| a.preference_bits == want_bits),
        match after {
            Some(a) => format!(
                "bits {:#06b} -> {:#06b} (wanted {want_bits:#06b})",
                before.preference_bits, a.preference_bits
            ),
            None => "trader account not read back".into(),
        },
    ));
    out.push(Check::new(
        "owner and authority unchanged",
        after.is_some_and(|a| {
            a.authority == before.authority
                && a.pda_index == before.pda_index
                && a.subaccount_index == before.subaccount_index
        }),
        "the trader account's owner wallet and index stay as they were",
    ));
    out.push(Check::new(
        "lamports out = network fee",
        owner_out.is_some() && owner_out == network_fee,
        format!(
            "{} lamports leave the wallet; network fee {}",
            show(owner_out),
            show(network_fee)
        ),
    ));
    out.push(Check::new(
        "trader account balance unchanged",
        trader_lamports.0.is_some() && trader_lamports.0 == trader_lamports.1,
        format!(
            "{} -> {} lamports",
            show(trader_lamports.0),
            show(trader_lamports.1)
        ),
    ));
    out
}

fn show(n: Option<u64>) -> String {
    n.map_or_else(|| "unknown".into(), |n| n.to_string())
}

struct Fetched {
    lamports: u64,
    program: Pubkey,
    data: Vec<u8>,
}

async fn fetch(rpc: &SolanaRpc, keys: &[Pubkey]) -> anyhow::Result<Vec<Option<Fetched>>> {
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
            Ok(Some(Fetched {
                lamports: v["lamports"].as_u64().unwrap_or(0),
                program: v["owner"].as_str().unwrap_or_default().parse()?,
                data: v["data"][0]
                    .as_str()
                    .map(|d| B64.decode(d))
                    .transpose()?
                    .unwrap_or_default(),
            }))
        })
        .collect()
}

/// The owner wallet of `trader` if it is a Phoenix trader account.
pub async fn owner_of(rpc: &SolanaRpc, trader: Pubkey) -> anyhow::Result<Option<Pubkey>> {
    let account = fetch(rpc, &[trader]).await?.pop().flatten();
    Ok(account
        .filter(|a| a.program == PHOENIX)
        .and_then(|a| state(&a.data).ok())
        .map(|s| s.authority))
}

/// Delegating `trader` to `app_key`, reviewed: see [`prepare`].
pub async fn prepare_delegate(
    rpc: &SolanaRpc,
    owner: Pubkey,
    trader: Pubkey,
    app_key: Pubkey,
) -> anyhow::Result<Review> {
    prepare(rpc, owner, trader, Action::Delegate { app_key }).await
}

/// Setting `trader`'s position authority back to `owner`, reviewed: see [`prepare`].
pub async fn prepare_revoke(
    rpc: &SolanaRpc,
    owner: Pubkey,
    trader: Pubkey,
) -> anyhow::Result<Review> {
    prepare(rpc, owner, trader, Action::Revoke).await
}

/// Reads the trader account, builds `action` with a fresh blockhash, checks it against the
/// pinned transaction, simulates exactly those bytes (signature checks off, blockhash kept),
/// and decides whether to offer signing. Refuses before building when `owner` doesn't own
/// `trader`.
pub async fn prepare(
    rpc: &SolanaRpc,
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
) -> anyhow::Result<Review> {
    let mut review = Review {
        action: action.name().into(),
        owner: owner.to_string(),
        trader: trader.to_string(),
        new_position_authority: action.new_position_authority(owner).to_string(),
        tx_base64: None,
        instructions: Vec::new(),
        checks: Vec::new(),
        simulation: SimulationView {
            error: Some("not simulated".into()),
            ..SimulationView::default()
        },
        lamports_out: None,
        network_fee: None,
        signable: false,
        privy: None,
    };
    let before = fetch(rpc, &[owner, trader]).await?;
    let account = before[1].as_ref().map(|a| (&a.program, a.data.as_slice()));
    review.checks = account_checks(owner, trader, action, account);
    if review.checks.iter().any(|c| !c.ok) {
        return Ok(review);
    }
    let trader_before = before[1].as_ref().expect("checked");
    let state_before = state(&trader_before.data)?;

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
    let tx = transaction(owner, trader, action, Hash::new_from_array(blockhash))?;
    match check(&tx, owner, trader, action) {
        Ok(lines) => {
            review.checks.push(Check::new(
                "matches the pinned transaction",
                true,
                "byte for byte the hand-written instructions, owner the only signer",
            ));
            review.instructions = lines;
        }
        Err(e) => {
            review
                .checks
                .push(Check::new("matches the pinned transaction", false, e));
            return Ok(review);
        }
    }

    review.network_fee = rpc
        .call(
            "getFeeForMessage",
            json!([B64.encode(&tx[1 + 64..]), {"commitment": "confirmed"}]),
        )
        .await?["value"]
        .as_u64();
    let sim = crate::executor::simulate_exact(rpc, &tx, &[owner, trader]).await?;
    review.simulation = SimulationView {
        ok: sim.err.is_none(),
        error: sim.err.as_ref().map(Value::to_string),
        units: sim.units_consumed,
        logs: sim.logs.clone(),
    };
    let lamports = |i: usize| sim.lamports.get(i).copied().flatten();
    review.lamports_out = before[0]
        .as_ref()
        .zip(lamports(0))
        .map(|(b, a)| b.lamports.saturating_sub(a));
    if review.simulation.ok {
        let after = sim
            .accounts
            .get(1)
            .cloned()
            .flatten()
            .and_then(|d| state(&d).ok());
        review.checks.extend(simulation_checks(
            owner,
            action,
            &state_before,
            after.as_ref(),
            &invoked_programs(&sim.logs),
            (review.lamports_out, review.network_fee),
            (Some(trader_before.lamports), lamports(1)),
        ));
    }
    review.signable = review.simulation.ok && review.checks.iter().all(|c| c.ok);
    if review.signable {
        review.tx_base64 = Some(B64.encode(&tx));
    }
    Ok(review)
}

/// What the landed transaction did beyond the reviewed one: instructions from programs other
/// than Phoenix, and more lamports out than reviewed.
pub fn landed_warnings(
    programs: &[String],
    lamports_out: Option<u64>,
    reviewed_out: Option<u64>,
) -> Vec<String> {
    let mut out = Vec::new();
    for p in programs {
        match p.parse::<Pubkey>() {
            Ok(k) if k == PHOENIX => {}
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

/// The delegation as it landed: the transaction's status and what the trader account holds now.
#[derive(Clone, Debug, Serialize)]
pub struct Landed {
    pub signature: String,
    pub confirmation: Option<String>,
    pub err: Option<Value>,
    pub programs: Vec<String>,
    pub lamports_out: Option<u64>,
    /// Programs the wallet added, and amounts above what was reviewed: shown even when `done`.
    pub warnings: Vec<String>,
    pub position_authority: Option<String>,
    pub swap_disabled: Option<bool>,
    /// The transaction landed without error and the trader account now has the position
    /// authority `action` set (and, for a delegation, swaps disabled).
    pub done: bool,
}

/// Reads the sent transaction and `trader` back from chain. `reviewed_out` is the amount the
/// app showed before signing.
pub async fn verify(
    rpc: &SolanaRpc,
    owner: Pubkey,
    trader: Pubkey,
    action: Action,
    signature: &str,
    reviewed_out: Option<u64>,
) -> anyhow::Result<Landed> {
    anyhow::ensure!(
        bs58::decode(signature)
            .into_vec()
            .is_ok_and(|s| s.len() == 64),
        "not a signature"
    );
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
        position_authority: None,
        swap_disabled: None,
        done: false,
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
    let signer_ok = keys.first().and_then(Value::as_str) == Some(owner.to_string().as_str());
    if !signer_ok {
        landed.warnings.push(format!(
            "the transaction wasn't paid by the connected wallet {owner}"
        ));
    }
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
    landed.warnings.extend(landed_warnings(
        &landed.programs,
        landed.lamports_out,
        reviewed_out,
    ));
    if let Some(Some(account)) = fetch(rpc, &[trader]).await?.pop()
        && account.program == PHOENIX
        && let Ok(s) = state(&account.data)
    {
        let swap_disabled = s.preference_bits & DISABLE_POSITION_AUTHORITY_SWAP != 0;
        landed.position_authority = Some(s.position_authority.to_string());
        landed.swap_disabled = Some(swap_disabled);
        landed.done = landed.err.is_none()
            && signer_ok
            && s.authority == owner
            && s.position_authority == action.new_position_authority(owner)
            && (action == Action::Revoke || swap_disabled);
    }
    Ok(landed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_rise::ix::PhoenixInstruction;

    const OWNER: Pubkey = pubkey!("27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh");
    const TRADER: Pubkey = Pubkey::new_from_array([2; 32]);
    const APP: Pubkey = Pubkey::new_from_array([3; 32]);
    const BLOCKHASH: Hash = Hash::new_from_array([7; 32]);

    fn delegate() -> Action {
        Action::Delegate { app_key: APP }
    }

    #[test]
    fn discriminants_match_the_sdk() {
        assert_eq!(
            DELEGATE_TRADER,
            PhoenixInstruction::DelegateTrader.discriminant()
        );
        assert_eq!(
            UPDATE_TRADER_PREFERENCE_BITS,
            PhoenixInstruction::UpdateTraderPreferenceBits.discriminant()
        );
    }

    #[test]
    fn delegate_instruction_bytes() {
        let ixs = pinned_instructions(OWNER, TRADER, delegate());
        assert_eq!(ixs.len(), 2);
        assert_eq!(
            ixs[0].data,
            [0x03, 0xa4, 0xc0, 0x6a, 0x77, 0x5b, 0x7a, 0xe0]
        );
        let metas: Vec<_> = ixs[0]
            .accounts
            .iter()
            .map(|m| (m.pubkey, m.is_signer, m.is_writable))
            .collect();
        assert_eq!(
            metas,
            [
                (PHOENIX, false, false),
                (PHOENIX_LOG_AUTHORITY, false, false),
                (PHOENIX_GLOBAL_CONFIGURATION, false, false),
                (OWNER, true, false),
                (TRADER, false, true),
                (APP, false, false),
            ]
        );
        assert_eq!(
            ixs[1].data,
            [
                0x03, 0xf9, 0x75, 0x9e, 0xed, 0x1f, 0x5a, 0x99, 1, 0, 0, 0, 1, 0
            ]
        );
        let metas: Vec<_> = ixs[1]
            .accounts
            .iter()
            .map(|m| (m.pubkey, m.is_signer, m.is_writable))
            .collect();
        assert_eq!(
            metas,
            [
                (PHOENIX, false, false),
                (PHOENIX_LOG_AUTHORITY, false, false),
                (PHOENIX_GLOBAL_CONFIGURATION, false, false),
                (OWNER, true, false),
                (OWNER, false, false),
                (TRADER, false, true),
            ]
        );
    }

    #[test]
    fn matches_what_phoenixs_app_sent_on_mainnet_except_the_swap_toggle() {
        // Tx 5d44ZY1P…, Phoenix's app delegating 27M9Ac… to its session key: the same
        // discriminants, but the toggle sets PositionAuthoritySwap on, where ours turns it off.
        let app_delegate = [0x03, 0xa4, 0xc0, 0x6a, 0x77, 0x5b, 0x7a, 0xe0];
        let app_prefs = [
            0x03, 0xf9, 0x75, 0x9e, 0xed, 0x1f, 0x5a, 0x99, 1, 0, 0, 0, 1, 1,
        ];
        let ixs = pinned_instructions(OWNER, TRADER, delegate());
        assert_eq!(ixs[0].data, app_delegate);
        assert_eq!(ixs[1].data[..13], app_prefs[..13]);
        assert_eq!((ixs[1].data[13], app_prefs[13]), (0, 1));
    }

    #[test]
    fn revoke_is_delegate_trader_back_to_the_owner_alone() {
        let ixs = pinned_instructions(OWNER, TRADER, Action::Revoke);
        assert_eq!(ixs.len(), 1);
        assert_eq!(ixs[0].data, DELEGATE_TRADER);
        assert_eq!(ixs[0].accounts[5].pubkey, OWNER);
    }

    #[test]
    fn sdk_matches_the_pinned_instructions() {
        for action in [delegate(), Action::Revoke] {
            assert_eq!(
                instructions(OWNER, TRADER, action).unwrap(),
                pinned_instructions(OWNER, TRADER, action)
            );
        }
    }

    #[test]
    fn transaction_has_the_owner_as_only_signer_and_payer() {
        let tx = transaction(OWNER, TRADER, delegate(), BLOCKHASH).unwrap();
        let d = decode(&tx).unwrap();
        assert_eq!(d.signers, [OWNER]);
        assert_eq!(d.blockhash, BLOCKHASH);
        assert_eq!(tx[0], 1);
        assert!(tx[1..65].iter().all(|b| *b == 0));
        // header: 1 signer, 0 readonly signed, 4 readonly unsigned (Phoenix, log authority,
        // global config, app key); the payer and the trader are writable.
        assert_eq!(&tx[65..68], [1, 0, 4]);
    }

    #[test]
    fn check_accepts_the_built_transaction_and_lists_it() {
        let tx = transaction(OWNER, TRADER, delegate(), BLOCKHASH).unwrap();
        let lines = check(&tx, OWNER, TRADER, delegate()).unwrap();
        let names: Vec<_> = lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["delegate_trader", "update_trader_preference_bits"]);
        assert_eq!(
            lines[0].detail,
            format!("position authority of {TRADER} -> {APP}")
        );
        let tx = transaction(OWNER, TRADER, Action::Revoke, BLOCKHASH).unwrap();
        let revoke = check(&tx, OWNER, TRADER, Action::Revoke).unwrap();
        assert_eq!(revoke.len(), 1);
        assert!(revoke[0].detail.starts_with(&format!(
            "position authority of {TRADER} -> {OWNER} (your wallet). Swaps stay disabled"
        )));
    }

    #[test]
    fn check_refuses_anything_else() {
        let other = Pubkey::new_unique();
        let tx = transaction(OWNER, TRADER, delegate(), BLOCKHASH).unwrap();
        // Another wallet connected.
        assert!(
            check(&tx, other, TRADER, delegate())
                .unwrap_err()
                .contains("signers")
        );
        // Delegated to someone other than the app key.
        let wrong = transaction(
            OWNER,
            TRADER,
            Action::Delegate { app_key: other },
            BLOCKHASH,
        )
        .unwrap();
        assert!(
            check(&wrong, OWNER, TRADER, delegate())
                .unwrap_err()
                .contains("not exactly")
        );
        // Swap enabled instead of disabled: flip the toggle's `set` byte.
        let mut flipped = tx.clone();
        let n = flipped.len();
        assert_eq!(flipped[n - 1], 0);
        flipped[n - 1] = 1;
        assert!(check(&flipped, OWNER, TRADER, delegate()).is_err());
        // A revoke offered where a delegation was asked for, and the other way round.
        let revoke = transaction(OWNER, TRADER, Action::Revoke, BLOCKHASH).unwrap();
        assert!(check(&revoke, OWNER, TRADER, delegate()).is_err());
        assert!(check(&tx, OWNER, TRADER, Action::Revoke).is_err());
        // An extra instruction from another program.
        let mut ixs = pinned_instructions(OWNER, TRADER, delegate());
        ixs.push(Instruction {
            program_id: COMPUTE_BUDGET,
            accounts: vec![],
            data: vec![2, 0, 0, 0, 0],
        });
        let extra = unsigned(&ixs, OWNER, BLOCKHASH);
        assert!(
            check(&extra, OWNER, TRADER, delegate())
                .unwrap_err()
                .contains("only Phoenix")
        );
        // A filled signature slot.
        let mut signed = tx.clone();
        signed[1] = 1;
        assert!(check(&signed, OWNER, TRADER, delegate()).is_err());
    }

    fn trader_account() -> Vec<u8> {
        let b64 = include_str!("../../../data/accounts/builder-trader-27M9Ac-ours.b64");
        B64.decode(b64.trim()).unwrap()
    }

    #[test]
    fn refuses_a_trader_the_wallet_does_not_own() {
        let data = trader_account();
        let s = state(&data).unwrap();
        let trader = pinned_trader_address(s.authority, s.pda_index, s.subaccount_index);
        let ok = account_checks(s.authority, trader, delegate(), Some((&PHOENIX, &data)));
        assert!(ok.iter().all(|c| c.ok), "{ok:?}");
        let stranger = Pubkey::new_unique();
        let refused = account_checks(stranger, trader, delegate(), Some((&PHOENIX, &data)));
        let owns = refused
            .iter()
            .find(|c| c.name == "connected wallet owns the trader")
            .unwrap();
        assert!(!owns.ok);
        assert_eq!(
            owns.detail,
            format!("trader {trader} is owned by {}", s.authority)
        );
        let missing = account_checks(s.authority, trader, delegate(), None);
        assert!(!missing[0].ok);
        let foreign = account_checks(s.authority, trader, delegate(), Some((&OWNER, &data)));
        assert!(!foreign[0].ok);
        let self_delegate = account_checks(
            s.authority,
            trader,
            Action::Delegate {
                app_key: s.authority,
            },
            Some((&PHOENIX, &data)),
        );
        assert!(!self_delegate.last().unwrap().ok);
    }

    fn st(position_authority: Pubkey, bits: u32) -> State {
        State {
            authority: OWNER,
            position_authority,
            preference_bits: bits,
            pda_index: 0,
            subaccount_index: 0,
        }
    }

    #[test]
    fn simulation_checks_pass_only_for_the_intended_change() {
        let before = st(OWNER, 0b01);
        let good = st(APP, 0b11);
        let pass = simulation_checks(
            OWNER,
            delegate(),
            &before,
            Some(&good),
            &[PHOENIX],
            (Some(5000), Some(5000)),
            (Some(10), Some(10)),
        );
        assert!(pass.iter().all(|c| c.ok), "{pass:?}");
        let failed = |after: State, invoked: &[Pubkey], out: Option<u64>| {
            simulation_checks(
                OWNER,
                delegate(),
                &before,
                Some(&after),
                invoked,
                (out, Some(5000)),
                (Some(10), Some(10)),
            )
            .into_iter()
            .filter(|c| !c.ok)
            .map(|c| c.name)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            failed(good, &[PHOENIX], Some(5001)),
            ["lamports out = network fee"]
        );
        assert_eq!(
            failed(good, &[PHOENIX, COMPUTE_BUDGET], Some(5000)),
            ["only Phoenix runs"]
        );
        // The collateral-sweep bit cleared on the way.
        assert_eq!(
            failed(st(APP, 0b10), &[PHOENIX], Some(5000)),
            ["swap disabled, other preference bits kept"]
        );
        assert_eq!(
            failed(st(OWNER, 0b11), &[PHOENIX], Some(5000)),
            ["position authority after"]
        );
        let revoked = simulation_checks(
            OWNER,
            Action::Revoke,
            &st(APP, 0b10),
            Some(&st(OWNER, 0b10)),
            &[PHOENIX],
            (Some(5000), Some(5000)),
            (Some(10), Some(10)),
        );
        assert!(revoked.iter().all(|c| c.ok), "{revoked:?}");
    }

    #[test]
    fn review_serializes_to_the_app_contract() {
        let r = Review {
            action: "delegate".into(),
            owner: OWNER.to_string(),
            trader: TRADER.to_string(),
            new_position_authority: APP.to_string(),
            tx_base64: None,
            instructions: vec![Line {
                program: "Phoenix".into(),
                name: "delegate_trader".into(),
                detail: "d".into(),
            }],
            checks: vec![Check::new("c", false, "x")],
            simulation: SimulationView {
                error: Some("not simulated".into()),
                ..SimulationView::default()
            },
            lamports_out: None,
            network_fee: None,
            signable: false,
            privy: None,
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["tx_base64"], Value::Null);
        assert_eq!(v["instructions"][0]["program"], "Phoenix");
        assert_eq!(v["instructions"][0]["name"], "delegate_trader");
        assert_eq!(
            v["checks"][0],
            json!({"name": "c", "ok": false, "detail": "x"})
        );
        assert_eq!(
            v["simulation"],
            json!({"ok": false, "error": "not simulated", "units": null, "logs": []})
        );
        assert_eq!(v["lamports_out"], Value::Null);
        assert_eq!(v["signable"], false);
    }

    #[test]
    fn landed_warnings_name_what_the_wallet_added() {
        let w = landed_warnings(
            &[COMPUTE_BUDGET.to_string(), PHOENIX.to_string()],
            Some(6000),
            Some(5000),
        );
        assert_eq!(
            w,
            [
                "the wallet added a ComputeBudget instruction (a priority fee)",
                "6000 lamports left the wallet, 1000 more than the 5000 reviewed",
            ]
        );
    }
}
