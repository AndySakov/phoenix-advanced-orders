# [guard] Ratchet's drawdown guard

`pao::orders::guard::DrawdownGuard`: an account-level stop. It watches every position on one
trader account and the marks of their markets. When unrealized loss reaches `max_loss` it
closes every position with reduce-only IOCs, one close in flight per position, each sized from
a fresh read.

## Done
- State machine with unit tests (`cargo test -p pao --lib orders::guard`).
- PnL is Phoenix's formula, `base_lots * mark + virtual_quote_lot_position` in quote lots,
  read from the trader account. A position without an entry cost is priced from the arming
  snapshot: the mark held when it was first read, or the first mark after. Lots added or
  flipped later keep that snapshot. `GuardView.detail` and each position's `basis`
  say which. Funding isn't counted.
- `shadow guard <trader> <max_loss_usdc> [recording.det] [--snapshot]`. Saved runs over
  `data/marks/sol-btc-fresh-600s.det`, trader `jEvUqW…` (26,326-lot SOL long, entry 111.79):
  - `data/shadow/guard-snapshot-long-jEvUqW-stand-in.txt`: limit 30 USDC from the arming
    mark, trips at slot 478301858 (-31.59), one close fills all 26,326 lots, then done.
  - `data/shadow/guard-entry-long-jEvUqW-stand-in.txt`: limit 13,150 USDC from entry (the
    position starts the recording at -13,141.31), trips at slot 478300844 (-13,151.84),
    same close.
  - `data/shadow/guard-snapshot-five-markets-5UZuLi-stand-in.txt`: five positions (SOL and
    BTC from the recording; ETH, ZEC, JTO pinned at their live marks), limit 40 USDC, trips
    at slot 478301830 (-41.94). Five closes each fill to 0, then done.
  - `data/shadow/guard-entry-long-jEvUqW-ours.txt`: same with our builder. Every close fails
    with `TraderCapabilityDenied` (the builder wasn't onboarded yet), and the guard retries it after
    each settle, one at a time. Since then our builder was onboarded on 8 Dec (a deposit), and closes through it now pay the builder fee.

- The PnL formula and the account fields match Phoenix's API to the quote lot:
  `/v1/view/trader/jEvUqW…` on 2026-12-08 gave unrealizedPnl -13,870,542,500 quote lots for
  the same position at the API's own mark (unit test
  `the_formula_and_account_fields_match_phoenix_api_for_a_real_trader`). Our price-to-quote-lots
  conversion isn't covered by that check.

## Follow-ups (watchdog, #25)
- A position with no mark keeps `pnl()` at `None`, so the guard can't trip, and marks never
  go stale. The runtime wiring (#37) subscribes to every market the trader holds when the
  order is armed. Positions opened later, and a stale feed, aren't handled.
- `Step`, `Position` and `ConfigError` aren't `Serialize`. The runtime's `OrderSpec` carries
  `drawdown_guard { max_loss_usdc }`.
- Close retries aren't capped in the state machine. The runtime caps them at 3 per market (#37).

## Not verified
- Close limits are the live mark ±1%, because the simulation runs against today's book, not
  the recorded one.

- Runtime: `drawdown_guard { max_loss_usdc }` arms through `pao::runtime` (`runtime/guard.rs`).
  It is account level: no position needed in the posted symbol, and the runtime subscribes to
  marks for every market the trader holds. `TraderInfo.entries` carries each position's base lots
  and `virtual_quote_lot_position` from the same chain read, so a guard armed after another
  order's simulated partial close prices the rest at its own entry (the runtime's cached
  size moves with fills, the entry pair doesn't; `a_guard_armed_after_a_partial_close_*`). On every tick the guard is
  given every market's latest mark the runtime holds, so one armed mid-stream measures from
  its first tick of any market (`a_guard_armed_mid_stream_*`). The entry price is kept across simulated
  partial fills. The order's `detail` is refreshed each whole percent of the limit used (the
  runtime publishes an order event on every detail change). After 3 closes of one market
  in a row that don't reduce it, it ends in `error`; a partial fill resets the count
  (`partial_closes_that_make_progress_*`). Tests over the demo tape: `runtime::tests::the_guard_*` and
  `when_its_closes_fail_the_guard_*`.

- Runtime against mainnet (`runtime::tests::mainnet_guard_*`, ignored, needs network): live
  marks, entries read from chain, stand-in builder. `jEvUqW…` at a 13,000 USDC limit trips on
  the first marks and one close of 26,326 lots fills in simulation, then done. Output in
  `data/shadow/guard-runtime-live-jEvUqW-stand-in.txt`.

## Follow-ups (watchdog, #37)
- Done by #79: the runtime re-reads the trader whenever an order is added, so a guard
  sees markets opened since the trader's first order. Markets opened after the guard is
  armed still aren't watched.
- Marks never go stale (watchdog, #84). The guard measures from every market's latest mark,
  so a dead feed for one market keeps its last price. Ignore marks older than N slots.
  BLOCKED: needs Temi to pick N. Nothing in the code sets how old a mark may be, and the rules
  rule out inventing one. With N chosen it's a few lines in `runtime/guard.rs`.
