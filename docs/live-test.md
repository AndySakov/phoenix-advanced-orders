# How to test it live

The live instance runs at http://127.0.0.1:8400 (tracks origin/main). Shadow mode: every
transaction is simulated against mainnet; nothing is sent.

## [orders]
- Bracket and time exit state machines (no UI yet): `cargo test -p pao --lib orders` runs 29
  tests on literal prices and times.
- Bracket against a real trader (simulated, nothing sent):
  `cargo run --bin shadow -- bracket 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 80 61.5 live`.
  You should see one order after with both legs (less-than = stop, greater-than = 61.5), then
  the keeper rehearsal leaving no active legs and the position at 0. Failure case: a take-profit
  below a long's mark (`... SOL 80 50 live`) stops with "the take-profit is at or through the mark".
- Time exit against a real trader (simulated): `cargo run --bin shadow -- time-exit
  4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL now 50 --stand-in-builder`. Expect FIRED,
  CLOSE half the lots, Done, and "second clock read ... None (it fires once)". Failure case:
  drop `--stand-in-builder` and the close fails with `TraderCapabilityDenied` (our builder
  isn't onboarded); a future UNIX_MS prints "not yet, fires in N min".
