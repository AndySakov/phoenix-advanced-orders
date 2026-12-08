# [guard] Ratchet drawdown guard

Not in the app yet (needs the app server's `/api/orders`). From the repo root:

```sh
cargo run --bin shadow -- guard jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j 30 --snapshot --stand-in-builder
```

Expect PnL lines from 0.00 down, `tripped at slot 478301858 ... reached -30.00`, one
`close 26326 SOL lots` whose simulation fills to `position after 0`, then `done`.
Failure case: a limit of `1000` with `--snapshot` never trips and prints `nothing to close`.

In the runtime (once `pao app` sends `/api/orders` to the runtime): arm a drawdown guard on
`jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j` with max loss `13000`. Within a few marks it
goes to `fired` (`tripped ... reached -13000.00`), one `close 26326 SOL lots` step and its
sim follow. With our builder (not onboarded) every close fails `TraderCapabilityDenied` and
the order ends `error: 3 closes of SOL in a row didn't reduce it`. With max loss `100000` it stays
`armed`, showing PnL from entry and the % of the limit used. Without the app:
`cargo test -p pao --lib runtime::tests::mainnet_guard -- --ignored --nocapture`.
