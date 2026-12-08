# Live test steps

## [delegation]
Until `pao app` serves `/api/delegate`, from `~/Code/rust/pao-live`:
- `cargo run -q --bin pao -- delegation delegate 4oHE2SqJ4udbdGFWodYpBPFbb9GKa9icqT92h4f3zYMZ PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG --app-key 11111111111111111111111111111112`
  -> `"signable": true`, two Phoenix instructions, every check `ok: true`, `lamports_out` 5000.
- Same with `revoke` (no `--app-key`) -> one instruction, signable.
- Failure: replace the owner with `GWK6bHRKQvkdTMip9h4Lr2fvX3cwYwyhiZG2UddyUAWN` -> `"signable": false`,
  `tx_base64: null`, check "connected wallet owns the trader" false, "not simulated".

## [fees]
- Builder state and the fee calculator, from the CLI (reads only, nothing is sent):
  `cargo run --bin pao -- fees --volume 1000000` from the repo root. Expect our builder
  `FcweyJ…` with `builder_state … owned by Flight, fee_bps 5`, `trader account … CAN_DEPOSIT
  false` and `not onboarded`, then `Phoenix fee 350.0000 USDC, builder fee 499.8250 USDC`.
- Onboarded case: add `--builder E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ` (the stand-in).
  Expect `CAN_DEPOSIT true` and `onboarded`.
- Listed fee by market: `--symbol EURUSD --volume 50000` shows a 0.35 bps Phoenix fee.
- Failure case: `--symbol NOPE` fails with `NOPE is not in the snapshot`.
- Shadow run table: `cargo run --bin pao -- report`. Expect a table of 31 runs ending in
  `31 runs, 176 transactions simulated against mainnet, 118 failed …`, with
  `demo-replay-4jFc9m-ours` at 78 simulated, 77 failed, `TraderCapabilityDenied`.
  Failure case: `cargo run --bin pao -- report nope` fails with `No such file or directory`.
