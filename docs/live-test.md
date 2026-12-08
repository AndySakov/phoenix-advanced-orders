# Live test steps

## [account]

Until `/api/trader` and `/api/wallet/{owner}/traders` are served by `pao app`, check from the
repo root (read-only, public RPC):

- `cargo run --bin pao -- account trader 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF`:
  a SOL long of 0.83, its live mark, entry about 59.84, unrealized PnL, and one
  `stop_loss` at 35.44. `swap_disabled: true`.
- `cargo run --bin pao -- account trader aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB`:
  four positions (SOL, BTC, ZEC, ANT); on SOL a `take_profit` at 53 and a `stop_loss` at 63
  in the same conditional order (`conditional_id` 1).
- `cargo run --bin pao -- account wallet 88ouqzB3LZH5i7w7Gb9azqKh8dF5GVr31jLCe9mx9iUk`:
  that owner's trader accounts, sorted by pda index then subaccount.
- `cargo run --bin pao -- account samples SOL`: about 30 s the first time, then cached for
  5 minutes: 10 delegated traders with a SOL position (trader, side, size), those with a
  live native stop listed first (`has_stop: true`). `account samples NOPE` prints
  `unknown market NOPE`.
- Failure case: `cargo run --bin pao -- account trader 11111111111111111111111111111111`
  prints `no Phoenix trader account at 1111…`.

Positions held when these were written (8 Dec 2026, about 20:00 EAT) can change; the
fixtures in `data/accounts/trader-*.b64` keep that snapshot for the tests.

The live instance runs origin/main at http://127.0.0.1:8400.

## app-server
- http://127.0.0.1:8400/api/health: `mode: "shadow"`, the builder, `builder_onboarded: false`,
  and `stubs` listing what is still stubbed.
- http://127.0.0.1:8400/api/stream?trader=EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU: a
  SOL mark arrives every second. Failure case: http://127.0.0.1:8400/api/stream answers 400
  `give one of trader= or session=`.
- `curl -XPOST -H 'content-type: application/json' -d '{"speed":16}' http://127.0.0.1:8400/api/demo`
  returns a `session_id`; open `/api/stream?session=<id>` to see the tape's SOL and BTC marks.
- http://127.0.0.1:8400/api/trader/not-a-key: 400 `trader is not a Solana address`.
