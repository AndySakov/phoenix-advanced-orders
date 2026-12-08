# [guard] drawdown guard

`pao::orders::guard::DrawdownGuard`: an account-level stop. It watches every position on one
trader account and the marks of their markets. When unrealized loss reaches `max_loss` it
closes every position with reduce-only IOCs, one close in flight per position, each sized from
a fresh read.

## Done
- State machine with unit tests (`cargo test -p pao --lib orders::guard`).
- PnL is Phoenix's formula, `base_lots * mark + virtual_quote_lot_position` in quote lots,
  read from the trader account. A position without an entry cost is priced from the first
  mark after it was read (arming snapshot). `GuardView.detail` and each position's `basis`
  say which. Funding isn't counted.
- `shadow guard <trader> <max_loss_usdc> [recording.det] [--snapshot]`. Saved runs over
  `data/marks/sol-btc-fresh-600s.det`, trader `jEvUqW…` (26,326-lot SOL long, entry 111.79):
  - `data/shadow/guard-snapshot-long-jEvUqW-stand-in.txt`: limit 30 USDC from the arming
    mark, trips at slot 478301858 (-31.59), one close fills all 26,326 lots, then done.
  - `data/shadow/guard-entry-long-jEvUqW-stand-in.txt`: limit 13,150 USDC from entry (the
    position starts the recording at -13,141.31), trips at slot 478300844 (-13,151.84),
    same close.
  - `data/shadow/guard-entry-long-jEvUqW-ours.txt`: same with our builder. Every close fails
    with `TraderCapabilityDenied` (builder not onboarded), and the guard retries it after
    each settle, one at a time.

## Not verified
- Our PnL against Phoenix's own API figure for the same trader.
- Close limits are the live mark ±1%, because the simulation runs against today's book, not
  the recorded one.

## Next
- Wire `drawdown_guard { max_loss_usdc }` into `POST /api/orders` once the app server lands.
