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
- Access (`Access` in `app/mod.rs`): Host must be `127.0.0.1:<port>`, `localhost:<port>`, the
  `--bind` address, or a `--public-host` (exactly one Host header). POST/DELETE with an
  `Origin` must come from `https://ratchet.teminife.com`, `https://andysakov.github.io`,
  `https://<public-host>` or `http://127.0.0.1|localhost:<port>`. CORS allows the same.
- Public traffic: rate limits per client (`app/limit.rs`): `CF-Connecting-IP` when the TCP
  peer is loopback (cloudflared), else the peer's own address: light 120 burst /
  600 per min, heavy (non-GET, stream, chain reads) 20 burst / 60 per min, 429 with
  Retry-After. Demos 1 per client / 4 in all, streams 8 per client / 200 in all, 20 live
  orders per client, 2,000 stored orders (oldest finished evicted). The bucket table is
  capped at 10,000 clients; past that, new clients share one bucket. Body limit 16 KiB. Nothing in the server signs or sends.

## Live instance and tunnel
`live.sh` starts `pao app --port 8400 --public-host ratchet-app.teminife.com`. Checked
21:35: https://ratchet-app.teminife.com serves the UI, `/api/health` (`stubs: []`) and the
live stream through the tunnel.

## Contract notes for app-ui
- `Review.tx_base64` is `null` when nothing was built (stub, or a check refused).
- Errors are `{ "error": "..." }` with 400 (bad input), 404 (no such order), 413 (body too
  large), 422 (unknown order kind or missing field).
- `DELETE /api/orders/{id}` returns the `OrderView` after cancelling.

## Done
Orders, demo and stream run on `pao::runtime` (#71), fees on `pao::fees` (#49); no route
is stubbed.

## Follow-ups
- Cancel answers 404 for every runtime error; "the runtime has stopped" should be 503.
  Needs a way to stop a test runtime in `pao::runtime` to test it.
- Cancel ownership is per client IP: visitors behind one NAT can cancel each other's
  orders until wallet sign-in exists.
- The no-UI fallback page and the startup log still say every transaction is simulated
  and nothing is sent (the 20:32 one-quiet-indicator rule).
