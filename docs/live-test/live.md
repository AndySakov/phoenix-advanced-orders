# [live] Live test on Temi's account (real money)

Trader `27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`, delegate wallet `DfpXHB…huHP` (its Privy wallet). Switches, limits and every refusal message: [docs/live-mode.md](../live-mode.md).

On Solscan, every live transaction should look like this:

- **Signer and fee payer**: the delegate wallet `DfpXHB…huHP`, never your own wallet.
- **Programs**: Compute Budget, then Flight (`F1ightu9…Jn2W`) with an inner Phoenix (`EtrnLzgb…cjWih`) instruction. A ratchet has a Phoenix `cancel_conditional_order` before the Flight instruction.
- **Result**: Success.
- **Balance changes**: the delegate wallet pays the fee in SOL. A fill only shrinks the SOL position.

In the app, each live transaction is marked Live, with a Solscan link and its status. A transaction live mode refused has no Solscan link and shows `Live: not sent: <reason>`.

## Keep the delegation in place

Live mode sends only while the trader's position authority is its Privy wallet. On Phoenix, two things set it back to your own wallet:

- **any deposit** through Phoenix's deposit flow;
- **one-click trading**, if you turn it on.

After either one, every live send is refused with `the position authority … isn't the trader's Privy wallet …`. Press **Enable trading** in Ratchet again (one transaction you sign) before arming anything. Don't turn on one-click trading at all during this test.

## 0. Setup

1. On Phoenix, open a SOL long of about 10 USD (about 0.07 SOL), yourself, from your own wallet. Make any deposit you need first. Don't turn on one-click trading.
2. In Ratchet, press **Enable trading** on this account and sign. Do it now even if you did it before, because a deposit undoes it.
3. Send about 0.02 SOL to the Privy trading wallet `DfpXHBRdaejDj1ybZGwujFuAbpZ2EYA1KUP4gJ8qhuHP` before the first live send. It pays the network fees for every live transaction, and has none until you fund it.
4. Run the preflight (exact command in live-mode.md): `pao live check 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`.
   - Expect `acts on SOL Long <lots> lots`. Each of the six transactions should show `live checks pass`, `Privy ALLOWED` and `signature verified by the RPC`. The place stop, place bracket and place take-profit transactions should also show `simulation ok` and `limits pass`. It should end with `Privy signed 6 of 6. Nothing was sent.`
   - Privy REFUSED on any transaction: stop, that kind can't go live.
   - `InvalidAccountForFee`: the delegate wallet has no SOL, go back to step 3.
   - The close should simulate `ok`: our builder was onboarded on 8 Dec, so a close through it fills and pays the builder fee. If it fails with `TraderCapabilityDenied` instead, run `pao fees` and stop: steps 7 to 10 would be refused.
   - The ratchets fail simulation when no stop is on the account. That's expected.
   - Failure case: `position authority is …, not its Privy wallet`: go back to step 2.
5. Turn live mode on for this trader only (live-mode.md, "Turning it on"). Check that `/api/health` says `"mode":"live"` and lists this trader, and that the app shows the Live badge on this account. Any other account still shows Simulation.

For each step: arm one order, watch it, then cancel it in the app. Before the next step, look in Phoenix's UI for a stop it left behind, and cancel that stop there if it's still there. One order at a time: live mode refuses a second send while one is in flight (`a send is already in flight for this trader`), and allows at most 30 sends an hour (`rate limit: 30 sends in the last hour`).

## 1. Trailing stop

Arm `trailing`, trail 500 bps. The ticket preview says it will send for real.
- App: armed, then one Live place-stop transaction, confirmed.
- Solscan: Flight `proxy_instruction` carrying Phoenix `place_position_conditional_order`. Phoenix's UI shows a stop about 5% under the mark.
- If SOL rises, each ratchet is one transaction: Phoenix `cancel_conditional_order`, then Flight `proxy_instruction`. The stop only moves up.

## 2. Auto-protect

Arm `auto_protect`, trail 500 bps. Same as step 1: one place-stop transaction for the SOL position.

## 3. Breakeven

Arm `breakeven` with a trigger at or under your current profit (for example 0.1%), so it fires. One stop transaction at your entry price (a ratchet if a stop is already there). Phoenix's UI shows the stop at your entry.

## 4. Bracket

Arm `bracket`, trail 500 bps, take-profit about 10% above the mark. One Flight `proxy_instruction` placing one conditional order with both legs. Phoenix's UI shows a stop under the mark and a take-profit above it.
- Failure case (refused, nothing on Solscan): a take-profit more than about 47% above the mark on a 10 USD position gives `notional cap: could fill … USDC, the cap is 15.00`.

## 5. Scale out

Arm `scale_out`, one level about 10% above the mark, 50%. One Flight `proxy_instruction` placing a take-profit leg for half the position.

## 6. Cross-market stop

Arm `cross`: reference BTC, `below`, a level above BTC's current mark (so it fires at once), action stop at a SOL price about 10% under the SOL mark. Fired, then one place-stop transaction.

## 7 to 10. Orders that close (reduce-only IOC)

These close part or all of the position, so run them last, in this order. Each one should fill, now that our builder is onboarded. `27M9Ac…` is both your trader account and the builder's, so the builder fee is paid from your account to itself. Note what Solscan shows for it; this hasn't been seen yet.

When a close is sent, Solscan shows Flight `proxy_instruction` carrying Phoenix `place_market_order` (reduce-only, IOC), and a SOL sell. The position shrinks and never flips short.

7. **Liquidation buffer**: `liquidation_buffer` with `min_margin_ratio` above your current ratio (`pao health 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`) and `trim_pct` 25. Expect one trim of about a quarter of the position.
8. **Funding guard**: `funding_guard`, `max_funding_bps_per_hour` 0, `sustain_minutes` 1, `close_pct` 25. It fires only if SOL longs are paying funding. If it stays armed after a few minutes, cancel it.
9. **Drawdown guard**: `drawdown_guard` with `max_loss_usdc` under your current loss. If you're in profit it can't fire: skip it. It closes every position on the trader.
10. **Time exit**: `time_exit` one minute ahead, `close_pct` 100. At that minute, one close of the rest of the position. Afterwards Phoenix shows no SOL position.

After the position is closed, any order you arm is refused with `no SOL position to reduce`. That's the failure case for this section.

## Afterwards

Run `flyctl secrets set --app ratchet-app RATCHET_LIVE=0`. Check that `/api/health` says `"mode":"shadow"`, then cancel any stop left in Phoenix's UI.
