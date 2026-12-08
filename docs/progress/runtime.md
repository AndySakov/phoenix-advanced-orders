# [runtime] progress

## PR 1: `pao::runtime` (2026-12-08)

Works:
- `Runtime` handle (`Clone + Send + Sync`): `add_order`, `cancel_order`, `list_orders`,
  `subscribe(Filter)`, `start_demo(trader, speed)`. `Runtime::mainnet(builder)` is the
  one-call constructor for `pao app` (run from the repo root).
- One runtime thread (current-thread tokio + `LocalSet`) owns the executor, the RPC client
  and the live feed, so none of them need to be `Send`.
- Orders behind one trait (`runtime::machine::Machine`): trailing (+ backstop) and cross.
  Bracket, time exit and drawdown guard parse (contract shapes) but `add_order` refuses them
  with "`<kind>` orders aren't in the runtime yet" until their machines are wired.
- Events on a `tokio::sync::broadcast` channel in the contract's SSE shapes (`mark`, `step`,
  `sim`, `order`), each tagged with its trader (live) or session (demo).
  `Filter::Trader(t)` gets live marks plus t's events; `Filter::Session(s)` gets one demo.
- Live marks: the first order needing a symbol subscribes to Phoenix's mark feed for it.
  Repeated frames (same slot and slot index) are dropped before anything sees them.
- One close in flight per (trader, symbol). Today that holds by construction: each world
  awaits every simulation before it handles the next mark or order, so the `skipped` step
  for a second close on the same position is never reached and has no test. The check is
  there for when simulations run concurrently.
- Demo: replays `data/marks/sol-btc-fresh-600s.det` against `4jFc9m…` (or any trader with a
  SOL position) with a 0.20% trailing stop and "BTC at or below 46,100: close 50% of SOL",
  the same orders as the saved `pao demo` runs. The first mark comes 1.5 s after
  `start_demo` returns, so a client can subscribe first.

Verified:
- Det replay of the demo tape with a fake shadow pins the full event sequence. It matches the
  saved run (`data/shadow/demo-replay-4jFc9m-*.txt`): armed 61.87 → 61.74, cross fires at
  BTC 46,100 and closes 241 of 482 at 61.78, trail crosses at 61.73, backstop due at slot
  478301932, closes at 61.72.
- With closes failing (our builder wasn't onboarded yet), the runtime simulates exactly 78
  transactions over the tape, as the saved `-ours` run did (1 ratchet, 3 cross closes,
  74 backstop retries).
- Handle tests through the runtime thread: add/list/cancel, live feed drives an order,
  a demo session's events reach only its subscribers.
- Against mainnet (`cargo test -p pao --lib runtime::tests::mainnet -- --ignored
  --nocapture`): the ratchet simulates OK (52,135 CU, stop 61.74 on chain after).

Findings:
- On 2026-12-08 `4jFc9m…` holds 83 SOL lots with its stop at 35.44: SOL trades far below the
  tape's 61.x. The replay's closes are limited at 61.16 and find no bids in today's book, so
  the demo shows "no fill" for every close (honest, but weak). Options for Temi: (a) a demo
  that rebases the recorded moves onto today's mark, labelled as such; (b) record a fresh
  tape today. (b) is a recording, no code; I can do (a) if wanted.
- A sim that succeeds without filling is `ok: true` with `error: "no fill: …"`.

Not verified:
- The live feed path in the runtime against Phoenix's WebSocket (the subscription code is
  `feed::subscribe`, already used by `pao demo --live`).

## PR 2: the demo at today's prices (2026-12-08)

- The demo rebases the tape onto each market's mark now (a 5 s read of Phoenix's mark feed
  at `start_demo`): every mark is scaled by `mark now / first recorded mark` and rounded to
  the tick, and the cross level with BTC's factor. A `source` step (kind `demo`,
  order_id = session id) says so first, with each market's factor. If no live mark comes,
  it replays as recorded and says closes may not fill.
- Before: SOL 59.02 now vs 61.87 on the tape, so every close was limited ~4.5% above today's
  bids: "no fill", a demo artefact. After (mainnet run): the ratchet simulates OK (stop 58.92
  on chain after) and closes reach Phoenix's matching, where they fail with
  `TraderCapabilityDenied`: our builder's trader account wasn't onboarded yet. The sim error
  said that in plain words. Since then our builder was onboarded on 8 Dec (a deposit), and closes through it now pay the builder fee.
