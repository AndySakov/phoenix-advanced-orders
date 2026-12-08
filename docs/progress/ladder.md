# [ladder] scale-out

## Done
- `pao::orders::scale_out`: levels fire once each on the position's own mark (at or above for a
  long, at or below for a short). Chunks are fixed in base lots at arming from the position
  then, cumulatively, so levels adding up to 100% close exactly the position and never more.
  Closes are reduce-only IOCs sized from fresh reads, one out at a time; a retry after a partial
  fill closes only the remainder; lots the trader adds later are left alone; a flat or flipped
  position cancels the rest of the ladder.

- `shadow scale-out <trader> <SYMBOL> <recording.det> <PRICE:PCT>...`: levels fire on the
  recording's marks; each close is a Flight-wrapped reduce-only IOC priced from today's live mark
  and simulated against the account as it is now. Saved runs: `data/shadow/scale-out-long-PFaQCg-stand-in.txt`
  (302 lots, 90/91/121, flat at the end), `scale-out-short-aABWRc-stand-in.txt` (638 short,
  50% + 25%, leaves 160), `scale-out-long-PFaQCg-ours.txt` (our builder wasn't onboarded yet:
  `TraderCapabilityDenied` on every close; it was onboarded on 8 Dec).

- Runtime: `OrderSpec::ScaleOut { levels: [{ price, pct }] }` and `runtime/scale_out.rs`
  drive the engine from the runtime's marks and positions, a reduce-only `Tx::Close` per close,
  giving up with `error` after 3 closes that don't take the level's lots.

## Decisions
- Native take-profit legs fit (`shadow scale-out-native`, 2026-12-08). One Flight-wrapped
  transaction can place one `PlacePositionConditionalOrder` per level, each sized in base lots
  (`size_base_lots`) with only the take-profit trigger set, and the conditional-orders account
  holds them side by side next to an existing stop: 3 legs on PFaQ's long (90/91/121 lots), 2 on
  nf6FHe's short, 2 beside aABWR's live stop. About 40k CU per leg. Placement simulates `ok`
  with our builder too (no fill, so no builder fee at placement).
- Limits seen: the account has 8 slots per trader, shared with stops and other legs, so a
  ladder can use at most the free ones. Phoenix accepted a leg already through the mark (a
  long's take profit below the mark); it would fire at once, so the caller must refuse levels
  already reached before placing.
- The runtime places native legs (`Tx::PlaceTakeProfits`, one transaction) on the first
  mark for every level not yet reached. A crossing of a level with a leg waits
  `DEFAULT_BACKSTOP_SLOTS` (20) for Phoenix's keeper, counting its fill like a settled close
  (`ScaleOut::keeper_fills`), then closes only what is left with a reduce-only IOC. In shadow
  mode the keeper isn't simulated, so every backstop closes the whole chunk. Levels already
  reached at the first mark, and every level if the placement fails, are taken with IOCs at
  once. `shadow scale-out` keeps IOCs over recordings.

## Not verified
- GAP for live use: legs left on chain when the ladder ends (flat, done, error) or is cancelled
  are not cancelled yet. In shadow mode nothing is placed; before anything live, cancel the
  remaining legs (`Executor::cancel_stop` by index) on each of those.
- Whether a keeper fill of a native leg pays a Flight builder fee (keeper fills don't go
  through Flight, so probably not).
- How Phoenix sizes a leg once the position is smaller than `max_size`.

## Next
- Cancel a ladder's remaining legs when it ends or is cancelled (needs an async cancel hook in
  `World::cancel`; wait for the [runtime] reland of #62 so the two don't collide).
- When #62 relands: the app's `validate` needs the `ScaleOut` arm (branch `ladder/validate`).
- Refuse, at arming, levels the live mark has already passed if the app wants a warning rather
  than an immediate take-profit (app-ui's preview already warns).
