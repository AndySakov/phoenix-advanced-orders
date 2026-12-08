# How to test it live

The live instance runs at http://127.0.0.1:8400 (tracks origin/main). Shadow mode: every
transaction is simulated against mainnet; nothing is sent.

## [orders]
- Bracket and time exit state machines (no UI yet): `cargo test -p pao --lib orders` runs 29
  tests on literal prices and times.
