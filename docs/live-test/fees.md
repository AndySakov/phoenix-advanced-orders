# [fees] live test

- In the app (http://127.0.0.1:8400): open a trader, scroll to **Builder fees**. Expect builder
  `FcweyJ…` "registered, 5 bps", onboarded by Phoenix (2026-12-08), simulated builder fees 0. Enter 10000 USDC of SOL, press **Estimate**: Phoenix
  3.5 bps = 3.500000 USDC, builder 4.998250 USDC.
- Raw: http://127.0.0.1:8400/api/fees?volume=10000&symbol=SOL. Failure case:
  `?volume=10000&symbol=NOPE` is a 400 `no listed taker fee for NOPE`; `?volume=-1` is a 400.
- Builder state and the fee calculator, from the CLI (reads only, nothing is sent):
  `cargo run --bin pao -- fees --volume 1000000` from the repo root. Expect our builder
  `FcweyJ…` with `builder_state … owned by Flight, fee_bps 5`, `trader account … CAN_DEPOSIT
  true` and `onboarded: a fill can pay this builder`, then `Phoenix fee 350.0000 USDC, builder fee 499.8250 USDC`.
- Another builder: add `--builder E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ` (the stand-in).
  Expect `CAN_DEPOSIT true` and `onboarded`.
- Listed fee by market: `--symbol EURUSD --volume 50000` shows a 0.35 bps Phoenix fee.
- Failure case: `--symbol NOPE` fails with `NOPE is not in the snapshot`.
- Shadow run table: `cargo run --bin pao -- report`. Expect a table of 31 runs ending in
  `31 runs, 176 transactions simulated against mainnet, 118 failed …`, with
  `demo-replay-4jFc9m-ours` at 78 simulated, 77 failed, `TraderCapabilityDenied` (saved before our builder was onboarded).
  Failure case: `cargo run --bin pao -- report nope` fails with `No such file or directory`.
