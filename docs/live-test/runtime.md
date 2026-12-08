# [runtime] live test steps

Until the runtime is wired into `pao app` (PR #46), from a checkout:

1. `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`
2. First line: a `step` with `"step":"source"` saying the tape is rebased onto today's marks,
   with each market's factor. Then two `order` events (armed), a `step` "trailing stop armed
   at mark 59.xx → native stop …" and a `sim` with `"ok":true` and `stop_after`.
3. Failure case: the cross order's closes fail `TraderCapabilityDenied` with the plain-language
   reason (our builder isn't onboarded); the cross ends `"state":"error"` after 3 tries, and
   the trailing order's backstop stops after 3 closes with `"state":"error"`.
