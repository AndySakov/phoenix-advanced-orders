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
    with `TraderCapabilityDenied` (builder not onboarded), and the guard retries it after
    each settle, one at a time.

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

## Next
- Wire `drawdown_guard { max_loss_usdc }` into `POST /api/orders` once the app server lands.
