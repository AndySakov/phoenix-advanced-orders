# live-ui-fix

1. Refused live send. Open https://ratchet-app.teminife.com/?mock=1&refuse=1&seed=1#/trader/27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh?tab=orders. Open orders shows the trailing stop with a red `not placed` chip, "not placed. Phoenix rejected it in the check, so Ratchet didn't send it.", and a Dismiss button. Transactions shows a Live row, `Not sent`, with the same reason. On the real live trader, the same shows the first time a live placement is refused.
2. Reload. Arm any order on a trader, reload the page: Transactions still lists what happened before the reload, with the times it happened, under "Connected to live prices".
3. One trail per position. On a trader with a SOL position, arm Auto-protect, then a Trailing stop on SOL: refused with "This SOL position already has a trailing stop from Auto-protect (ord-N). Cancel it first: …". Cancel Auto-protect and the trailing stop arms. Time exit, cross and breakeven still arm next to a trail.
