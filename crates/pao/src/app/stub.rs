//! STUB data for routes whose library module hasn't landed yet. Every value here is marked
//! `stub: true` in the response and listed in `/api/health`'s `stubs`; replace each with the
//! real module as it merges, and delete this file when none are left.

use std::time::Duration;

use solana_pubkey::Pubkey;

use super::types::*;
use super::{AppState, Topic};
use crate::mark::MarkTick;

pub const ROUTES: &[&str] = &[
    "wallet_traders",
    "trader",
    "sample_traders",
    "delegate",
    "revoke",
    "orders_runtime",
    "demo_engine",
    "fees",
    "stream_marks",
];

pub const OWNER: &str = "11111111111111111111111111111111";
const SAMPLE: &str = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";

pub fn trader(owner: Pubkey) -> TraderView {
    TraderView {
        trader: SAMPLE.into(),
        owner: owner.to_string(),
        pda_index: 0,
        subaccount: 0,
        position_authority: owner.to_string(),
        delegated_to_app: false,
        swap_disabled: false,
        collateral_usdc: Some(1_000.0),
        positions: vec![PositionView {
            symbol: "SOL".into(),
            side: Side::Long,
            base_lots: 1_000,
            size: 10.0,
            mark: Some(61.87),
            entry_price: None,
            unrealized_pnl_usdc: None,
        }],
        stops: vec![StopView {
            symbol: "SOL".into(),
            conditional_id: 0,
            trigger_price: 58.0,
            kind: "stop_loss".into(),
        }],
        stub: true,
    }
}

pub fn samples(symbol: &str) -> Vec<SampleTrader> {
    vec![SampleTrader {
        trader: SAMPLE.into(),
        symbol: symbol.to_ascii_uppercase(),
        side: Side::Long,
        size: 10.0,
        has_stop: true,
        stub: true,
    }]
}

pub fn review(what: &str) -> Review {
    Review {
        tx_base64: None,
        instructions: vec![],
        checks: vec![Check {
            name: "stub".into(),
            ok: false,
            detail: format!("{what} isn't wired in yet: no transaction is built"),
        }],
        simulation: ReviewSimulation {
            ok: false,
            error: Some("not simulated: stub".into()),
            units: None,
            logs: vec![],
        },
        lamports_out: None,
        signable: false,
        stub: true,
    }
}

/// The `n`th SOL mark of the recorded tape (cycling), stamped now: a placeholder live feed.
pub fn tape_mark(tape: &[(u64, MarkTick)], n: usize) -> Option<Event> {
    let sol = tape.iter().filter(|(_, t)| t.symbol == "SOL");
    let count = sol.clone().count();
    let (_, t) = sol.clone().nth(n.checked_rem(count)?)?;
    Some(Event::Mark {
        symbol: t.symbol.clone(),
        price: t.mark_price,
        slot: t.slot,
        ts: super::now_ms(),
    })
}

/// Replays the tape's marks to `session`, paced by arrival time over `speed`. No engine yet.
pub async fn replay_marks(state: AppState, session: String, speed: f64) {
    // Give the page a moment to open the stream before the first mark.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let first = state.tape.first().map_or(0, |(ms, _)| *ms);
    let start = tokio::time::Instant::now();
    for (ms, t) in state.tape.iter() {
        let due = Duration::from_millis(((ms - first) as f64 / speed) as u64);
        tokio::time::sleep_until(start + due).await;
        state.publish(
            Topic::Session(session.clone()),
            Event::Mark {
                symbol: t.symbol.clone(),
                price: t.mark_price,
                slot: t.slot,
                ts: *ms,
            },
        );
    }
}
