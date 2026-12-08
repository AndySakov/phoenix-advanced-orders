# Live mode

Ratchet runs in shadow mode by default: every transaction is built and simulated against mainnet, and none is sent. Live mode sends the same transactions for real, signed by the trader's Privy delegate wallet, but only for the trader accounts you list, and only within the limits below. Every other trader stays in shadow mode.

The [live] PR implements the switches and guards below. This page follows the shared live-mode contract. If the [live] PR differs from it, the PR is right.

## Before turning it on: `pao live check`

Each trader's Privy wallet runs a deny-by-default policy, and it has never signed a real Phoenix order (issue #110). Before going live, check that Privy will sign every kind of transaction the runtime sends for the trader:

    PRIVY_APP_ID=cmxf12cji003k0hkzozft9byw ~/.bun/bin/2password run \
      --env "PRIVY_APP_SECRET=op://ywl4zds6jjefxqmey2u7nkdzke/ra6zidjxgvaqhf4kw2elyhowja/credential" \
      -- cargo run --bin pao -- live check 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh

Or on the Fly machine, where the secret is already set:

    flyctl ssh console --app ratchet-app -C "pao live check 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"

It never creates a wallet or a policy, and it never sends. It reads the trader, finds its Privy wallet (by external id), checks that the wallet is the trader's position authority, then builds six transactions on the trader's SOL or BTC position, with the delegate wallet as signer and fee payer. These are the transactions live mode sends:

| Transaction | Instructions | Sent by |
|---|---|---|
| place stop | Compute Budget, Flight `proxy_instruction` (Phoenix `place_position_conditional_order`) | trailing stop, auto-protect, breakeven, cross with a stop |
| ratchet stop | Compute Budget, Phoenix `cancel_conditional_order`, Flight `proxy_instruction` | trailing stop moving up, breakeven, bracket moving |
| cancel stop | Compute Budget, Phoenix `cancel_conditional_order` | stop removal |
| place bracket | Compute Budget, Flight `proxy_instruction` (both legs) | bracket |
| place take-profit | Compute Budget, Flight `proxy_instruction` | scale out |
| reduce-only IOC close | Compute Budget, Flight `proxy_instruction` (Phoenix `place_market_order`, reduce-only) | time exit, cross close, drawdown guard, liquidation buffer, funding guard, any backstop |

Stops are built 30% away from the mark, so none of them could trigger. For each transaction it prints:

- `local check`: Ratchet's own allowlist (`privy::check`), the same check that runs before Privy is asked in the app.
- `simulation`: the unsigned bytes simulated on mainnet.
- `Privy`: ALLOWED (Privy signed, nothing sent) or REFUSED with Privy's message.
- `signature`: the signed bytes simulated with signature checks on. "verified by the RPC" means Privy signed exactly those bytes with the wallet's key.

It ends with `Privy allowed N of 6. Nothing was sent.` and exits non-zero unless all six were allowed.

How to read the results:

- **Privy REFUSED** on any transaction: live mode can't send that kind. Fix the policy (`crates/pao/src/privy.rs`, `rules()`) before going live.
- **simulation FAILED `InvalidAccountForFee`** (or `AccountNotFound`): the delegate wallet holds no SOL to pay fees. The [privy] proof already saw this. Live mode needs the fee payer funded, or a different fee payer (the [live] PR decides which).
- **close simulation FAILED `TraderCapabilityDenied`**: Phoenix hasn't onboarded our Flight builder's trader account, so any fill that pays a builder fee is refused. Live mode simulates first and won't send a failing close, so every close-based kind (time exit, cross close, drawdown guard, liquidation buffer, funding guard) will be refused until the builder is onboarded. Placing a stop doesn't fill anything, so it isn't refused for this. Whether Phoenix's keeper fill of a triggered stop is affected is not known yet.
- **cancel and ratchet simulation FAILED** when no stop is on the trader: expected. They target index 1, which is empty. Privy's answer still counts.
- **no SOL or BTC position**: it builds for a 1-lot SOL long. Privy's answers are still valid, but the simulations don't show your real position.

## Turning it on

Live mode is on only when `RATCHET_LIVE_TRADERS` lists trader accounts (comma separated) and `RATCHET_LIVE` is not `0`. On Fly:

    flyctl secrets set --app ratchet-app RATCHET_LIVE_TRADERS=27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh

Setting a secret restarts the machine. Check it took:

    curl -s https://ratchet-app.teminife.com/api/health

Expect `"mode":"live"` and `"live_traders":["27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"]`. The trader page (`/api/trader/<trader>`) shows `"live":true`, and the app shows a Live badge on the header and on the account.

## Turning it off

Kill switch, fastest:

    flyctl secrets set --app ratchet-app RATCHET_LIVE=0

Or remove the allowlist:

    flyctl secrets unset --app ratchet-app RATCHET_LIVE_TRADERS

Either one restarts the machine in shadow mode everywhere. `/api/health` says `"mode":"shadow"`. To turn live mode back on after the kill switch, `flyctl secrets unset --app ratchet-app RATCHET_LIVE`.

Turning it off stops new sends. It does not remove what is already on chain: native stops, brackets and take-profit legs that Ratchet placed stay on Phoenix and can still fill. Cancel them in Phoenix's UI if you don't want them. The app keeps armed orders in memory, so a restart also forgets the armed orders themselves.

Last resort: revoke the delegation in the app (one transaction you sign). Without it, the Privy wallet can't act on the trader at all.

## The limits

The [live] PR checks all of these right before each send. If any check fails, the transaction is not sent, and the reason is logged and shown in the Transactions tab (`refused`).

- **Allowlist**: only traders in `RATCHET_LIVE_TRADERS`. Everyone else stays in shadow mode, and the RPC client still asserts it never calls `sendTransaction` for them.
- **Simulate first**: a transaction is sent only if its simulation passes.
- **Reduce-only**: a transaction may shrink or close an existing position, or place, move or cancel a stop. It may never open or grow a position. Both the instruction flags and the position after the simulation are checked.
- **Notional cap**: refuses anything whose fill could exceed 15 USDC. Override with `RATCHET_LIVE_MAX_USDC`.
- **Markets**: SOL and BTC only.
- **One close in flight** per trader at a time.
- **Rate limit**: at most 30 sends per hour per trader.
- **Landing**: a capped priority fee (at most 0.0005 SOL per transaction), a fresh blockhash, and one retry on blockhash expiry. It never resends a transaction whose signature might have landed.
- **Privy policy**: the delegate wallet signs only Compute Budget, Flight `proxy_instruction` carrying a Phoenix placement, and Phoenix's stop cancel and conditional-orders-account creation. Everything else is refused on Privy's side, whatever the app asks.

## What to watch

- **Transactions tab**: every live transaction is marked Live, with a Solscan link and a status (`sent`, `confirmed`, `finalized`, `failed`). A refused one shows why.
- **Solscan for the trader**: https://solscan.io/account/27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh. Every live transaction's signer is the Privy delegate wallet, not your wallet.
- **Phoenix UI**: your position and its stops. A stop Ratchet placed should show up there as a native stop.
- **Fly logs**: `flyctl logs --app ratchet-app`. Refusals and send results are logged there.
- **The delegate wallet's SOL**, if it pays fees: each transaction costs a base fee plus the priority fee, and a first stop may pay rent for the conditional orders account.
- **Anything unexpected**: kill switch first, look second.
