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

## [guard] drawdown guard

Not in the app yet (needs the app server's `/api/orders`). From the repo root:

```sh
cargo run --bin shadow -- guard jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j 30 --snapshot --stand-in-builder
```

Expect PnL lines from 0.00 down, `tripped at slot 478301858 ... reached -30.00`, one
`close 26326 SOL lots` whose simulation fills to `position after 0`, then `done`.
Failure case: a limit of `1000` with `--snapshot` never trips and prints `nothing to close`.
