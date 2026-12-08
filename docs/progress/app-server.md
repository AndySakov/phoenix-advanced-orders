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
BLOCKED (Temi): once #32 merges, `live.sh` must start the server with
`pao app --port 8400 --public-host ratchet-app.teminife.com`, or the Cloudflare Tunnel
(which forwards `Host: ratchet-app.teminife.com` to 127.0.0.1:8400) gets 403. Without the
flag the server answers only to 127.0.0.1 / localhost.

## Contract notes for app-ui
- `Review.tx_base64` is `null` when nothing was built (stub, or a check refused).
- Errors are `{ "error": "..." }` with 400 (bad input), 404 (no such order), 413 (body too
  large), 422 (unknown order kind or missing field).
- `DELETE /api/orders/{id}` returns the `OrderView` after cancelling.

## Next
1. Replace stubs as account / delegation / runtime / fees merge.
2. `/api/demo` running the engine (trailing + cross) with sim events.
3. Cancel is bound to the client that placed the order (403 otherwise). Follow-up: bind
   orders to a wallet signature once wallet sign-in exists; order ids are sequential.

## Runtime and fees (20:55)
- #62 [runtime] wires orders, demo and stream onto `pao::runtime`. `app-server/fix-62` brings
  it up to main: an alerts bridge (`runtime.published()` -> `(Topic, Event)`) and a ScaleOut
  arm in `validate`.
- `/api/fees`: a tally of every filled `sim` event (live and demo, demo share separate).
  No stubs left. [fees] #49 can replace the body with `FeesView` when #22 lands.
