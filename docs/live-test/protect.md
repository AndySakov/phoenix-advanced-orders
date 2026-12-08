# Live test: [protect]

- http://127.0.0.1:8400/api/templates -> 5 presets: "Protect my gains" (auto_protect, trail_bps 150,
  scope account), "Weekend mode" (auto_protect, 75), "Breakeven after +2%" (breakeven,
  trigger_profit_pct 2.0, scope position), "Trailing stop 1%" (trailing, 100), "Cap my loss at $100"
  (drawdown_guard, 100), "Stay clear of liquidation" (liquidation_buffer 1.5 / 25%), "Cut expensive funding"
  (funding_guard 1 bps/h for 60 min, close 50%).
- `curl -XPOST -H 'content-type: application/json' -d '{"trader":"4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF","symbol":"SOL","kind":"auto_protect","params":{"trail_bps":150}}' http://127.0.0.1:8400/api/orders`
  -> an `order_id`. Open http://127.0.0.1:8400/api/stream?trader=4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF
  first: a `guarding` step for SOL Long, `armed` with a native stop about 1.5% under the mark, and a `sim`
  with `ok: true`. http://127.0.0.1:8400/api/orders shows it armed with "SOL: native stop at ...".
- Same with `"kind":"breakeven","params":{"trigger_profit_pct":2}` -> armed, "moves the SOL stop to entry
  59.84 once the mark reaches 61.04 (+2%)"; it fires only if SOL trades there.
- Failure: same with `"kind":"breakeven","params":{"trigger_profit_pct":0}` -> 400
  `trigger_profit_pct must be over 0 and under 100`.
- Shadow runs (terminal, from `~/Code/rust/pao-live`; simulated only):
  `cargo run -q --bin shadow -- protect aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB 150` -> 4 positions planned,
  3 stops simulated `err none`, ZEC `KeptLive`.
  `cargo run -q --bin shadow -- breakeven 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 2 61.10` -> `Moved`,
  stop after `[(1, 5984)]`. With `live` instead of 61.10: "hasn't reached the trigger".
- Positions opened later: with auto_protect armed on your own trader, open a position on another market in
  Phoenix's app; within about 30 s the stream shows `guarding` for it, then `armed` with a native stop.
