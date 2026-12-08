# [ladder] scale-out

## Done
- `pao::orders::scale_out`: levels fire once each on the position's own mark (at or above for a
  long, at or below for a short). Chunks are fixed in base lots at arming from the position
  then, cumulatively, so levels adding up to 100% close exactly the position and never more.
  Closes are reduce-only IOCs sized from fresh reads, one out at a time; a retry after a partial
  fill closes only the remainder; lots the trader adds later are left alone; a flat or flipped
  position cancels the rest of the ladder.

## Decisions
- IOCs at the level, not native take-profit legs, for now. Phoenix's position conditional order
  can be sized in base lots (`size_base_lots`), but it holds one trigger per direction; whether a
  position can carry several such orders at once is not verified. Next: simulate placing two
  sized take-profit legs on a real position and decide.

## Next
- `shadow scale-out` over a recording with a saved run in `data/shadow/`.
- Wire `scale_out` into the runtime and `POST /api/orders` once the runtime merges.
