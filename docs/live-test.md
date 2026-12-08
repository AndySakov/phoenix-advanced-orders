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
