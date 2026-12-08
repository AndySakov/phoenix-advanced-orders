# Stream [orders]

## Bracket (`pao::orders::bracket`)
- One native Phoenix position conditional order holds both legs: for a long the less-than leg
  is the trailing stop and the greater-than leg the take-profit (a short is the mirror). The
  0.17.0 SDK's `PlacePositionConditionalOrderParams` takes both legs and one size
  (`size_percent(100)`), so the bracket is native on Phoenix, visible in its positions table.
- A ratchet cancels the order (both legs) and places it again, Flight-wrapped, in one
  transaction (`Executor::ratchet_bracket`). The take-profit rides along unchanged.
- When either leg's level is reached the keeper fires it; the bracket arms the trailing
  `Backstop` to close what the keeper left, and once the position reads flat it emits
  `CancelLegs` so the other leg can't fire on a later position.
- The stop never reaches the take-profit: it trails the high-water mark, and a mark at or past
  the take-profit ends the bracket. Arming refuses a take-profit at or through the mark.
- Verified in simulation (`shadow bracket`, 2026-12-08, saved in `data/shadow/bracket-*.txt`):
  - placing the two-leg order as the real position authority, Flight-wrapped, replacing the
    trader's live stop in the same transaction: a SOL long (4jFc9m, 83 lots), a short with no
    stop (nf6FHe, 100 lots) and a short that had its own two-leg TP/SL (aABWRc, 638 lots). The
    post-state holds one order with both legs at the engine's prices.
  - **Phoenix retires the other leg itself.** Keeper rehearsal: the same transaction with the
    take-profit leg placed 0.5% through the mark, then `ExecuteConditionalOrders` for that leg
    "signed" by Phoenix's market authority (signature checks off). The position goes to 0, one
    fill, and the order has no active leg left, on all three traders. The engine's
    `CancelLegs` stays as a guard for a partial fill.
  - Replacing a trader's own two-leg TP/SL cancels their take-profit too; the bracket's
    take-profit replaces it.
- Observation, not a claim: in the keeper rehearsal the conditional fill succeeded with our
  not-yet-onboarded builder, unlike a Flight-wrapped market close. Not checked whether any
  builder fee was recorded.
- Not verified: the real keeper firing on mainnet (rehearsal signs as Phoenix's market
  authority in simulation).

## Time exit (`pao::orders::time_exit`)
- Fires on the first clock read at or after `at_unix_ms`, once. Client order id is
  sha256("time_exit" ‖ id ‖ at_ms)[..16], so the same order always sends the same id.
- Sizing follows `cross`: the first read after the firing fixes how much the exit leaves, one
  close out at a time, retries sized from reads after the last settle.

## In the runtime (`runtime/orders.rs`, stacked on [runtime] #31)
- `BracketMachine`: arms at the first mark over the trader's live stop, places
  `Tx::PlaceBracket` (cancel + Flight-wrapped two-leg place, simulated by `ChainShadow`), ratchets
  the stop leg with the take-profit carried, reports which leg fired, runs the backstop, ends
  `Done` when flat. A take-profit through the mark ends `Error` at the first mark.
- `TimeExitMachine`: the clock is the mark's arrival time (`Ctx::now_ms`: wall clock live, the
  recorded arrival time in a replay). Fires once, closes its share, gives up after 3 closes that
  don't fill (as the cross order does).

## Log
- 2026-12-08 19:40 EAT: state machines, unit tests, `Executor::place_bracket` and
  `ratchet_bracket`.
- 19:55 EAT: `shadow bracket` with a keeper rehearsal; three saved runs.
- 20:30 EAT: bracket and time exit in the runtime, 6 det-replay tests.
- 20:40 EAT: the runtime path against mainnet (ignored test `mainnet_bracket`): bracket placed with both legs, time exit closed 41 of 83 lots; saved in `data/shadow/runtime-bracket-time-exit-4jFc9m-stand-in.txt`.
- 20:15 EAT: `place_bracket` refuses a take-profit not beyond the stop (watchdog follow-up).

## Follow-ups (not in this stream's PRs)
- app-server: refuse a `time_exit` whose `at_unix_ms` is already past when it is armed (the
  state machine fires it on the first read, by design).
- README: a short section on the bracket and the time exit for judges, once the stack merges.
