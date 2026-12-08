# [runtime] live test steps

Until the runtime is wired into `pao app` (PR #46), from a checkout:

1. `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`
2. First line: a `step` with `"step":"source"` saying the tape is rebased onto today's marks,
   with each market's factor. Then two `order` events (armed), a `step` "trailing stop armed
   at mark 59.xx → native stop …" and a `sim` with `"ok":true` and `stop_after`.
3. The cross order's closes fill in simulation: our builder was onboarded on 2026-12-08. (Before
   that they failed `TraderCapabilityDenied` and both orders ended `"state":"error"` after 3
   tries.)

## Wired into the app (PR #46)
1. Demo: `curl -s -XPOST -H 'content-type: application/json' -d '{"speed":32}' http://127.0.0.1:8400/api/demo`,
   then open `http://127.0.0.1:8400/api/stream?session=demo-N` within 1.5 s: the `source` step,
   two `order` events, `armed at mark 59.xx → native stop …`, a `sim` with `"ok":true`, marks.
   It ends with a `step` "replay finished: …" and the stream closes.
2. Live order: open `http://127.0.0.1:8400/api/stream?trader=4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF`
   (live SOL marks every ~200 ms), then POST
   `{"trader":"4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF","symbol":"SOL","kind":"trailing","params":{"trail_bps":30}}`
   to `/api/orders`: the stream shows `armed` and `sim ok` with `stop_after`;
   `GET /api/orders?trader=4jFc9m…` lists it.
3. Failure cases: `"symbol":"BTC"` gives 422 "…has no BTC position"; `"kind":"bracket"` gives 422
   "bracket orders aren't in the runtime yet" (until [orders] #38); `DELETE /api/orders/ord-1`
   twice returns it `cancelled` both times.

## Re-reading traders
1. POST a SOL trailing order for a trader (e.g. 4jFc9m…): 200.
2. Open a position in another market on that trader in Phoenix, or pick a trader that has one, then POST an order for that market: it arms; before this change it was refused "…has no X position" until the server restarted.
3. Failure case: an order for a market the trader has no position in still returns 422 "…has no X position".
## Live backstops stop retrying
1. Arm a tight live trailing order: POST `{"trader":"4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF","symbol":"SOL","kind":"trailing","params":{"trail_bps":10}}` to `/api/orders` and watch `/api/stream?trader=4jFc9m…`.
2. When SOL moves 0.1% against it, the stream shows `crossed`, then a `backstop` step and a `sim`. With our builder onboarded (2026-12-08) the close fills, so the backstop doesn't repeat.
3. The retry limit applies when closes keep failing for another reason (no liquidity inside the limit): after the 10th failed close the order goes `error`: "the backstop closed 10 times, 20 slots apart, …: the engine stops retrying". That case is pinned by `runtime::tests::a_live_backstop_stops_after_ten_failed_closes`.
## Streams that fall behind
Hard to trigger by hand (the channel holds 8192 events). Check: open `http://127.0.0.1:8400/api/stream?trader=4jFc9m…`, arm and cancel an order; the stream shows its `order` events as before. The lag case is pinned by `a_trader_stream_that_falls_behind_gets_its_orders_state_again`.
