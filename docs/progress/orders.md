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
- Not verified yet: whether Phoenix deactivates the other leg itself when one fires.

## Time exit (`pao::orders::time_exit`)
- Fires on the first clock read at or after `at_unix_ms`, once. Client order id is
  sha256("time_exit" ‖ id ‖ at_ms)[..16], so the same order always sends the same id.
- Sizing follows `cross`: the first read after the firing fixes how much the exit leaves, one
  close out at a time, retries sized from reads after the last settle.

## Log
- 2026-12-08 19:40 EAT: state machines, unit tests, `Executor::place_bracket` and
  `ratchet_bracket`.
