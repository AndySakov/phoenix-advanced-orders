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
- `templates::templates()`: 7 presets (21:50: added Stay clear of liquidation, Cut expensive funding) (Protect my gains, Weekend mode, Breakeven after +2%,
  Trailing stop 1%, Cap my loss at $100), each `{ id, name, description, kind, scope, params }`.
  `pao templates` prints them; `GET /api/templates` serves them.
- `POST /api/orders` takes `auto_protect { trail_bps 1..=5000, symbols? }` and
  `breakeven { trigger_profit_pct }` (in `runtime::OrderSpec`, checked in `app::types::validate`).
  A test parses and validates every template as an order.
- Runtime (`runtime/protect.rs`): `AutoProtectMachine` runs one runtime trailing machine per
  position the runtime tracks, arming on appear and dropping on flat or flip; it subscribes to
  every market the trader holds. `BreakevenMachine` sends one `Tx::PlaceStop` at entry,
  replacing the live stop; Done on a passing simulation, Error on a failing one.
  `TraderInfo.entries` (virtual quote lots by symbol, same field as #37's) is read by
  `ChainShadow::trader`.
  - Polling: every 30 s the runtime re-reads each trader with a live auto_protect order
    (`World::poll_protected`, simulated closes taken off) and subscribes to any new market, so a
    position opened on Phoenix after arming gets a trail at its next mark.
  - Live runs (mainnet, port 8437), 20:58 on #62 and 21:12 on main with #71: auto_protect armed SOL each time; first run: auto_protect 150 bps on 4jFc9m armed SOL at mark
    59.97 -> native stop 59.07, sim ok 52,017 CU; breakeven 2% read entry 59.84, trigger 61.04.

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
- app-ui offers the presets in the order ticket (#70). Shadow runs landed in #52.

## Follow-ups for other streams
- Presets for `liquidation_buffer`, `funding_guard`, `scale_out` belong with their kinds once
  their params' units are settled ([liqguard], [ladder]); `scale_out` levels depend on the
  position's price, so it may not fit a fixed preset.
