# Ratchet: smart orders for Phoenix

Phoenix has eight order types. Pro traders need more. Ratchet adds trailing stops, cross-market
orders, brackets, time exits, scale-outs and liquidation guards to Phoenix perps, placed through
Flight so each fill earns a builder fee, and signed by a delegated key that can trade but can't
withdraw. Built for the Solana Foundation Perps & Prediction Markets hackathon.

- Site: https://ratchet.teminife.com
- App: https://ratchet-app.teminife.com
- Pitch video: https://ratchet.teminife.com/pitch
- Technical demo: https://ratchet.teminife.com/demo

The repo and the `pao` binary keep the working name, Phoenix Advanced Orders.

Everything here runs in **shadow mode**: the engine builds the exact transactions it would
send and runs them through `simulateTransaction` against mainnet, against real traders'
accounts and the live book. Nothing is ever sent. See [Safety](#safety).

## The problem

Phoenix already has market, limit, IOC, post-only, reduce-only, TP/SL on a position or a
resting order, TWAP (the Flicker program) and scaled ladders (`PlaceMultiLimitOrderV2`).
It has two gaps traders ask for:

- **No trailing stop.** A conditional leg is a fixed `trigger_price` plus `execution_price`
  (`phoenix-rise-accounts-0.17.0/src/conditional_orders.rs`). Nothing in the 0.17.0 crates
  trails.
- **No trigger on another market.** Each conditional order holds one `asset_id` and fires on
  that market's own mark. "Close my SOL long if BTC drops below X" can't be expressed.

## What it does

**Trailing stop** (`crates/pao/src/trailing.rs`). The engine watches the mark and ratchets a
*native* Phoenix position stop behind the high-water mark: cancel the old stop and place
the new one, Flight-wrapped, in one transaction. Phoenix's keeper still executes the stop,
so if our engine dies, the last stop stays live, and it shows in Phoenix's own positions
table. Integer ticks, long and short, trail in bps or ticks, rounded away from the mark,
a minimum step and a rate limit per ratchet, never loosens. A stop that would already be
through the mark (after a rate-limited stretch) is not placed: the engine exits with a
reduce-only IOC instead (`Breached`).

**Keeper backstop.** After the stop crosses, the engine waits 20 slots (about 4-5 s,
`--backstop-slots`), re-reads the position and closes whatever the keeper left with a
reduce-only IOC sized to that read. Live, the send reads the chain again and closes what is
left then, and cancels the crossed native stop in the same transaction, so the keeper's fill
and the close can't both land: whichever is first, the other finds nothing to close. The
backstop is tied to the position its stop protected (Phoenix's position sequence number): a
position opened after the stop filled is left alone.

**Cross-market conditional** (`crates/pao/src/cross.rs`). One market's mark acts on a
position in another: close a percentage with a Flight-wrapped reduce-only IOC, or place a
native stop on the target (a full close if the stop is already through the target's mark).
It fires exactly once per order through the vendored `triggers::Book`. The first position
read after the firing fixes how much the action leaves. One close is out at a time: each
waits for the previous one to settle, and is sized from a read taken at or after the slot it
settled at, down to that fixed amount. So a retry after a partial fill, or a read taken
while a close is still in flight, can't close more than asked.

That guard matters: **Phoenix does not dedupe orders by `client_order_id`**. In simulation,
the same 905-lot IOC with the same client order id, sent twice in one transaction, filled
twice and left 1 lot of a 1,811-lot long. Reduce-only only stops a flip.

**Session-aware exit** (`crates/pao/src/session.rs`). For equity perps: flatten the position
a set lead (say 15 minutes) before the market leaves regular trading. Phoenix's public
calendar endpoint (`/v1/market/{symbol}/next-market-calendar-transition`) gives the state,
`open` or `afterHours`, and the next transition. The exit fires once per open-to-after-hours
transition, with a client order id derived from it. On `us_equities_extended` that is
Friday 20:00 ET, plus holiday overrides; the overnight, pre-market, cash and post-market
sessions all count as open.

**Bracket** (`crates/pao/src/orders/bracket.rs`). A trailing stop and a fixed take-profit as
**one native Phoenix position conditional order**: its less-than and greater-than legs, sized
together at 100% (for a long the less-than leg is the stop; a short is the mirror). Each
ratchet cancels and re-places the order, Flight-wrapped, in one transaction, carrying the
take-profit unchanged. When the keeper fires either leg, Phoenix retires the other leg itself
(seen in simulation, below); the backstop then closes what is left, and the engine cancels any
leg still active once the position is flat. It refuses a take-profit at or through the mark,
or not beyond the stop, and never loosens a tighter stop the trader already has.

**Time exit** (`crates/pao/src/orders/time_exit.rs`). Close a percentage of a position,
reduce-only, at a wall-clock time, once. The client order id is derived from the order and
the time. Since Phoenix doesn't dedupe by client order id, "once" is the engine's job: the
first position read after the firing fixes how much the exit leaves, one close is out at a
time, and a retry is sized only from a read taken after the last close settled. In the
runtime its clock is the mark's arrival time, so a replay fires it at the recorded moment.

Every firing is replayable: marks are recorded through OmniMarket's `det` runtime (vendored),
and a recording replays to the same steps, slot for slot.

## Delegated position authority

Phoenix's `DelegateTrader` sets a trader account's `position_authority`. Only the owner
wallet can set it, and setting it back to the wallet revokes it. The position authority can
place and cancel orders, including conditional orders and Flight-wrapped orders. Phoenix's
docs suggest exactly this pattern: an embedded wallet as position authority for one-click
trading, with withdrawals kept on the user's wallet. 15,202 of 74,439 trader accounts on
mainnet had a position authority other than the owner on 2026-12-05.

Verified by simulation against real delegated traders:
- the position authority can send a reduce-only market order, Flight-wrapped or not;
- it can cancel and re-place conditional orders, on cross and isolated subaccounts;
- a key the trader didn't delegate to gets `IncorrectAuthority` from Phoenix;
- **the position authority can't withdraw.** On five delegated traders (cross and isolated),
  `WithdrawFunds` signed by the position authority fails with `IncorrectAuthority`, into its
  own token account or the owner's. The same request signed by the owner succeeds on four;
  the fifth has no free collateral (`MarginInsufficientCollateral`). Run it with
  `withdraw <trader_account> [usdc]`; saved runs are in `data/shadow/withdraw-denied-*.txt`.

**Not verified by us:** other ways collateral could move under a position authority's
signature: `TransferCollateral` between subaccounts, and native swaps (Phoenix has an
account preference, `DisablePositionAuthoritySwap`, to turn those off).

## Business model: Flight builder fees

Every placement goes through Flight's `proxy_instruction` with our builder code, at
**5 bps**. Market orders pay the builder in the same transaction. Conditional fills (our
ratcheted stops, when the keeper fires them) pay as a pending payment, sent T+1 and claimed
by the builder. A ratchet itself earns nothing: only the stop's final fill does. A trailing
stop keeps a position under a Flight-routed stop until it exits, and the cross-market close
is a market order that pays directly.

Measured in simulation with a registered builder's public key standing in for ours: closing
1,811 SOL lots for 1,042,411,600 quote lots with a Phoenix fee of 328,360 paid the builder
521,041 quote lots, which is `floor(0.0005 × (1,042,411,600 − 328,360))`. The fee is
5 bps of proceeds after Phoenix's fee, not of gross notional.

**Our builder is registered:** `FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8`, Temi's
wallet, at 5 bps.
- Temi registered it on 2026-12-06 through `pao register-page` (below), from his own wallet.
  Signature `3qQYKMNJ…RRE9LN`, 10,166,360 lamports: two accounts' rent plus a fee that
  includes a priority fee Phantom added.
- Read back from chain: `builder_state` is owned by Flight and holds fee_bps 5, and the
  builder's trader account is at pda 0.
- Flight wrapping uses it by default, and placing or ratcheting a stop through it works.

**It collects fees since 2026-12-08.**
- `register_trader` creates a trader account without Phoenix's `CAN_DEPOSIT` capability,
  which only Phoenix's onboarding sets. Until then a Flight fill that paid the builder failed
  in simulation with `Trader(CapabilityDenied)`, at the fee deposit.
- Phoenix onboarded our builder on 2026-12-08 (a deposit): `pao fees` reads `CAN_DEPOSIT true`, and a
  close through our builder fills and pays the builder fee in simulation. Details are in
  `PROGRESS.md`.

## Signing: production design and the demo key

Production (built with Privy; see `docs/progress/privy.md`; nothing is sent tonight):

```
User wallet (Phantom), signs once:
  DelegateTrader(trader_account -> app key)
  UpdateTraderPreferenceBits(DisablePositionAuthoritySwap)
        |
        v
Per-user app key = Privy server wallet, holds 0 SOL, policy attached
        | signs only: Flight proxy_instruction (order placement)
        |             Phoenix cancels / create_conditional_orders_account
        v
App fee-payer key (ours, a little SOL) pays tx fees and conditional-account rent
```

- One Privy wallet per user, so a compromise reaches one user.
- A Privy policy (default deny, every instruction checked) allows only Compute Budget,
  Flight, and Phoenix's `cancel_conditional_order` and `create_conditional_orders_account`.
  Phoenix is matched on Privy by program id and discriminator with exact args; Flight by
  program id only, because Privy decodes instruction data only against an Anchor IDL and
  `proxy_instruction` carries raw Phoenix bytes. Ratchet checks the Flight discriminator
  itself before asking Privy to sign. Tested on Privy: it refuses a system transfer and a
  Phoenix withdraw, and signs a Flight placement and a stop cancel (`pao privy proof`).
- A separate fee payer, so the delegate key holds no SOL.
- `DisablePositionAuthoritySwap` stops the delegate converting the user's SOL collateral.

What the policy can't enforce: anything inside the Flight-wrapped order (market, side,
size, price limit, reduce-only). A compromised server could still trade badly. Mitigations:
per-user keys, an engine that only sends reduce-only orders (both order types only reduce),
optionally delegating only a capped isolated subaccount, and one-transaction revoke by the
user.

The demo uses a **local keypair** as the delegate (`keys/delegate.json`, git-ignored,
generated on first use, holds nothing, never signs). Shadow runs sign as the real traders'
own position authorities, with signature checks off in simulation.

## How to run

Rust 1.98.1. No keys or accounts needed. Network commands use public mainnet RPC; set `RPC`
to use another endpoint.

```sh
cargo build --release
cargo test            # offline: every test reads fixtures in data/
```

The binaries are `pao`, `marks`, `scout`, `shadow`, `register` and `withdraw`: run each as
`cargo run --release --bin <name> -- <args>` from the repo root (they read `data/`).

**Marks**

```sh
marks record <seconds> <out.det> [SYMBOL...]   # record Phoenix's live mark prices
marks replay <file.det>                        # replay a recording through the same core
marks dump <file.det>                          # print every record
```

Recordings in `data/marks/`: `sol-btc-60s.det` and `sol-btc-600s.det` (10 minutes, SOL
56.32 up to 57.07 and back to 56.43).

**Scout** (read-only)

```sh
scout exchange [dir]             # save /v1/exchange and the snapshot (default data/exchange)
scout traders <SYMBOL> [max]     # delegated traders holding a position in SYMBOL
scout stops <SYMBOL> [max]       # those traders' active native conditional orders
scout builders                   # registered Flight builders
```

**Shadow** (simulate against real traders; nothing is signed or sent)

```sh
shadow close   <trader_account> <SYMBOL> <mark|live> [percent]
shadow ratchet <trader_account> <SYMBOL> <trail_bps> <mark|live>
shadow replay  <trader_account> <SYMBOL> <recording.det> <trail_bps> [--backstop-slots N]
shadow cross   <trader_account> <TARGET> <REF> <below|above> <level> <recording.det> <close PCT | stop PRICE>
shadow session <trader_account> <SYMBOL> <lead_minutes> [--rehearse]
shadow bracket <trader_account> <SYMBOL> <trail_bps> <take_profit> <mark|live>
shadow time-exit <trader_account> <SYMBOL> <now|UNIX_MS> [close_pct]
```

- `close`: the reduce-only IOC that closes `percent` of the position, simulated unwrapped
  and Flight-wrapped, signed by the real position authority and by our local delegate.
- `ratchet`: arm a trailing stop at the mark and replace the trader's live native stop with
  it, then decode the conditional-orders account as the simulation left it.
- `replay`: a trailing stop over recorded marks, simulating each step's transaction, then
  the keeper backstop.
- `cross`: a cross-market order over recorded marks; at the firing it reads the trader's
  target position and simulates the action, then feeds the simulated post-state back in.
- `session`: reads the calendar endpoint and, if the exit fires now, simulates a
  reduce-only close of the whole position at the live mark. `--rehearse` replaces the
  endpoint's answer with "open, after hours in `lead_minutes`" so it fires now (the
  position, mark and simulation stay real); outside the window it prints when it would fire.
- `bracket`: arm a bracket at the mark and replace the trader's live stop with the two-leg
  order, then decode both legs from the post-state. A second simulation (the keeper
  rehearsal) places the take-profit leg through the mark and runs `ExecuteConditionalOrders`
  for it as Phoenix's market authority, with signature checks off.
- `time-exit`: if the time has come, simulate the reduce-only close of `close_pct` with the
  exit's client order id, feed the simulated position back until the exit is done, and show
  that a second clock read doesn't fire it again.

Flight transactions name our builder by default. Add `--stand-in-builder` to any shadow
command to name someone else's onboarded builder's public key instead. Before Phoenix
onboarded ours on 2026-12-08, that was the way to see a fill pay the builder fee.

Examples (traders and positions change; saved outputs are in `data/shadow/`):

```sh
cargo run --release --bin shadow -- replay EZZecoTQipPxYw6Ub2dN2G74oa6pgkNAzYZK75isqhCq SOL data/marks/sol-btc-600s.det 80 --stand-in-builder
cargo run --release --bin shadow -- cross EZZecoTQipPxYw6Ub2dN2G74oa6pgkNAzYZK75isqhCq SOL BTC below 45700 data/marks/sol-btc-600s.det close 50 --stand-in-builder
```

**Register** (simulation only)

```sh
cargo run --release --bin register   # what registering our key as a 5 bps builder needs
```

**Register page** (you sign in your own wallet; this process sends nothing)

```sh
cargo run --release --bin pao -- register-page [--port 8399]   # serve http://127.0.0.1:8399
cargo run --release --bin pao -- register-page --check <PUBKEY> # print the review, no server
```

It registers the connected wallet as a Flight builder at 5 bps. The page and its server
listen on 127.0.0.1 only and never see a key:

1. The page finds Phantom, Solflare or any other wallet that implements the Wallet Standard,
   and reads the connected public key.
2. The server builds `register_trader` (1 position, pda 0, sub 0) and `register_builder`
   (5 bps), with that key as payer, trader and builder authority and a fresh blockhash.
   It then simulates those exact bytes against mainnet, with signature checks off and the
   blockhash kept.
3. The page lists every instruction by program and name, the accounts it creates, the
   lamports leaving the wallet (rent plus network fee) and the simulation result.
   **Signing is offered only if all of these hold:**
   - The transaction is byte for byte the registration for that key, as written out by
     hand in `register::pinned_instructions`: program and account constants, PDA seeds
     and instruction data, so the comparison doesn't trust the SDK that built it.
   - The simulation succeeds and invokes nothing but Phoenix, Flight and the System
     program.
   - It creates exactly the trader account and `builder_state`, with fee_bps 5, each
     holding exactly `getMinimumBalanceForRentExemption` for its size.
   - The lamports leaving the wallet equal that rent plus `getFeeForMessage`.
   It refuses a wallet that is already a builder or already has a trader account at pda 0
   (`Executor` expects the builder's account there).
4. "Sign and send" hands the transaction to the wallet, where you approve it. The page then
   shows the signature and a Solscan link. It reads the transaction and `builder_state`
   back from chain until `builder_state` exists, is owned by Flight and holds fee_bps 5.
   It flags anything the landed transaction did beyond what was reviewed: ComputeBudget
   (a priority fee), Lighthouse (Phantom's transaction guard), any other program, and
   more lamports out than reviewed.

The server only answers pages served from `127.0.0.1:<port>`: it checks the Host header,
and the Origin header on POST. Open it at 127.0.0.1: `localhost` gets 403. Your wallet
may add a priority fee, and Phantom may add Lighthouse guard instructions. Both appear on
the wallet's approval screen, and the page reports the amount that landed. Saved `--check` runs: `data/shadow/register-page-check-*.txt`.

**Withdraw** (simulation only)

```sh
cargo run --release --bin withdraw -- <trader_account> [usdc]   # position authority vs owner
```

### Demo CLI

`pao demo` shows a real trader's position, the armed orders, each ratchet or trigger step
and the simulated transaction for it, as it happens: from a recording paced by its
arrival times, or from the live feed.

```
pao demo <trader> <SYMBOL> [--trail BPS] [--cross "REF below|above LEVEL close PCT|stop PRICE"]...
         (--replay <file.det> [--speed N] | --live <secs>) [--stand-in-builder] [--backstop-slots N]
```

Recipe:

```
cargo build --release
./target/release/marks record 240 data/marks/fresh.det SOL BTC
./target/release/scout stops SOL        # a delegated long or short with a live native stop
./target/release/pao demo <trader> SOL --trail 20 --cross "BTC above <level> close 50" \
    --replay data/marks/fresh.det --speed 4 --stand-in-builder
```

Each simulation runs against the account and book as they are now, so record marks just
before a demo: a replay of older marks prices its closes away from the book and shows "no
fill". The shown position moves by the lots that filled.

`--stand-in-builder` was there because our builder couldn't collect fees until Phoenix
onboarded its trader account (done 2026-12-08). Two saved runs, from before that, over `data/marks/sol-btc-fresh-600s.det` (recorded
2026-12-06) show the difference on the same 482-lot long:
- `data/shadow/demo-replay-4jFc9m-stand-in.txt`: 3 transactions, 0 failed, 482 lots to 0,
  builder fees 0.1487 USDC.
- `data/shadow/demo-replay-4jFc9m-ours.txt`: the Flight-wrapped ratchet succeeds, and every
  fee-paying close fails with `TraderCapabilityDenied`.

### App server

`pao app` serves Ratchet, the app (its JSON API and its UI from `crates/pao/web/`) on this machine, in
shadow mode: every transaction is simulated against mainnet and nothing is sent from it.
Delegate and revoke return an unsigned transaction for the user's own wallet to sign.

```
pao app [--port 8400] [--bind 127.0.0.1] [--web DIR] [--public-host NAME]...
```

By default it answers only to `127.0.0.1:<port>` and `localhost:<port>`. Behind a
Cloudflare Tunnel, pass the public name: `pao app --public-host ratchet-app.teminife.com`. Pages
on `https://ratchet.teminife.com`, each public host and localhost may call it from a browser;
a state-changing request from any other site is refused. The GitHub Pages build
(`https://andysakov.github.io`) may only read: it is another site, so the sign-in cookie never
reaches it, and the app UI served from there opens the app to sign in. With more than one
`--public-host`, page loads on the others redirect to the first, so there is one origin and one
sign-in; `/api/` answers on every name. Public
clients (by `CF-Connecting-IP`) get 600 reads a minute and 60 changes, streams or chain
reads a minute, one demo, 8 streams and 20 live orders each (4 demos and 200 streams in
all); bodies are capped at 16 KiB.

Run it from the repo root (it reads `data/`). Routes are listed in
`crates/pao/src/app/types.rs` and `docs/progress/app-server.md`. Routes still answering with
stub data are listed in `GET /api/health` under `stubs`, and stubbed objects carry
`"stub": true`.

## Architecture

```
Phoenix WS mark feed --> det record / replay --> engine core (one task)
                                                  | TrailingStop, Backstop
                                                  | CrossMarket (triggers::Book)
                                                  v
                                            steps (Armed, Ratcheted, Crossed, Fired, Close, ...)
                                                  v
                                      executor: PhoenixTxBuilder instruction
                                                  -> Flight proxy_instruction wrap
                                                  -> simulateTransaction (sigVerify off)
                                                  v
                                      fills, fees and post-state decoded from the simulation
```

| Crate | What |
|---|---|
| `crates/pao` | Mark feed, core, trailing stop, backstop, cross-market, executor, binaries |
| `crates/triggers` | Trigger book, vendored from OmniMarket with the key swapped to Phoenix asset ids |
| `crates/det` | Deterministic record and replay runtime, vendored from OmniMarket |
| `crates/types` | Value types for `det`, vendored from OmniMarket |

Pinned to `phoenix-rise = "=0.17.0"`. CI runs fmt, clippy and tests on every PR.

## Verified and not verified

Verified (tests, or simulations against mainnet on 2026-12-05 and 2026-12-06):
- Trailing stop: unit tests on literal prices, and a replay test that pins the full timeline
  of three stops over the 10-minute recording. A 0.80% trail on SOL ratcheted 5 times to a
  stop above its arming mark.
- Ratchet (cancel + Flight-wrapped place) by a real position authority: succeeds for a long
  and an isolated short, and the post-state stop matches the engine's.
- Flight-wrapped reduce-only close by a real position authority: fills, builder fee paid
  directly, 5 bps of proceeds after Phoenix's fee.
- Keeper backstop: re-reads and closes what is left; if the keeper filled everything first,
  Phoenix refuses the close (`OrderReduceOnlyIncreaseExposure`); if it filled half, the
  close is clamped and the position isn't flipped.
- Cross-market: unit tests and a replay test (BTC ≥ 46,050 fires at slot 477549131, BTC ≤
  45,700 at 477551056, a 45,600 order never fires). In simulation: close 50% of a 1,811-lot
  SOL long sold 905 lots with the builder fee paid; a stop at 57.00 lands next to a short's
  own stop; a stop already through the mark closes all 6,879 lots instead.
- Phoenix does not dedupe by `client_order_id` (see above).
- Bracket (2026-12-08): unit tests, and a replay test over the 10-minute recording (a 0.80%
  trail stops out at 56.36 before a 57.00 take-profit; a 2% trail rides to 57.00). In
  simulation, as the real position authority, Flight-wrapped: the two-leg order replaced the
  live stop of a SOL long (83 lots), a short with no stop (100 lots) and a short that had its
  own two-leg TP/SL (638 lots). In the keeper rehearsal the take-profit leg filled the whole
  position and the order had no active leg left, on all three.
- Time exit (2026-12-08): unit tests. In simulation, 50% of an 83-lot SOL long closed 41
  lots and the exit stopped at 42; 100% of a 638-lot short closed to 0; a second clock read
  did not fire.
- Session-aware exit: unit tests on literal times and the parsed endpoint answer. In
  simulation (`--rehearse`, Saturday, market after hours), it flattened an NVDA long of 1,648
  lots and a short of 67,967 lots, builder fee paid. Phoenix's equity books filled
  reduce-only closes while the calendar said `afterHours`.
- Our builder is registered on chain (Temi's send, read back on 2026-12-06):
  `builder_state` is owned by Flight with fee_bps 5, and the builder's trader account is at
  pda 0.
- With our builder (`shadow`, 2026-12-06):
  - a Flight-wrapped ratchet succeeds (`4jFc9m…`, 58.93 → 61.35);
  - a Flight-wrapped close fails with `Trader(CapabilityDenied)` at the fee deposit
    (`78uctj…`, 1,529 lots);
  - the same close with the stand-in pays a builder fee of 472,830 quote lots.
- A position authority can't `WithdrawFunds`; the owner can (five delegated traders).
- Recordings replay to their recorded summaries exactly.

Not verified:
- That a position authority can't move collateral another way: `TransferCollateral`, or a
  native swap where `DisablePositionAuthoritySwap` isn't set.
- That Phoenix's keeper fires a stop placed by a position authority like an owner-placed one.
  Simulations prove placement; the bracket's keeper rehearsal executes a leg only by signing
  as Phoenix's market authority in simulation.
- Flight's pending-fee path for conditional fills, and that it pays when the keeper fires.
- Real keeper timing on mainnet. 20 slots for the backstop is a guess.
- Fills simulate against the book at simulation time, not at the recorded moment.
- Phoenix's limit on active conditional orders per market.
- Transaction size headroom with a priority-fee instruction (the Flight-wrapped ratchet is
  935 bytes of 1,232 without one).
- Whether Privy's policy engine accepts a hand-written IDL for Flight's unprefixed inner
  instruction. The Privy design is not built.
- The session exit firing on a real calendar transition: the next one is Friday
  2026-12-11 20:00 ET. Holiday overrides come from the endpoint, not from our own reading of
  the calendar file.
- Our builder collecting a fee on chain. Phoenix onboarded our builder on 2026-12-08 (a deposit), and a close
  through it pays the fee in simulation; no real fill has paid it yet.
- Anything live beyond the builder registration, which Temi sent from his own wallet. We
  have sent nothing.

## Safety

- Shadow mode only. `SolanaRpc::call` refuses `sendTransaction`, and there is no send path.
  The one transaction on chain is the builder registration, which Temi signed and sent
  from his own wallet through `pao register-page`.
- No wallet is funded, imported or created with real value. The local delegate key is
  git-ignored and holds nothing.
- The stand-in builder (`E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ`) is someone else's
  registered builder, used only as a public key in simulations. We never sign for it.
- Real traders appear only as public accounts read from chain; their position authorities
  "sign" only in simulation with signature checks off.
