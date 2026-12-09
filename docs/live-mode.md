# Live mode

Ratchet runs in shadow mode by default: every transaction is built and simulated against mainnet, and none is sent. Live mode sends the same transactions for real for the trader accounts you list, signed by each trader's Privy delegate wallet, which also pays the fees. Every other trader stays in shadow mode. The code is `crates/pao/src/live.rs` and the live path in `crates/pao/src/runtime/chain.rs`.

Sending goes through `landing::land`: a priority fee capped at 0.0005 SOL, a fresh blockhash, sign, send, confirm, and one retry if the blockhash expires. A transaction that might have landed is never sent again.

## Before turning it on: `pao live check`

The delegate wallet's Privy policy is deny-by-default and has never signed a real Phoenix order (issue #110). `pao live check` builds every kind of transaction live mode sends for the trader, and asks Privy to sign each one. Nothing is sent.

    PRIVY_APP_ID=cmxf12cji003k0hkzozft9byw ~/.bun/bin/2password run \
      --env "PRIVY_APP_SECRET=op://ywl4zds6jjefxqmey2u7nkdzke/ra6zidjxgvaqhf4kw2elyhowja/credential" \
      -- cargo run --bin pao -- live check 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh

Or on the Fly machine, where the secret is already set (not tried yet; if it says the Privy variables must be set, run it locally):

    flyctl ssh console --app ratchet-app -C "pao live check 27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"

It never creates a Privy wallet or policy. It reads the trader, finds its Privy wallet by external id, and stops unless that wallet is the trader's position authority. Then it uses the trader's position on the first live market it holds (or on `--symbol SUI`, say) and builds six transactions with live mode's own functions:

| Transaction | Sent for |
|---|---|
| place stop | trailing stop, auto-protect, breakeven, cross with a stop |
| ratchet stop (Phoenix cancel + Flight place) | a trailing stop moving, breakeven over an existing stop |
| place bracket | bracket |
| ratchet bracket (Phoenix cancel + Flight place) | bracket moving |
| place take-profit | scale out |
| reduce-only IOC close | time exit, cross close, drawdown guard, liquidation buffer, funding guard, backstops |

Stops and take-profits are built 30% from the mark, so none could trigger. For each transaction it prints:

- `live checks`: `live::market_orders`, the check live mode runs on the bytes before signing. It is Ratchet's Privy allowlist, exactly one signer, and every market order reduce-only and IOC.
- `simulation`: the bytes simulated as live mode simulates them (`runtime::simulate_live`).
- `limits`: `live::check_limits` on that simulation: allowlist, market, reduce-only and the notional cap, as the gate checks them. Not checked here: the in-flight check, which depends on what the server has sent.
- `Privy`: ALLOWED (signed, nothing sent) or REFUSED with Privy's message.
- `signature`: the signed bytes simulated with signature checks on. `verified by the RPC` means Privy signed exactly those bytes with the wallet's key.

It ends with `Privy signed N of 6. Nothing was sent.` and exits non-zero unless all six were signed.

A pass means the bytes live mode builds pass live mode's own checks and Privy's policy. Two things still differ from a real send. Landing adds a compute-unit-price instruction (Compute Budget, allowed by both checks). And the server finds the wallet in its own store (`keys/privy-<app>.json` on the Fly volume), while the check asks Privy.

How to read the results:

- **Privy REFUSED**: live mode can't send that kind. Fix the policy (`crates/pao/src/privy.rs`, `rules()`) before going live.
- **simulation FAILED `InvalidAccountForFee`** (or `AccountNotFound`): the delegate wallet pays the fees and holds no SOL. Send it about 0.04 SOL: each transaction costs a base fee plus at most 0.0005 SOL of priority fee, and on a trader that has never had a Phoenix stop, the first stop or take-profit also creates its conditional-orders account (3,680 bytes, 0.0193 SOL of rent).
- **close simulation FAILED `TraderCapabilityDenied`**: Phoenix refused the builder fee. Our builder was onboarded on 8 Dec (a deposit), so closes through it should fill and pay the fee. If you see this, check `pao fees`: it should say `onboarded: a fill can pay this builder`.
- **ratchet simulation FAILED** with no stop on the trader: expected, they cancel index 1, which is empty. Privy's answer still counts. (On a trader with no conditional-orders account yet, the ratchets create it first, and cancelling the empty index then passes.)
- **simulation FAILED `InvalidAccountData`** on a stop, bracket or take-profit, with `ConditionalOrderHeader. Size: 0` in the logs: the trader's conditional-orders account doesn't exist and nothing created it. Ratchet creates it in the same transaction when the trader read says it is missing.
- **close simulation FAILED `Custom 263`** (`AccountDuplicate`, "Trader accounts cannot be the same"): the trader account is the builder's own trader account, and the builder fee would be a transfer from the account to itself. Ratchet sends that account's orders with Flight's zero fee override, the only override `privy::check` allows.

