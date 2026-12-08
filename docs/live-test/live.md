# [live] Live test on Temi's account (real money)

Trader `27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`, delegate wallet `DfpXHB…huHP` (its Privy wallet). Background, switches and limits: [docs/live-mode.md](../live-mode.md).

On Solscan, every live transaction should look like this:

- **Signer**: the delegate wallet `DfpXHB…huHP`, never your own wallet.
- **Programs**: Compute Budget, then Flight (`F1ightu9…Jn2W`) with an inner Phoenix (`EtrnLzgb…cjWih`) instruction, and for cancels Phoenix directly.
- **Result**: Success.
- **Balance changes**: no USDC leaves the trader account except Phoenix's fee on a fill. A fill never makes the SOL position bigger.

The app's Transactions tab shows each one marked Live, with a Solscan link and its status. A transaction a guard refused has no Solscan link, and its row says why.

## 0. Setup

1. On Phoenix, open a SOL long of about 10 USD (about 0.07 SOL), yourself, from your own wallet. **Do not click one-click trading.** It can change who may act on the position, and Ratchet's delegate wallet must stay the position authority.
2. Run the preflight (see live-mode.md for the exact command): `pao live check 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`.
   - Expect `acts on SOL Long <lots> lots`, and `Privy ALLOWED` and `signature verified by the RPC` on all six transactions, ending `Privy allowed 6 of 6. Nothing was sent.`
   - If Privy refuses any transaction, stop: that kind can't go live. If a simulation fails with `InvalidAccountForFee`, the fee payer has no SOL. If the close fails with `TraderCapabilityDenied`, every close-based step below will be refused (steps 8 to 11).
   - Failure case: if the check says `position authority is …, not its Privy wallet`, the trader isn't delegated to its Privy wallet. Enable trading in the app first.
3. Turn live mode on for this trader only (live-mode.md, "Turning it on"). Check that `/api/health` says `"mode":"live"`, and that the app shows the Live badge on the header and on this account. Another account in the app still shows Simulation.

For each step: arm one order, watch what it does, then cancel it in the app. Before the next step, look in Phoenix's UI for a stop it left behind, and cancel that stop there if it's still there. One order at a time.

## 1. Trailing stop

Arm `trailing`, trail 500 bps. The ticket preview says "This will send for real".
- App: "armed", then one place-stop transaction, Live, confirmed.
- Solscan: one transaction, Flight `proxy_instruction` carrying Phoenix `place_position_conditional_order`. Phoenix's UI shows a stop about 5% under the mark.
- If SOL rises: each ratchet is one transaction with Phoenix `cancel_conditional_order` then Flight `proxy_instruction`, and the stop moves up. It never moves down.

## 2. Auto-protect

Arm `auto_protect`, trail 500 bps.
- Same as step 1: one place-stop transaction for the SOL position.

## 3. Breakeven

Arm `breakeven` with a trigger at or under your current profit (for example 0.1%) so it fires.
- App: fired, then one stop transaction at your entry price.
- Solscan: Flight `proxy_instruction` (with a Phoenix cancel first if a stop was already there). Phoenix's UI shows the stop at your entry.

## 4. Bracket

Arm `bracket`, trail 500 bps, take-profit about 10% above the mark.
- Solscan: one Flight `proxy_instruction` placing one conditional order with both legs. Phoenix's UI shows a stop under the mark and a take-profit above it.

## 5. Scale out

Arm `scale_out` with one level about 10% above the mark, 50%.
- Solscan: one Flight `proxy_instruction` placing a take-profit leg for half the position. Phoenix's UI shows it.

## 6. Cross-market stop

Arm `cross`: reference BTC, `below`, a level above BTC's current mark (so it fires at once), action stop at a SOL price about 10% under the SOL mark.
- App: fired, then one place-stop transaction.
- Solscan: Flight `proxy_instruction`. Phoenix's UI shows the SOL stop.

## 7. Guard refusals (nothing should reach Solscan)

- Arm any order on a market other than SOL or BTC, if you have such a position: the send is refused, and the Transactions tab says why.
- Notional cap: with a position over 15 USDC, a close is refused, and the Transactions tab says why. With a 10 USD position this can't happen. Don't grow the position to test it.

## 8 to 11. Orders that close (reduce-only IOC)

Each one closes part or all of the position. Run them last, in this order, each on the remaining position. If the preflight showed `TraderCapabilityDenied` on the close, expect each to be **refused** (simulation failed) with nothing on Solscan, and the position unchanged.

When a close is sent, Solscan shows one transaction: Flight `proxy_instruction` carrying Phoenix `place_market_order` (reduce-only, IOC), and a SOL sell. The position shrinks, and is never flipped short.

8. **Liquidation buffer**: `liquidation_buffer`, `min_margin_ratio` above your current ratio (see `pao health 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`), `trim_pct` 25. One trim of about a quarter of the position.
9. **Funding guard**: `funding_guard`, `max_funding_bps_per_hour` 0, `sustain_minutes` 1, `close_pct` 25. Fires only if SOL longs are paying funding. If they aren't, it stays armed. Cancel it after a few minutes.
10. **Drawdown guard**: `drawdown_guard` with `max_loss_usdc` under your current loss. If you're in profit, it can't fire: skip it. It closes every position on the trader.
11. **Time exit**: `time_exit` one minute ahead, `close_pct` 100. At that minute, one close of the rest of the position. Afterwards Phoenix shows no SOL position.

## Afterwards

Turn live mode off (`flyctl secrets set --app ratchet-app RATCHET_LIVE=0`). Check that `/api/health` says `"mode":"shadow"`, then cancel any stop left in Phoenix's UI.
