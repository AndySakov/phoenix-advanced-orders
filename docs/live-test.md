# Live test steps

## [runtime]

PR 1 adds the library only; it shows up at http://127.0.0.1:8400 once `pao app` calls it
(follow-up wire-up PR). Until then, from a checkout of main:

1. `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`
2. You should see JSON events: two `order` lines (armed), a `step` "armed at mark 61.87 →
   native stop 61.74", a `sim` with `"ok":true` and `"stop_after":61.74`, then the cross
   firing at BTC 46100 and its closes.
3. Failure case: the closes show `"error":"no fill: …"` (today's SOL book is far from the
   tape's prices), and the cross order ends in `state: "error"` after 3 tries.

## [orders]
- Bracket and time exit state machines (no UI yet): `cargo test -p pao --lib orders` runs 29
  tests on literal prices and times.
- Bracket against a real trader (simulated, nothing sent):
  `cargo run --bin shadow -- bracket 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 80 61.5 live`.
  You should see one order after with both legs (less-than = stop, greater-than = 61.5), then
  the keeper rehearsal leaving no active legs and the position at 0. Failure case: a take-profit
  below a long's mark (`... SOL 80 50 live`) stops with "the take-profit is at or through the mark".
- In the app (once [runtime] and [app-server] wire `POST /api/orders` to the runtime): watch a
  trader with a SOL position, arm `bracket` (trail 20 bps, take-profit a little above the mark).
  You should see a step "bracket armed at mark X → one native order: stop leg S, take-profit leg
  T" and a sim with `ok: true`. A take-profit below a long's mark shows the order in `error`:
  "the take-profit is at or through the mark". A `time_exit` a minute ahead shows "fired" then
  "close N of M lots" at that time, once.
