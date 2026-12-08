# Live test steps

The live instance runs origin/main at http://127.0.0.1:8400.

## [delegation]
Until `pao app` serves `/api/delegate`, from `~/Code/rust/pao-live`:
- `cargo run -q --bin pao -- delegation delegate 4oHE2SqJ4udbdGFWodYpBPFbb9GKa9icqT92h4f3zYMZ PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG --app-key 11111111111111111111111111111112`
  -> `"signable": true`, two Phoenix instructions, every check `ok: true`, `lamports_out` 5000.
- Same with `revoke` (no `--app-key`) -> one instruction, signable.
- Failure: replace the owner with `GWK6bHRKQvkdTMip9h4Lr2fvX3cwYwyhiZG2UddyUAWN` -> `"signable": false`,
  `tx_base64: null`, check "connected wallet owns the trader" false, "not simulated".

## app-ui (Ratchet app)
Until `pao app` serves the UI: `python3 -m http.server 8411 --bind 127.0.0.1 -d crates/pao/web`, then use http://127.0.0.1:8411/?mock=1 (invented data, yellow "Mock API" flag in the banner). Once the server merges, use http://127.0.0.1:8400/ with no `?mock`.
- Start screen: black shadow-mode banner on top. "Watch a public trader" lists sample traders; Watch opens one. Paste `abc` in the address box and press Open: an error says it isn't a Solana address.
- Trader view: chart of the mark ticks along; positions and native stop below. In "Arm an order", switch between the five kinds: the grey preview sentence changes and quotes the live mark. Set Trail to 0: the Arm button disables with "Trail must be 1 to 9,999 bps". Arm a trailing stop: it appears in Orders as `armed`; the chart draws a red stop staircase, Events and Simulated transactions fill. Cancel it: state goes to `cancelled`.
- Replay: on the start screen press "Play the replay": trailing stop and BTC cross run; when one fires, a fill row with Phoenix and builder fee appears and Builder fees goes up.
- Wallet: with Phantom or Solflare unlocked, Connect appears top right. In mock mode, opening your own trader and pressing "Delegate the app key" shows the Review with a failing "real transaction" check and no Sign button (the refusal path).
- Wordmark top left reads "Ratchet, Advanced orders for Phoenix"; the tab has a red staircase favicon.
- Open `/?mock=1&api=https://example.com`: the footer says the `?api` was ignored. (failure case)
- Replay card: while the server lists `demo_engine` as a stub, it says the replay streams marks only.
- Ticket: Trail 6000 is refused ("1 to 5,000 bps", the server's range).
- Builder fees: "What would a close pay?" with 10000 USDC of SOL shows Phoenix's taker fee and the builder's 5 bps of the rest. Before the fees route lands it says "the server returned no estimate". (failure case)
- Positions with no Phoenix mark show "no mark", not 0.

## app-server
- http://127.0.0.1:8400/api/health: `mode: "shadow"`, the builder, `builder_onboarded: false`,
  and `stubs` listing what is still stubbed.
- http://127.0.0.1:8400/api/stream?trader=EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU: a
  SOL mark arrives every second. Failure case: http://127.0.0.1:8400/api/stream answers 400
  `give one of trader= or session=`.
- `curl -XPOST -H 'content-type: application/json' -d '{"speed":16}' http://127.0.0.1:8400/api/demo`
  returns a `session_id`; open `/api/stream?session=<id>` to see the tape's SOL and BTC marks.
- http://127.0.0.1:8400/api/trader/not-a-key: 400 `trader is not a Solana address`.

## [runtime]

PR 1 adds the library only; it shows up at http://127.0.0.1:8400 once `pao app` calls it
(follow-up wire-up PR). Until then, from a checkout of main:

1. `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`
2. You should see JSON events: two `order` lines (armed), a `step` "armed at mark 61.87 →
   native stop 61.74", a `sim` with `"ok":true` and `"stop_after":61.74`, then the cross
   firing at BTC 46100 and its closes.
3. Failure case: the closes show `"error":"no fill: …"` (today's SOL book is far from the
   tape's prices), and the cross order ends in `state: "error"` after 3 tries.

## [guard] Ratchet drawdown guard

Not in the app yet (needs the app server's `/api/orders`). From the repo root:

```sh
cargo run --bin shadow -- guard jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j 30 --snapshot --stand-in-builder
```

Expect PnL lines from 0.00 down, `tripped at slot 478301858 ... reached -30.00`, one
`close 26326 SOL lots` whose simulation fills to `position after 0`, then `done`.
Failure case: a limit of `1000` with `--snapshot` never trips and prints `nothing to close`.

In the runtime (once `pao app` sends `/api/orders` to the runtime): arm a drawdown guard on
`jEvUqWNyqSvCMP1Tj6EEDwUurwdur2Vti4GkqBP155j` with max loss `13000`. Within a few marks it
goes to `fired` (`tripped ... reached -13000.00`), one `close 26326 SOL lots` step and its
sim follow. With our builder (not onboarded) every close fails `TraderCapabilityDenied` and
the order ends `error: 3 closes of SOL didn't flatten it`. With max loss `100000` it stays
`armed`, showing PnL from entry and the % of the limit used. Without the app:
`cargo test -p pao --lib runtime::tests::mainnet_guard -- --ignored --nocapture`.
