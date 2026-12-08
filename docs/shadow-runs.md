# Saved shadow runs

Every run saved in `data/shadow`, summarised by `pao report` (regenerate with `cargo run --bin pao -- report > docs/shadow-runs.md` and re-add this header). Every transaction was simulated against mainnet with `simulateTransaction`; nothing was sent. Builder fees are per run and count every simulation in the file, including alternatives a run tries on purpose (a keeper race, the guard turned off), so they are not one trade's revenue. A fill that pays `ours` fails at the fee deposit until Phoenix onboards our builder's trader account.

| Run | Builder | Simulated | Failed | Fills | Builder fees in the run (USDC) | Failures |
|---|---|--:|--:|--:|--:|---|
| `close-long-78uctj-ours` | ours | 5 | 4 | 2 |  | Custom 16385, IncorrectAuthority |
| `close-long-78uctj-stand-in` | stand-in | 5 | 2 | 2 | 0.472830 | IncorrectAuthority |
| `close-long-EZZeco-stand-in` | stand-in | 5 | 2 | 2 | 0.521041 | IncorrectAuthority |
| `close-long-M5dSGm` | placeholder | 5 | 4 | 0 |  | IncorrectAuthority, InvalidAccountData |
| `close-short-nf6FHe` | placeholder | 5 | 4 | 0 |  | IncorrectAuthority, InvalidAccountData |
| `cross-breached-short-GaGxr2-stand-in` | stand-in | 2 | 1 | 1 | 1.944934 | OrderReduceOnlyIncreaseExposure |
| `cross-close-half-long-EZZeco-stand-in` | stand-in | 2 | 0 | 3 | 0.510937 |  |
| `cross-stop-short-GaGxr2-stand-in` | stand-in | 1 | 0 | 0 |  |  |
| `demo-replay-4jFc9m-ours` | ours | 78 | 77 | 0 |  | TraderCapabilityDenied |
| `demo-replay-4jFc9m-stand-in` | stand-in | 3 | 0 | 2 | 0.148800 |  |
| `ratchet-long-4jFc9m-ours` | ours | 3 | 1 | 0 |  | IncorrectAuthority |
| `ratchet-long-EZZeco-stand-in` | stand-in | 3 | 1 | 0 |  | IncorrectAuthority |
| `ratchet-long-EZZeco` | none | 3 | 2 | 0 |  | IncorrectAuthority, InvalidAccountData |
| `ratchet-short-GaGxr2` | none | 3 | 2 | 0 |  | IncorrectAuthority, InvalidAccountData |
| `register-builder` | none | 8 | 4 | 0 |  | AccountNotFound, Custom 1, InvalidAccountData |
| `register-page-check-already-builder` | none | 0 | 0 | 0 |  |  |
| `register-page-check-empty-wallet` | none | 1 | 1 | 0 |  | InvalidAccountForFee |
| `register-page-check-fresh-wallet` | none | 1 | 0 | 0 |  |  |
| `register-page-check-has-trader` | none | 0 | 0 | 0 |  |  |
| `replay-long-EZZeco-stand-in` | stand-in | 9 | 1 | 3 | 0.770213 | OrderReduceOnlyIncreaseExposure |
| `replay-long-EZZeco` | none | 7 | 0 | 0 |  |  |
| `replay-short-GaGxr2-stand-in` | stand-in | 6 | 1 | 3 | 2.926559 | OrderReduceOnlyIncreaseExposure |
| `replay-short-GaGxr2` | none | 4 | 0 | 1 |  |  |
| `session-live-calendar-dfY88R` | stand-in | 0 | 0 | 0 |  |  |
| `session-rehearse-long-dfY88R-stand-in` | stand-in | 1 | 0 | 1 | 0.111061 |  |
| `session-rehearse-short-3MeqAq-stand-in` | stand-in | 1 | 0 | 1 | 4.585872 |  |
| `withdraw-denied-56Hy5d-isolated` | none | 3 | 2 | 0 |  | IncorrectAuthority |
| `withdraw-denied-78uctj` | none | 3 | 2 | 0 |  | IncorrectAuthority |
| `withdraw-denied-Bhbopn` | none | 3 | 2 | 0 |  | IncorrectAuthority |
| `withdraw-denied-EqnDH7-no-free-collateral` | none | 3 | 3 | 0 |  | IncorrectAuthority, MarginInsufficientCollateral |
| `withdraw-denied-GaGxr2-isolated` | none | 3 | 2 | 0 |  | IncorrectAuthority |

31 runs, 176 transactions simulated against mainnet, 118 failed (many on purpose: the denied withdraws, the wrong signer, our builder before onboarding). Nothing was sent.
