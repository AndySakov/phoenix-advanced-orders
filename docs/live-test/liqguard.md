# [liqguard] live test

## Margin health and funding (CLI, PR #43)
From `~/Code/rust/pao-live`:
- `cargo run -q --bin pao -- health 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF`
  -> one SOL long, `margin_ratio` about 25 (effective collateral / maintenance margin; Phoenix
  liquidates under 1), `projected_funding_bps_per_hour` about 0.15, `is_liquidatable: false`.
- Flat trader: `... health 78uctjAoXKCPsV4avwkd78je8Za438bjRMzzZxsFaQyj` -> `margin_ratio: null`, `positions: []`.
- Failure: `... health notakey` -> error, no output JSON.

## In the app (PR #48)
- Open http://127.0.0.1:8400/#/trader/4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF -> under
  "Positions and native stops": Margin ratio about 25×, effective collateral and maintenance margin
  in USDC, Liquidatable no, and a SOL funding row (rate next hour about 0.15 bps, paid in red).
- Ticket -> "Liquidation buffer": the sentence shows the ratio now. Arm -> Events shows it armed.
  Set the floor to 1 -> "The floor must be above 1.00×" and Arm disabled.
- Ticket -> "Funding guard": the sentence shows what the position pays now.
- Failure: `curl http://127.0.0.1:8400/api/trader/notakey/health` -> 400 "trader is not a Solana address".

## Shadow runs (PR #51)
From `~/Code/rust/pao-live`, floor set above the live ratio so a trim fires:
- `cargo run -q --bin pao -- liqguard buffer 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 30 25 --stand-in-builder`
  -> trim 1 of 21 lots, `err none`, then "ratio 34.x" from Phoenix's view_margin after it, "no further trim".
- `... liqguard funding 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL 0.1 0 50 --stand-in-builder --reads 1`
  -> close 42 lots, `err none`, `Done`.
- Failure: drop `--stand-in-builder` -> `Trader(CapabilityDenied)` (Phoenix hasn't onboarded our builder);
  `... liqguard funding ... SOL 1 0 50` -> "no step" (it pays about 0.17 bps/h, under 1).

## In the runtime (PR #64)
In the app first, then the CLI with a stand-in builder so fills succeed in simulation.
- Open http://127.0.0.1:8400/#/trader/4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF. In "Arm an order" pick SOL and
  "Liquidation buffer", set "Keep margin ratio above (×)" to 40 (the account sits near 26×), click "Arm order".
  Within about 15 s the Orders table shows trim 1. The app uses our builder, which Phoenix hasn't onboarded, so
  each trim fails in simulation with `TraderCapabilityDenied`; after 3 the order shows Error with that reason.
- "Funding guard" with "Max funding paid (bps/h)" 0.0001 and "For at least (min)" 0 fires on the first read,
  then fails the same way.
- Failure in the ticket: "Keep margin ratio above (×)" 1 -> refused, "The floor must be above 1.00×".
From `~/Code/rust/pao-live`:
- `cargo run -q --bin pao -- liqguard runtime 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF SOL '{"kind":"liquidation_buffer","params":{"min_margin_ratio":30,"trim_pct":25}}' --secs 50 --stand-in-builder`
  -> "trim 1: ratio 25.9× under 30.00×", sim ok with a 21-lot fill, then "watching: Phoenix's margin after the simulated fill ratio 34.6×".
- Same with `"min_margin_ratio":40` -> after trim 1, "held ... Trim 2 (16 lots) is not simulated: it needs the earlier fill on chain first".
- Funding: `... '{"kind":"funding_guard","params":{"max_funding_bps_per_hour":0.1,"sustain_minutes":0.5,"close_pct":50}}' --secs 60 --stand-in-builder`
  -> "the clock started", "over ... for 15 s so far", then a 42-lot close and Done.
- Failure: drop `--stand-in-builder` -> each trim fails `TraderCapabilityDenied`; after 3, "order Error: 3 trims failed".
