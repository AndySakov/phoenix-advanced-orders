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

## [fees]
- In the app (http://127.0.0.1:8400): open any trader, scroll to **Builder fees**. Expect builder
  `FcweyJ…` "registered, 5 bps", **Can collect fees** "not yet: Phoenix hasn't onboarded its
  trader account", simulated builder fees 0. Enter 10000 USDC of SOL, press **Estimate**: Phoenix
  3.5 bps = 3.500000 USDC, builder 4.998250 USDC. Pick EURUSD if listed: 0.35 bps.
- Raw: http://127.0.0.1:8400/api/fees?volume=10000&symbol=SOL. Failure case:
  `?volume=10000&symbol=NOPE` is a 400 `no listed taker fee for NOPE`; `?volume=-1` is a 400.
- Builder state and the fee calculator, from the CLI (reads only, nothing is sent):
  `cargo run --bin pao -- fees --volume 1000000` from the repo root. Expect our builder
  `FcweyJ…` with `builder_state … owned by Flight, fee_bps 5`, `trader account … CAN_DEPOSIT
  false` and `not onboarded`, then `Phoenix fee 350.0000 USDC, builder fee 499.8250 USDC`.
- Onboarded case: add `--builder E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ` (the stand-in).
  Expect `CAN_DEPOSIT true` and `onboarded`.
- Listed fee by market: `--symbol EURUSD --volume 50000` shows a 0.35 bps Phoenix fee.
- Failure case: `--symbol NOPE` fails with `NOPE is not in the snapshot`.
