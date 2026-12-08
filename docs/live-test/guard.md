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
sim follow. Our builder is onboarded (2026-12-08), so the close fills in simulation and the order
finishes. Before that every close failed `TraderCapabilityDenied` and the order ended
`error: 3 closes of SOL in a row didn't reduce it`. With max loss `100000` it stays
`armed`, showing PnL from entry and the % of the limit used. Without the app:
`cargo test -p pao --lib runtime::tests::mainnet_guard -- --ignored --nocapture`.
