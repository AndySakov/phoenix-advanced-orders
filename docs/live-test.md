# How to test it live

## [guard] drawdown guard

Not in the app yet (needs the app server's `/api/orders`). From the repo root:

```sh
cargo run --bin shadow -- guard jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j 30 --snapshot --stand-in-builder
```

Expect PnL lines from 0.00 down, `tripped at slot 478301858 ... reached -30.00`, one
`close 26326 SOL lots` whose simulation fills to `position after 0`, then `done`.
Failure case: a limit of `1000` with `--snapshot` never trips and prints `nothing to close`.
