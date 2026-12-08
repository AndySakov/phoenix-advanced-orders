# Live test steps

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
- Tunnel mode: `curl -H 'Host: app.ratchet.teminife.com' http://127.0.0.1:8400/api/health` is 403
  unless the server runs with `--public-host app.ratchet.teminife.com`, then 200. Any other Host
  is 403. A POST with `-H 'Origin: https://evil.example'` is 403 `forbidden origin`.
- Rate limit: 21 quick `curl -H 'CF-Connecting-IP: 203.0.113.9' http://127.0.0.1:8400/api/trader/EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU`
  calls: the 21st is 429 with `Retry-After`.

## [runtime]

PR 1 adds the library only; it shows up at http://127.0.0.1:8400 once `pao app` calls it
(follow-up wire-up PR). Until then, from a checkout of main:

1. `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`
2. You should see JSON events: two `order` lines (armed), a `step` "armed at mark 61.87 →
   native stop 61.74", a `sim` with `"ok":true` and `"stop_after":61.74`, then the cross
   firing at BTC 46100 and its closes.
3. Failure case: the closes show `"error":"no fill: …"` (today's SOL book is far from the
   tape's prices), and the cross order ends in `state: "error"` after 3 tries.

Demo at today's prices (PR 2, once wired into `pao app`): the stream's first event is a
`step` with `"step":"source"` saying the tape is rebased onto today's marks (with factors).
Closes fail `TraderCapabilityDenied` with a plain-language reason (builder not onboarded);
each demo order stops after 3 failed backstop closes with `state: "error"`.

Wired into the app (PR 3):
1. Demo: `curl -s -XPOST -H 'content-type: application/json' -d '{"speed":32}' http://127.0.0.1:8400/api/demo`,
   then open `http://127.0.0.1:8400/api/stream?session=demo-N`: a `source` step, two
   `order` events, `armed at mark 59.xx → native stop …`, a `sim` with `"ok":true`, marks.
   It ends with a `step` "replay finished: …" and the stream closes.
2. Live order: POST `{"trader":"4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF","symbol":"SOL","kind":"trailing","params":{"trail_bps":30}}`
   to `/api/orders`, with `/api/stream?trader=4jFc9m…` open: live SOL marks every ~200 ms,
   `armed`, `sim ok` with `stop_after`. `GET /api/orders?trader=4jFc9m…` lists it.
3. Failure cases: the same with `"symbol":"BTC"` gives 422 "…has no BTC position";
   `"kind":"bracket"` gives 422 "bracket orders aren't in the runtime yet";
   `DELETE /api/orders/ord-1` twice: both return it `cancelled`.
