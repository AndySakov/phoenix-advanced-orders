# [ladder] scale-out

Library only so far, nothing in the app yet. From `~/Code/rust/pao-live`:
- `cargo test -p pao --lib orders::scale_out` -> 16 passed.
- Failure case: `bad_ladders_are_refused` covers levels over 100%, a zero or negative price, and duplicate levels.
- App (stub until the runtime is wired in): `curl -s -XPOST -H 'content-type: application/json' -d '{"trader":"PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG","symbol":"SOL","kind":"scale_out","params":{"levels":[{"price":63,"pct":50},{"price":65,"pct":50}]}}' http://127.0.0.1:8400/api/orders` -> `{"order_id":"o…"}`, and `GET /api/orders?trader=PFaQ…` lists it `armed` with kind `scale_out`. Failure: pct 60 + 50 -> 400 `the levels' pct add up to more than 100`.
