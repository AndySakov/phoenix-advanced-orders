# app-server live test

Live instance: http://127.0.0.1:8400 (origin/main). Public: https://ratchet-app.teminife.com
once `live.sh` starts it with `--public-host ratchet-app.teminife.com`.

- http://127.0.0.1:8400/api/health: `mode: "shadow"`, the builder, `builder_onboarded: false`,
  and `stubs` listing what is still stubbed.
- http://127.0.0.1:8400/api/stream?trader=EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU: a SOL
  mark every second. Failure: http://127.0.0.1:8400/api/stream is 400
  `give one of trader= or session=`.
- `curl -XPOST -H 'content-type: application/json' -d '{"speed":16}' http://127.0.0.1:8400/api/demo`
  returns a `session_id`; `/api/stream?session=<id>` streams the tape's SOL and BTC marks.
  Without a JSON body it is 415.
- Tunnel host: `curl -H 'Host: ratchet-app.teminife.com' http://127.0.0.1:8400/api/health` is
  200 only with `--public-host ratchet-app.teminife.com`; any other Host is 403
  `forbidden host`.
- Foreign page: a POST with `-H 'Origin: https://evil.example'` is 403 `forbidden origin`.
  `-H 'Origin: https://ratchet.teminife.com'` gets `access-control-allow-origin` back.
- Rate limit: 21 quick POSTs to `/api/orders` with `-H 'CF-Connecting-IP: 203.0.113.9'`: the
  21st is 429 with `Retry-After`.
- Cancel ownership: arm an order in the UI, then
  `curl -i -XDELETE -H 'CF-Connecting-IP: 198.51.100.66' http://127.0.0.1:8400/api/orders/<id>`
  is 403 `order … was placed by someone else`; Cancel in the UI still works.
- Fees: http://127.0.0.1:8400/api/fees counts every filled simulation since the server
  started (`fills`, `simulated_builder_fees_usdc`; the demo's share in `demo_fills`,
  `demo_builder_fees_usdc`). While Phoenix hasn't onboarded our builder, every close fails
  with `TraderCapabilityDenied`, so after "Play the replay" it stays at 0 fills: that is the
  true result, not a stub. `/api/health` lists `stubs: []`.
