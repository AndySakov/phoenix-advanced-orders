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

## Next
- app-ui: render /api/templates as one-click presets (asked in a PR comment).
- Runtime glue for `auto_protect` and `breakeven` once runtime (#31) lands.
- Shadow runs in data/shadow/ for both kinds.

## Follow-ups for other streams
- Presets for `liquidation_buffer`, `funding_guard`, `scale_out` belong with their kinds once
  their params' units are settled ([liqguard], [ladder]); `scale_out` levels depend on the
  position's price, so it may not fit a fixed preset.
