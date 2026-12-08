# [orders] live-test steps

Shadow mode: every transaction is simulated against mainnet; nothing is sent.

- Bracket and time exit state machines: `cargo test -p pao --lib orders::` runs 28 tests on
  literal prices and times. Failure case: `orders::bracket::tests::a_take_profit_at_or_through_the_mark_is_refused`.
