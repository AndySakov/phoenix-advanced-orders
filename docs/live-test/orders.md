# [orders] live-test steps

Shadow mode: every transaction is simulated against mainnet; nothing is sent.

- Bracket and time exit state machines: `cargo test -p pao --lib orders::` runs 28 tests on
  literal prices and times. Failure case: `orders::bracket::tests::a_take_profit_at_or_through_the_mark_is_refused`.
- Bracket against a real trader (simulated): `cargo run --bin shadow -- bracket
  4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 80 61.5 live`. Expect one order after with
  both legs (less-than = stop, greater-than = 61.5), then the keeper rehearsal leaving no active
  legs and the position at 0. Failure case: a take-profit below a long's mark (`... SOL 80 50
  live`) stops with "the take-profit is at or through the mark".
- Time exit against a real trader (simulated): `cargo run --bin shadow -- time-exit
  4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL now 50 --stand-in-builder`. Expect FIRED,
  CLOSE half the lots, Done, and "second clock read ... None (it fires once)". Failure case:
  without `--stand-in-builder` the close fails with `TraderCapabilityDenied`; a future UNIX_MS
  prints "not yet, fires in N min".
- Bracket over the recorded SOL session: `cargo test -p pao --test bracket_replay` (2 pass).
  Failure case: set the take-profit in `a_wide_trail_rides_up_to_the_take_profit` to 5720 and it
  fails (SOL never reaches 57.20).
- In the app, http://127.0.0.1:8400 (needs [runtime] #31 and the app's runtime wire-up): watch
  a trader with a SOL position, arm a bracket (trail 20 bps, take-profit a little above the
  mark). Expect a step "bracket armed at mark X → one native order: stop leg S, take-profit leg
  T" and a sim `ok: true`. Failure case: a take-profit below a long's mark puts the order in
  `error` ("the take-profit is at or through the mark"). Arm a time exit one minute ahead: at
  that time "fired", then "close N of M lots", once.
