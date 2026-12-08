# app-server

`pao app`: axum server in `crates/pao/src/app/` (library module, so routes are unit-tested
with `tower::ServiceExt::oneshot`). Dispatch in `bin/pao.rs` is one line.

## Status
- Every contract route answers. Stubbed routes are listed in `/api/health` `stubs`; stubbed
  objects carry `"stub": true`; stubbed delegate/revoke reviews are never signable.
- Orders: really stored in memory, validated at the boundary (`OrderSpec::validate`), listed,
  cancelled, and published on the trader's stream as `order` events. Not executed yet.
- `/api/stream?trader=`: a SOL mark each second from the recorded tape (stub feed, stamped
  now) plus that trader's order events.
- `/api/demo`: replays `data/marks/sol-btc-fresh-600s.det` marks to `?session=`, paced by
  arrival over `speed` (default 8). No engine steps yet.
- CORS: `https://andysakov.github.io` and `http://127.0.0.1:<port>` / `http://localhost:<port>`.
- Body limit 16 KiB.

## Contract notes for app-ui
- `Review.tx_base64` is `null` when nothing was built (stub, or a check refused).
- Errors are `{ "error": "..." }` with 400 (bad input), 404 (no such order), 413 (body too
  large), 422 (unknown order kind or missing field).
- `DELETE /api/orders/{id}` returns the `OrderView` after cancelling.

## Next
1. Replace stubs as account / delegation / runtime / fees merge.
2. `/api/demo` running the engine (trailing + cross) with sim events.
3. Host/Origin checks for local mode (like `register_page.rs`).
