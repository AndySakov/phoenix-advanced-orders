# [account] live test (Ratchet)

Live instance, http://127.0.0.1:8400:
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

CLI, read-only, from the repo root:
- `cargo run --bin pao -- account trader <TRADER>`: the same JSON as `/api/trader/{trader}`,
  with signed `base_lots` and `unknown_assets`.
- `cargo run --bin pao -- account wallet <OWNER>`: that owner's trader accounts.
- `cargo run --bin pao -- account samples SOL`: about 30 s (one process, so no cache).
- `cargo run --bin pao -- account save <TRADER>`: saves `data/accounts/trader-*.b64` and
  `co-*.b64` fixtures.
Positions on these public accounts can change; the fixtures keep the 8 Dec snapshot.
