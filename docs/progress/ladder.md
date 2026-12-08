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
  50% + 25%, leaves 160), `scale-out-long-PFaQCg-ours.txt` (our builder isn't onboarded:
  `TraderCapabilityDenied` on every close).

- Runtime: `OrderSpec::ScaleOut { levels: [{ price, pct }] }` and `runtime/scale_out.rs`
  drive the engine from the runtime's marks and positions, a reduce-only `Tx::Close` per close,
  giving up with `error` after 3 closes that don't take the level's lots.

## Decisions
- IOCs at the level, not native take-profit legs, for now. Phoenix's position conditional order
  can be sized in base lots (`size_base_lots`), but it holds one trigger per direction; whether a
  position can carry several such orders at once is not verified. Next: simulate placing two
  sized take-profit legs on a real position and decide.

## Next
- `shadow scale-out` over a recording with a saved run in `data/shadow/`.
- Wire `scale_out` into the runtime and `POST /api/orders` once the runtime merges.
