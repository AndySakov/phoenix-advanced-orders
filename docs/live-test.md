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

## [liqguard]
Until the app shows margin health, from `~/Code/rust/pao-live`:
- `cargo run -q --bin pao -- health 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF`
  -> one SOL long, `margin_ratio` about 25 (effective collateral / maintenance margin; Phoenix
  liquidates under 1), `projected_funding_bps_per_hour` about 0.13, `is_liquidatable: false`.
- Flat trader: `... health 78uctjAoXKCPsV4avwkd78je8Za438bjRMzzZxsFaQyj` -> `margin_ratio: null`, `positions: []`.
- Failure: `... health notakey` -> error, no output JSON.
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
- In the app: open http://127.0.0.1:8400/#/trader/4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF ->
  under "Positions and native stops": Margin ratio about 25×, effective collateral and maintenance
  margin in USDC, Liquidatable no, and a SOL funding row (rate next hour about 0.15 bps, paid in red).
- Ticket -> "Liquidation buffer" -> the sentence shows the ratio now; Arm -> Events shows it armed.
  Set the floor to 1 -> "The floor must be above 1.00×" and Arm disabled.
- Ticket -> "Funding guard" -> the sentence shows what the position pays now.
- Failure: `curl http://127.0.0.1:8400/api/trader/notakey/health` -> 400 "trader is not a Solana address".
- Shadow runs (from `~/Code/rust/pao-live`), floor set above the live ratio so a trim fires:
  `cargo run -q --bin pao -- liqguard buffer 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 30 25 --stand-in-builder`
  -> trim 1 of 21 lots simulates `err none`, then "ratio 34.x" from Phoenix's view_margin after it, "no further trim".
  `... liqguard funding 4jFc9m... SOL 0.1 0 50 --stand-in-builder --reads 1` -> close 42 lots, `err none`, `Done`.
- Failure: drop `--stand-in-builder` -> `Trader(CapabilityDenied)` (our builder isn't onboarded by Phoenix);
  `... liqguard funding 4jFc9m... SOL 1 0 50` -> "no step" (it pays about 0.17 bps/h, under 1).