Add `--logs` to print each simulation's program logs. `--sim-only` builds and simulates with the trader's position authority as signer and skips Privy, so it needs no Privy secret. `--symbol ETH` acts on that market's position.

Adding a live market: every live check reads the market's asset id, ticks and lots from Phoenix's metadata, so the code needs only `live::LIVE_SYMBOLS`. Before adding one, run `pao live check <trader> --sim-only --symbol <MARKET>` on a delegated trader that holds a position there and whose position authority holds SOL for fees. Every kind should simulate, and the limits should refuse only for that trader's own reasons: an existing stop on the same side, or the cap. ETH and SUI were added this way on 9 Dec. BNB, ZEC and LINK weren't: no sampled holder's delegate could pay fees.
- **limits REFUSE `notional cap: …`**: the position is too big for the cap, and live mode would refuse that kind.
- **no position on a live market** (or on `--symbol`'s): it builds for a 1-lot long there (SOL by default). Privy's answers still count, but live mode would refuse every send (`no SOL position to reduce`).

## Turning it on

Three environment variables, read when the server starts:

| Variable | Meaning |
|---|---|
| `RATCHET_LIVE_TRADERS` | Trader accounts, comma separated. Unset or empty: shadow mode everywhere. |
| `RATCHET_LIVE` | `0`, `false` or `off`: shadow mode everywhere, whatever the list says (the kill switch). |
| `RATCHET_LIVE_MAX_USDC` | The notional cap in USDC. Default 15. |
| `RATCHET_LIVE_ALL` | `1`: every trader is live, not only the list (the rollout). Off by default; the kill switch still wins. |

A trader that isn't an address, or a cap that isn't a positive number, stops the server from starting. Live mode also needs `PRIVY_APP_ID` and `PRIVY_APP_SECRET`. Without them the server prints `RATCHET_LIVE_TRADERS is set but Privy isn't …` and stays in shadow mode.

On Fly:

    flyctl secrets set --app ratchet-app RATCHET_LIVE_TRADERS=27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh

Setting a secret restarts the machine. Then:

    curl -s https://ratchet-app.teminife.com/api/health

Expect `"mode":"live"` and `"live_traders":["27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh"]`. The app shows the Live badge for this trader, and an order's response says `"live":true`.

## Simulate, and who may arm

Every order carries `simulate`. A simulated order is built and simulated exactly like a live one and never sent, for any trader; its transactions carry `"simulated": true` and the app says "simulated". A trader that isn't live (not listed, and `RATCHET_LIVE_ALL` off) always gets `simulate: true`, whatever the request says; the app shows the Simulate toggle on and locked with "Live trading is opening soon. Orders here are simulated." A live trader's orders default to live, and its owner can switch Simulate on.

Arming, cancelling and alert changes, a trader's alert stream, and its orders and order events need a sign-in of the wallet that owns the trader on chain:

- `POST /api/auth/challenge { owner }` returns a Sign In With Solana style message and an HMAC over it (server key, drawn at start). Nothing is stored.
- The wallet signs the message. `POST /api/auth/session { message, mac, signature }` checks the HMAC, the host, the 5-minute expiry, that the nonce is unused, and the ed25519 signature. Then it records the nonce as used and sets `ratchet_session`: an `HttpOnly; Secure; SameSite=Strict` cookie bound to the wallet, to the Origin that signed in and to the traders it owned then. The cookie is a token the server signs with the key in `keys/state/session.key` (made 0600 on first start), so a restart signs nobody out. It lasts 7 days and slides: a request it authorises more than an hour after it was signed gets a fresh 7-day cookie. However much it slides, it ends 30 days after the sign-in. Signing out records the session in `keys/state/signed-out`; if that file can't be read the server won't start. Challenges use a separate key drawn at each start, so a restart voids sign-ins in progress. Deleting `session.key` and restarting signs everyone out. Nothing is kept in the browser: the page renders the orders and transactions the server keeps (persisted across restarts) and says it is loading, not "no orders", until they arrive. When the owner's wallet is connected but holds no live sign-in, Open orders and Transactions ask to sign in again.
- `GET /api/auth/session` says who is signed in; `DELETE` signs out.
- At sign-in the wallet's trader accounts are read from chain: a wallet that owns none gets no session (403), and the session covers only those traders.
- Each request checks the cookie, that it comes from the same Origin, that the trader is one of the session's (no chain read otherwise), and that the trader's on-chain owner is still the signed-in wallet: read from chain for every change (arm, cancel, alerts, page settings), and at most 30 s earlier for a read. One sign-in covers every trader the wallet owned at sign-in. An owner change ends write access at once and read access within 30 s.
- CORS sends credentials only for the app's own host, `https://ratchet.teminife.com`, and pages on this machine.
- Non-owners get only a trader's marks on `/api/stream` and `/api/events`: no orders, steps or transactions. `/api/orders?trader=` is empty for them. `/api/trader/{trader}` still shows anyone the account's positions, which anyone can read from chain.
- The page is served with a Content-Security-Policy that runs scripts, styles and fonts from its own origin only (images also from `data:`, for wallet icons), connects only to its own origin, and can't be framed.
- A demo session has an unguessable id (128 random bits), which is its visitor's key: whoever holds it can watch the demo, arm simulated orders in it with `POST /api/demo/{session}/orders { symbol, kind, params }`, and register its alerts. Demo alert registrations have their own cap (50), so they can't use up the 200 kept for traders.

## Turning it off

Kill switch:

    flyctl secrets set --app ratchet-app RATCHET_LIVE=0

Or remove the list:

    flyctl secrets unset --app ratchet-app RATCHET_LIVE_TRADERS

Either one restarts the machine in shadow mode, and `/api/health` says `"mode":"shadow"`. To undo the kill switch: `flyctl secrets unset --app ratchet-app RATCHET_LIVE`.

Turning it off stops new sends only. Stops, brackets and take-profit legs already placed stay on Phoenix and can still fill: cancel them in Phoenix's UI. Armed orders survive the restart (see Restarts below) and resume in shadow mode, so cancel them in the app if you want them gone. Last resort: revoke the delegation in the app (one transaction you sign).

## What happens before a live send

For a listed trader, every transaction the runtime wants to send goes through these steps in order. Nothing is sent if any step fails.

1. The trader is read fresh from chain: its position, its stops and whether its conditional-orders account exists (a stop placed in Phoenix's own UI creates it). Every later step uses this read, not the one from when the order was armed.
2. A close is sized to this read. If it holds fewer lots on the close's side than the read the order sized it from (Phoenix's keeper, a stop or take-profit, or the trader reduced it first), a close of the whole position, like the backstop's, closes what is left; any other close is refused, because closing from the older read would close that part twice. A close of the whole position also cancels, in the same transaction and ahead of its IOC, each of the position's stops in this read that its mark has reached: Phoenix's keeper may be filling it right now. Whichever lands first, the two never both close the position: if the close lands first the stop is gone, so the keeper can't fire it, now or on a position opened later; if the keeper lands first the close takes only what is left (reduce-only), or is refused when nothing is. If the shadow simulation of that close fills less than all of it, it goes without the cancel, so the stop keeps protecting what it doesn't fill; and if the final simulation before signing finds the book has thinned since, so a close carrying the cancel would leave lots open, it isn't signed: the stop stays, and the backstop tries again 20 slots later. A partial close (cross, trim, guard, time exit, a scale-out chunk) is refused while one of the position's stops or take-profit legs in this read is crossed at its mark: the keeper may be filling it, and the two together would close more than the close's share, which reduce-only doesn't bound. So a scale-out's backstop first cancels each fired leg the keeper hasn't filled, in a transaction of its own, and closes the chunk from the read after that lands: the leg and the close can't both take it. A close for a position that has since gone flat and been opened again (Phoenix's position sequence number moved on between the order's read and this one) is refused whatever its size: the new position isn't the one it was for. A trailing stop's backstop remembers the sequence number of the position its stop protected and stops (`closed`) once the runtime reads another.
3. The usual shadow simulation must pass. The trader's position authority must be its Privy wallet.
   A ratchet cancels the stop it replaces only if that index is still one of the position's stops in this read. Otherwise (cancelled in Phoenix's UI, or filled) it places the new stop without a cancel, so it never cancels an order that took the index since.