- A demo stops each backstop after 3 closes that leave the position open (state `error`).
  Live orders stop after 10 (about 80 s), see below.

Resolved 2026-12-08: our builder was onboarded on 8 Dec (a deposit), and closes through it now pay the builder fee. Was BLOCKED: Temi: with our builder every demo close fails `TraderCapabilityDenied` until
Phoenix onboards `27M9Ac…`. `pao demo --stand-in-builder` shows fills with someone else's
registered builder (public key only, labelled). Should the app's demo do the same, labelled
"stand-in builder"? I can add it in one small PR; until then the demo shows the real failure.

## PR 3: wired into `pao app` (2026-12-08)

- `/api/orders` (POST/GET/DELETE), `/api/demo` and `/api/stream` run on the runtime. The
  app's contract types are the runtime's (`app::types` re-exports them; its `validate`
  stays). Per-client caps from #32 kept: 20 live orders, 1 demo (released when the replay
  ends), 8 streams. The 2,000-order store cap moved into the runtime.
- POST /api/orders: 400 for a bad shape (app validation), 422 with the runtime's reason when
  the order can't run on that trader (no such account, no position on the symbol, a kind not
  wired yet).
- DELETE is idempotent: cancelling a finished order returns it unchanged.
- `/api/stream?trader=` asks the runtime to watch the trader's markets, so positions get live
  marks before any order is armed. A session stream ends after the demo's `end` step
  ("replay finished: N transactions, M failed").
- Verified with the binary on :8473: demo stream (source → armed 59.09 → 58.97 → sim ok), a
  live trailing order on `4jFc9m…` armed from Phoenix's live feed (95 live marks in 25 s,
  ratchet sim ok, stop 58.91 on chain after), BTC order 422 "has no BTC position", cancel.

## Adding an order kind to the runtime (for [orders], [guard], [protect], [liqguard], [ladder])

1. Add the variant to `runtime::OrderSpec` (contract params, serde) and its `kind()` name.
2. Implement `runtime::machine::Machine` for your state machine's glue: `on_mark(ctx, tick,
   mark_ticks)` returns `Intent`s (`Intent::Step { step, detail }` for the timeline,
   `Intent::Tx(Tx::Close {..} | Tx::PlaceStop {..})` for transactions); `on_sim` gets each
   simulation back (positions in `ctx` already include its fill); `state()` gives the
   `OrderView` state and detail. Look at `TrailingOrder` and `CrossMachine`.
3. Add the arm in `machine::build` that turns the spec plus the trader read (`TraderInfo`:
   positions, live stops) into your machine, or returns the reason it can't run.
4. Need a new transaction (e.g. a two-leg bracket, cancel legs)? Add a `Tx` variant and
   build it in `runtime::chain::ChainShadow::simulate` with the executor.
5. Need more than positions and marks (entry prices, wall clock, funding)? Add the field to
   `Ctx` / `TraderInfo` and fill it in `World` / `ChainShadow::trader`.
6. Test with `runtime::testing::Fake` over the det tape (see `runtime/tests.rs`).
Ping [runtime] in your PR; I'll review or do the wiring if you'd rather.

## Re-reading traders (21:20)
- A trader was read once per world and cached for good: a position opened, flipped or closed on chain after the trader's first order was never seen (watchdog follow-up on #31). Now every `add_order` and every trader stream re-reads the account, then takes off the lots simulated fills have closed (nothing is sent, so the chain never shows them).
- Still cached between adds: an armed order sees the account as of the last add or stream open, not a flip in between.
## Live backstops stop retrying (21:40)
- A fired live trailing order whose closes kept failing simulated a close every 20 slots for
  good (watchdog follow-up on #31): with our builder not yet onboarded that was every fired order,
  forever. It now moves to `error` after 10 closes (`LIVE_BACKSTOP_TRIES`), with the detail
  "the backstop closed 10 times, 20 slots apart, and the position is still N lots: the engine
  stops retrying".
## Streams that fall behind (21:30)
- A subscriber that lagged the broadcast channel (8192 events) skipped what it missed in silence, so a missed `order` change stayed on screen (watchdog follow-up on #31). A trader stream now gets an `order` event with the current state of each of the trader's orders, then carries on. Demo sessions keep no order views, so they still skip.
