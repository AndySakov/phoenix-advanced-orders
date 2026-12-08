# [protect] stream

`pao::orders::auto_protect`, `pao::orders::breakeven`, `pao::templates`.

## Done
- `breakeven::Breakeven`: pure, ticks. Trigger is a price move from entry (`trigger_profit_pct`
  2.0 -> 200 bps via `pct_to_bps`), not a return on margin. Long trigger rounds up, short down,
  so it never fires short of the ask. Fires once: `Moved { stop: entry, replaces }` or
  `KeptLive` when the live stop is already at or past entry (never loosens).
- `auto_protect::AutoProtect`: pure planner over full position reads. Returns `Drop` then
  `Arm` steps; same read twice is a no-op; a flip drops and re-arms on the new side; `symbols`
  limits coverage. The trail itself is the existing `TrailingStop`.
- `templates::templates()`: 5 presets (Protect my gains, Weekend mode, Breakeven after +2%,
  Trailing stop 1%, Cap my loss at $100), each `{ id, name, description, kind, scope, params }`.
  `pao templates` prints them; `GET /api/templates` serves them.
- `POST /api/orders` takes `auto_protect { trail_bps 1..=5000, symbols? }` and
  `breakeven { trigger_profit_pct }` (recorded as stubs until the runtime runs them). A test
  posts every template as an order, so a preset can't name params the API refuses.

- `shadow breakeven <trader> <SYMBOL> <pct> <mark|live>` and `shadow protect <trader> <bps>`.
  Saved runs, all simulated on mainnet and none sent:
  - `breakeven-long-4jFc9m-live-armed-ours.txt`: SOL long 83 lots, entry 59.84, trigger at +2%
    is 61.04. At the live mark of 59.16 it stays armed and sends nothing.
  - `breakeven-long-4jFc9m-at-61.10-ours.txt`: a what-if mark of 61.10 fires it. Cancelling
    the 35.44 stop and placing one at 59.84 (Flight-wrapped) simulates OK, 52,138 CU, and
    leaves `[(1, 5984)]`.
  - `protect-aABWRc-150bps-ours.txt`: 4 positions (ANT, BTC, SOL short, ZEC long). ANT had no
    stop and gets one at 118.65. BTC goes from 48,800 to 47,216 and SOL from 63.00 to 60.07.
    ZEC's own 724.00 stop is already tighter than the trail, so it is kept and nothing is sent.
    Feeding the same read again plans nothing.

## Next
- app-ui: render /api/templates as one-click presets (asked in a PR comment).
- Runtime glue for `auto_protect` and `breakeven` once runtime (#31) lands.

## Follow-ups for other streams
- Presets for `liquidation_buffer`, `funding_guard`, `scale_out` belong with their kinds once
  their params' units are settled ([liqguard], [ladder]); `scale_out` levels depend on the
  position's price, so it may not fit a fixed preset.