4. The instructions are rebuilt with the Privy wallet as signer and fee payer. A stop (or a bracket) is sized in lots at the position in this read, not as 100% of the position when it fires, so it never fills more than the lots the notional cap was checked against, however the position grows.
5. `live::market_orders` and `live::conditional_orders` decode the bytes: Ratchet's Privy allowlist, one signer, every market order reduce-only and IOC, and every conditional order checked as below.
6. The exact transaction is simulated, reading the position after, the fill and the trader's conditional-orders account after. Alongside it, for a transaction that places a stop or take-profit, the market's mark is read from Phoenix's perp asset map on chain (not the feed's last tick). A read the RPC couldn't serve counts as a network failure, like a failed simulate call; a read it served without a mark (no perp asset map) is held back by the mark, below. Both happen again for the final transaction, right before Privy signs it, so every trigger is held against the mark on chain at signing: when a stop is first placed and on every later move (ratchet, breakeven, re-protect).
7. `live::check_limits`, then `Gate::send` checks everything again with the in-flight check. Only then does landing sign and send.

When the position changes under an armed order (each live re-read, every 2 s):

| Order | Grows | Shrinks | Closed | Flipped |
|---|---|---|---|---|
| Trailing stop (and auto-protect's) | The stop is placed again at its trigger, sized for the whole position, at most once per ratchet interval. The send goes through every check above, so a fill over the cap is refused and the order stops with the refusal. A stop the order took over (possibly 100% of the position) counts as covering the position it was armed on. | Nothing: Phoenix fills a stop only up to the position. | Done. A stop the order landed is cancelled first (see below); the trader's stop it took over stays on Phoenix. | Error, after the same cancel. |
| Scale-out | Nothing: each leg was checked against the cap when placed and fills at most its lots. | Once every unfired leg is seen on chain, they are cancelled and placed again in one transaction, scaled to the position, so the first to fire can't take more than its share. | Done, after its unfired legs still on chain are cancelled. | Error, after the same cancel. |
| Bracket, breakeven, cross stop | Not followed: the next placement (a bracket's ratchet) sizes at the position then. | Nothing. | Not followed. | Not followed. |

After a close or flip, an order cancels only what it placed: a trailing stop the stop it landed (at the index the read after landing found, with its trigger and no other leg), a scale-out its unfired legs (each at its trigger and size, take-profit only). The order stays open, saying it is cancelling, and sends the cancel at most once per ratchet interval (about 10 s) until a read no longer shows them; then it ends with `Its stop at X is cancelled` (or `Its legs are cancelled`). Before sending, the cancel is held against the fresh read: an order whose index now holds anything else (other legs, another size) is left out, and if none is left it is refused with `nothing to cancel: the SOL orders it placed are no longer on Phoenix as placed`. Auto-protect keeps a dropped position's trailing stop running until that cancel is done.

A transaction that only cancels passes the live gate on a flat, flipped or over-the-cap position. "Only cancels" is read from the bytes: no market order and no conditional order, so what the Privy allowlist leaves (Phoenix cancels, creating the conditional-orders account, the compute budget) can't fill. The simulation must leave the position as it was and fill nothing: `a transaction that only cancels moved the position from N to M lots in simulation`, `a transaction that only cancels could fill X USDC (filled Y in simulation), the cap is 15.00`.

## The limits and their refusal messages

Some orders are refused before anything is built. An order that moves a position's stop (trailing, bracket, breakeven, auto-protect, cross with a stop) isn't armed while another order moves it, or while the position has more than one stop on Phoenix (`This SOL position has 2 stops on Phoenix (#1 at 58.93, #4 at 58.5), placed in Phoenix's UI or by another app. Cancel all but one of them first: …`). It takes over a single stop, but it would move it next to the others. A trail under 0.1% (`trail_bps` under 10) isn't armed either: its stop would sit nearer the mark than a live stop may.

A refusal is logged (`live: not sent: …` in the Fly logs) and shows on the transaction in the app as `Live: not sent: <reason>`. Arming a live order waits for its first send (up to 45 s): the order is `placing` and is not listed until that send lands, then it is `armed` and shows in Open orders. If the first send is refused or fails, the arm answers 422 `couldn't place it: <reason>`, the order ends `not_placed` and is never listed; the attempt stays in the transactions. If a later send of a placed order (a ratchet) is refused or fails, the order ends in `error` with `stopped: a later send wasn't placed: <reason>. What it placed before stays on Phoenix`. Two exceptions wait and try again instead, like a send the network kept from going out (25 slots doubled per failure in a row, at most 64 times, and `error` after 30 minutes: `stopped after 30 minutes of trying again, the last time held back by the mark on chain: …`): a later send whose trigger the mark on chain refused (too near it, a mark more than 50 slots old, or none), before arming or right before signing, and one whose mark couldn't be read at signing. The order says `not sent, held back by the mark on chain: <reason>. Trying again` (a trailing stop: `the stop wasn't moved, held back by the mark on chain: …`). The mark moves, so the same send may pass on a later try. On a first send the same refusals still answer 422. A failed check before sending names Phoenix only when Phoenix's program log shows the failure; a transaction-level error (Ratchet's fee payer, the blockhash) says so instead. While a send is landing the order says it is waiting for the chain, and it names its stop on Phoenix only once the chain confirms it. The app keeps each trader's last 200 events (`GET /api/events?trader=`), so a reloaded page still shows them. The reasons are:

| Limit | Refusal message |
|---|---|
| Shadow simulation first | `the shadow simulation failed: <the simulation's error>` |
| Delegation | `the position authority … isn't the trader's Privy wallet …`, `no Privy wallet for …` |
| Fresh read | `couldn't read the trader: …` |
| Simulation of the exact transaction | `the simulation failed: …`, `couldn't simulate: …`, `couldn't read a blockhash: …` |
| Privy allowlist and one signer | `instruction N calls …, which no rule allows`, `instruction N is not one of …`, `a live transaction has exactly one signer` |
| Allowlist | `… is not a live trader` |
| Markets: SOL, BTC, ETH and SUI | `… is not a live market (only SOL, BTC, ETH, SUI)` |
| A position must exist, on the order's side | `no SOL position to reduce`, `the order is for a Long position but the account holds … lots` |
| Reduce-only, from the bytes | `reduce-only: a market order without the ReduceOnly flag`, `… that isn't immediate-or-cancel`, `reduce-only: a Bid order would grow a long position`, `reduce-only: a market order for N lots, the position M`, `reduce-only: the close is N lots, the position M` |
| Reduce-only, from the simulation | `the simulation didn't return the position after`, `reduce-only: the position would flip from … to … lots`, `reduce-only: the position would grow from … to … lots` |
| Conditional orders, from the bytes | `a conditional order for asset N in a SOL transaction (asset M)`, `a conditional order without a trigger`, `a conditional order's trigger direction doesn't match its leg`, `reduce-only: a conditional Bid order would grow the position`, `a conditional order executes at X for a trigger at Y: the limit is on the wrong side`, `a conditional order's rising trigger X is not above its falling one Y`, `a long's stop must sit at least 0.10% below the mark: its trigger is X ticks, the mark Y (0.05% below)` (and `above` for a long's take-profit, the other way for a short; 0.1% of the mark rounded up to whole ticks), `the mark on chain is N slots old (at most 50): too stale to check the order's triggers against`, `no mark price on chain to check the order's triggers against`, `reduce-only: a conditional order for N lots, the position M`, `notional cap: a conditional order sized as a percent of the position could fill more than the cap once the position grows` |
| Conditional orders, from the simulation (only when the transaction places one) | `the simulation didn't return the conditional orders after`, `reduce-only: a resting conditional order would grow the position`, `the conditional orders firing on a fall add up to N lots, the position M` (the same for a rise: stops and take-profits each have their own 100%) |
| A close sized from an older read | `the SOL position is N lots on chain, not the M this close was sized from: something else reduced it first; not closing from the older read` (a partial close), `the SOL position is flat on chain, not the M lots this close was sized from: something else closed it first; nothing left to close` |
| A position closed and opened again | `the SOL position on chain isn't the one this close was sized from: it was closed and another opened since; not closing the new one` |
| A partial close beside a crossed order | `the SOL position's stop at X ticks is crossed at the mark Y: Phoenix's keeper may be filling it now, and a partial close of N of M lots alongside could close more than its share; not sent` (or `take-profit leg`) |
| A close that cancels a stop, at signing | `refused to sign the final transaction: the close cancels the position's stop but would leave N of M lots open without it: its IOC fills short` |
| Notional cap (`RATCHET_LIVE_MAX_USDC`, default 15) | `notional cap: could fill X USDC, the cap is 15.00`, `notional cap: filled in simulation X USDC, the cap is 15.00` |
| One send in flight per trader (any kind) | `a send is already in flight for this trader` |
| An earlier send that may still land | `an earlier send <signature> may still land; nothing else is sent for this trader until it shows on chain or its blockhash expires` |

What Phoenix does with a leg bigger than the position, checked by simulation on mainnet (9 Dec, 27M9Ac, 16-lot SOL short, `mainnet_an_oversized_take_profit_leg`): it accepts the placement (a 960-lot take-profit on a 16-lot position) and, when the leg fires, fills only the position: the account ends flat, never flipped. So an oversized leg can't open a position, but on a ladder whose position shrank, the first leg to fire can close all of it.

A close with the cancel of its crossed stop, simulated on mainnet (9 Dec, 46SPub, 12,969-lot SOL short, stop #1 at 6312, `mainnet_a_backstop_close_cancels_its_crossed_stop_and_closes`): the cancel and the IOC pass together, the stop is inactive after and the position flat. A second cancel of the same stop in one transaction passes too: Phoenix ignores a cancel of a stop that is gone, so a close whose stop the keeper fired first still closes what is left.

Stop numbering: a stop's index is its slot in the conditional-orders account, and slot 0 is never used (Phoenix's `can_fit_raw_index` refuses 0). Checked on recorded bytes (4jFc9m's stop is slot 1, read as index 1) and by simulating a cancel of the index Ratchet read on mainnet (46SPub, 9 Dec): that slot was inactive after.

How the notional bound is worked out: a close is lots × mark × 1.01. A stop or bracket is the whole position × its highest trigger × 1.02. Take-profit legs are the sum of the legs × 1.02. So the cap applies to stops too: on a 10 USD position, a bracket whose take-profit sits more than about 47% above the mark is refused (10 × 1.47 × 1.02 is just over 15).

If landing fails after the gate passed, the transaction shows `Live: <error>`. The status is `failed` when nothing landed: the RPC provably didn't forward it, or the blockhash expired twice (`blockhash expired twice without landing: …`). Only two answers prove the RPC didn't forward a transaction: the connection failed before the request was written, or the RPC's preflight refused it (JSON-RPC -32002, simulation failed, or -32003, signature check failed). Any other answer (an unhealthy node, a rate limit, a proxy's error, a timeout) may come after forwarding, so landing settles it by signature status and never sends again. The status is `sent` when no status came back in time (`… has no status yet and may still land; not resending`). Then the trader gets nothing else until that signature shows on chain or its blockhash expires, across restarts too. Landing runs off the runtime loop: while it runs, the order shows a `sending` step. After a send, the runtime reads the position from chain rather than from the simulation. When a stop or bracket lands, the order's next ratchet replaces the stop that landed (found in that read by its trigger), not the stop the trader had when the order was armed. A send that may still land (`sent`) is not reported to its order as failed: the order waits rather than act again. Once the chain settles it (checked every 2 s), the order hears as if it had just landed or failed: a stop that landed late is the one its next ratchet replaces. If the read after a stop landed fails, the read is retried on every tick and the order's placements wait (`waiting to read the stop that landed from chain`) until a read finds the stop, so a ratchet never cancels by an index from before. While a live trader has armed orders, the runtime reads it from chain again every 2 s, so a backstop never closes what Phoenix's keeper already filled, and a simulated fill is never counted as closed for a live trader.

## Restarts

Every deploy restarts the server, and Fly can restart the machine on its own. What the server knows is kept in one SQLite database, `keys/state/ratchet.db` on the Fly volume (`/app/keys/state`), in WAL mode with `synchronous=FULL` and foreign keys on. Schema changes are numbered migrations recorded in its `migrations` table. A committed transaction survives a crash or power cut; an uncommitted one leaves nothing.

| Table | What |
|---|---|
| `orders` | Every order, armed and finished: its view (kind, params, state, detail) and its machine's runtime state (`memory`): a trailing stop's best mark and backstop closes, a funding guard's clock and closes, a liquidation buffer's trims, a scale-out's basis, fired levels and legs on chain |
| `pending_sends` | Each live send that may still land: its signature, its blockhash's last valid block height and the order that sent it |
| `events` | Each trader's events (`GET /api/events`); only the last 200 per trader are kept, trimmed on every insert |
| `alerts` | Each trader's alert registration (webhook, Telegram chat, the token's SHA-256, never the token, and the owner wallet that registered it). Demo sessions' aren't kept. On startup, a registration saved before owner auth (no owner recorded) is dropped, and so is one whose trader's owner on chain is no longer the wallet that registered it; `/api/health` `persist_problems` says how many. The trader's owner can replace or remove its registration without the token; reading it or test-firing still needs the token |
| `live_sends` | Unused: the old hourly send cap's window, kept so no migration is needed |

Before a live transaction goes to the RPC, the gate's ticket commits its signature to `pending_sends` together with the sending order's state, in one transaction; if that fails, nothing is sent. The live gate clears the record when landing ends with a known result, or when the chain later settles a send that may still land. Nothing else removes it: a restart in shadow mode (kill switch on) keeps it for the next live run.

**From the JSON files.** On the first start of this version, `runtime.json`, `pending.json`, `alerts.json` and `events/` are imported in one transaction (the last 200 events per trader; plaintext alert tokens are hashed), then renamed `*.migrated`. Every start rewrites `alerts.json.migrated` (and `alerts.json`, if it is still there) with hashes in place of any plaintext token, so no working token stays on the volume. A file that doesn't parse is moved aside as `<file>.corrupt-<unix ms>` and listed in `persist_problems`; if it was `pending.json` (or, from before it existed, `runtime.json`), pending sends count as unknown. The import runs once: files put back later are ignored.

On startup:

1. The live gate reads `pending_sends`. Each send that may still land holds its trader: nothing is sent for it until the chain shows the signature or its blockhash expires (checked every 2 s, and before any send). That send is never sent again. If pending sends are unknown, the gate sends nothing at all for 3 minutes after startup (`the record of live sends that may still land was missing or unreadable at startup; …`): longer than a blockhash stays valid, so whatever it held has landed or expired by then. They are unknown on a new or replaced volume (no database and no JSON files), after the database was restored from the Litestream replica (`deploy/fly/start.sh` leaves `ratchet.db.restored`), when the database couldn't be opened (moved aside as `ratchet.db.corrupt-<unix ms>`, reported), and when an imported `pending.json` didn't parse. A saved signature that doesn't parse can't be checked on chain: it is reported in `persist_problems`, dropped, and the gate waits the same 3 minutes.
2. Each armed order waits (`resuming after a restart: …`) until its trader has no send pending, then is armed again from a fresh read of the trader from chain, with its order id, creation time and saved machine state. A `resumed` step marks it. A trailing stop arms from the better of its saved best mark and the current mark, so its stop never loosens across a restart, and keeps Phoenix's stop if it is tighter. An order that can't be armed again (the position is gone) ends in error, `couldn't resume after a restart: …`. Orders resume oldest first under the one-order-per-stop rule. An order the rule blocks (an older order drives its stop, or its position has more than one stop on Phoenix) keeps waiting, `resuming after a restart: <why>; trying again`, and is armed once the other order ends or the extra stops are cancelled. Cancel it to stop waiting.
3. An order that had already fired when the server stopped isn't armed again: it could act twice. It ends in error with that reason.
4. A scale-out resumes from its saved state: chunks sized from the position it was armed on, fired levels never fire again, and legs already on Phoenix aren't placed again. A scale-out saved by an earlier version (no saved state) ends in error: check Phoenix and arm it again.

## What to watch

- **Transactions tab**: live transactions are marked Live, with a Solscan link and a status (`sent`, `confirmed`, `finalized`, `failed`). A refused one shows its reason.
- **Solscan**: the trader https://solscan.io/account/27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh. Every live transaction is signed and paid for by the Privy delegate wallet, not your wallet.
- **Phoenix UI**: the position and its stops.
- **Fly logs**: `flyctl logs --app ratchet-app`. Look for `live: not sent: …` and `live: landing failed: …`.
- **The delegate wallet's SOL**: `DfpXHBRdaejDj1ybZGwujFuAbpZ2EYA1KUP4gJ8qhuHP` pays every fee. Keep about 0.02 SOL in it.
- **Position authority**: a Phoenix deposit or Phoenix's one-click trading sets the position authority back to your own wallet. Every live send is then refused (`the position authority … isn't the trader's Privy wallet …`) until you press Enable trading again.
- **Anything unexpected**: kill switch first, look second.
