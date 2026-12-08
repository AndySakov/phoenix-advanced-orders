# Live test steps

The live instance runs origin/main at http://127.0.0.1:8400.

## [delegation]
- `curl -s -XPOST -H 'content-type: application/json' http://127.0.0.1:8400/api/delegate -d '{"owner":"4oHE2SqJ4udbdGFWodYpBPFbb9GKa9icqT92h4f3zYMZ","trader":"PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG"}'`
  -> `"signable": true`, two Phoenix instructions, every check `ok: true`, `lamports_out` 5000, a `tx_base64`.
- Same at `/api/revoke` -> one instruction, signable.
- Failure: owner `GWK6bHRKQvkdTMip9h4Lr2fvX3cwYwyhiZG2UddyUAWN` -> `"signable": false`, `tx_base64: null`,
  "connected wallet owns the trader" false. Owner `nope` -> 400.
- `POST /api/delegate/verify` with `{"owner":"HjWoAyZGTbPZz8NfdnB3dvYT8GACiPeVXt2nEb27Zj1e","trader":"27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh","action":"delegate","signature":"5d44ZY1PvNQ5EzoH38J4AxpgbqV4vKYsrrbe8HNrBTdXaqWSR87tyswc8Q696MFkcfLUppFFFvbReosqYHBGSe1v"}`
  -> finalized, two warnings (ComputeBudget, Lighthouse), `swap_disabled: false`, `done: false` (Phoenix's own app left swaps on).
- CLI, same review: `cargo run -q --bin pao -- delegation delegate|revoke <owner> <trader>`.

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
- Replay: once the runtime drives it, a boxed "About this replay" line under the header says how the tape was rebased onto today's marks. Simulated closes that fail (for now `TraderCapabilityDenied`: our builder isn't onboarded) show the full error, wrapped, in Simulated transactions.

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
## [account]

Until `/api/trader` and `/api/wallet/{owner}/traders` are served by `pao app`, check from the
repo root (read-only, public RPC):

- `cargo run --bin pao -- account trader 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF`:
  a SOL long of 0.83, its live mark, entry about 59.84, unrealized PnL, and one
  `stop_loss` at 35.44. `swap_disabled: true`.
- `cargo run --bin pao -- account trader aABWRcogguMZm6HQWbhstYDbTehVj3iWtf58M9W2zrB`:
  four positions (SOL, BTC, ZEC, ANT); on SOL a `take_profit` at 53 and a `stop_loss` at 63
  in the same conditional order (`conditional_id` 1).
- `cargo run --bin pao -- account wallet 88ouqzB3LZH5i7w7Gb9azqKh8dF5GVr31jLCe9mx9iUk`:
  that owner's trader accounts, sorted by pda index then subaccount.
- `cargo run --bin pao -- account samples SOL`: about 30 s the first time, then cached for
  5 minutes: 10 delegated traders with a SOL position (trader, side, size), those with a
  live native stop listed first (`has_stop: true`). `account samples NOPE` prints
  `unknown market NOPE`.
- Failure case: `cargo run --bin pao -- account trader 11111111111111111111111111111111`
  prints `no Phoenix trader account at 1111…`.

Positions held when these were written (8 Dec 2026, about 20:00 EAT) can change; the
fixtures in `data/accounts/trader-*.b64` keep that snapshot for the tests.

## [runtime]

PR 1 adds the library only; it shows up at http://127.0.0.1:8400 once `pao app` calls it
(follow-up wire-up PR). Until then, from a checkout of main:

1. `cargo test -p pao --lib runtime::tests::mainnet -- --ignored --nocapture`
2. You should see JSON events: two `order` lines (armed), a `step` "armed at mark 61.87 →
   native stop 61.74", a `sim` with `"ok":true` and `"stop_after":61.74`, then the cross
   firing at BTC 46100 and its closes.
3. Failure case: the closes show `"error":"no fill: …"` (today's SOL book is far from the
   tape's prices), and the cross order ends in `state: "error"` after 3 tries.
