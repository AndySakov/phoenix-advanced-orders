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
- One close in flight per (trader, symbol); a second close for the same position while
  one is out is published as a `skipped` step.
- Demo: replays `data/marks/sol-btc-fresh-600s.det` against `4jFc9m…` (or any trader with a
  SOL position) with a 0.20% trailing stop and "BTC at or below 46,100: close 50% of SOL",
  the same orders as the saved `pao demo` runs. The first mark comes 1.5 s after
  `start_demo` returns, so a client can subscribe first.

Verified:
- Det replay of the demo tape with a fake shadow pins the full event sequence. It matches the
  saved run (`data/shadow/demo-replay-4jFc9m-*.txt`): armed 61.87 → 61.74, cross fires at
  BTC 46,100 and closes 241 of 482 at 61.78, trail crosses at 61.73, backstop due at slot
  478301932, closes at 61.72.
- With closes failing (our builder isn't onboarded), the runtime simulates exactly 78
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
  `TraderCapabilityDenied`: our builder's trader account isn't onboarded. The sim error now
  says that in plain words.
- A demo stops each backstop after 3 closes that leave the position open (state `error`,
  detail says a live order keeps retrying). Live orders are unchanged.

BLOCKED: Temi: with our builder every demo close fails `TraderCapabilityDenied` until
Phoenix onboards `27M9Ac…`. `pao demo --stand-in-builder` shows fills with someone else's
registered builder (public key only, labelled). Should the app's demo do the same, labelled
"stand-in builder"? I can add it in one small PR; until then the demo shows the real failure.
