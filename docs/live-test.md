# Live test steps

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
