# Live test steps

## [account]

Live instance (after the wire-up merges), http://127.0.0.1:8400:
- http://127.0.0.1:8400/api/trader/4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF : a SOL
  long, `base_lots` 83, `size` 0.83, live `mark`, `entry_price` 59.84, a PnL, one `stop_loss`
  at 35.44, `swap_disabled: true`. No `"stub"` field.
- http://127.0.0.1:8400/api/trader/aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB : SOL, BTC,
  ZEC and ANT positions; on SOL a `take_profit` at 53 and a `stop_loss` at 63 (both
  `conditional_id` 1).
- http://127.0.0.1:8400/api/wallet/88ouqzB3LZH5i7w7Gb9azqKh8dF5GVr31jLCe9mx9iUk/traders :
  about 6 s, 7 trader accounts sorted by subaccount, the first with 4 positions.
- http://127.0.0.1:8400/api/sample-traders?symbol=SOL : 10 delegated SOL traders, those with
  `has_stop: true` first. Warmed at startup (about 30 s), then cached 5 minutes.
- http://127.0.0.1:8400/api/health : `stubs` no longer lists `trader`, `wallet_traders` or
  `sample_traders`.
- Failure cases: `/api/trader/11111111111111111111111111111111` is a 404
  `no Phoenix trader account at 1111…`; `/api/sample-traders?symbol=NOPE` is a 400
  `unknown market NOPE`.

CLI, read-only, from the repo root: `cargo run --bin pao -- account trader|wallet|samples …`.
Positions on these public accounts can change; the fixtures keep the 8 Dec snapshot.

## app-server
- http://127.0.0.1:8400/api/health: `mode: "shadow"`, the builder, `builder_onboarded: false`,
  and `stubs` listing what is still stubbed.
- http://127.0.0.1:8400/api/stream?trader=EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU: a
  SOL mark arrives every second. Failure case: http://127.0.0.1:8400/api/stream answers 400
  `give one of trader= or session=`.
- `curl -XPOST -H 'content-type: application/json' -d '{"speed":16}' http://127.0.0.1:8400/api/demo`
  returns a `session_id`; open `/api/stream?session=<id>` to see the tape's SOL and BTC marks.
- http://127.0.0.1:8400/api/trader/not-a-key: 400 `trader is not a Solana address`.
