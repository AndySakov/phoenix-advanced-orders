# [liqguard] live test

## Margin health and funding (CLI, PR #43)
From `~/Code/rust/pao-live`:
- `cargo run -q --bin pao -- health 4jFc9mvciEyVPYmtRMkvt9x935i7K75uj55GwngHvMAF`
  -> one SOL long, `margin_ratio` about 25 (effective collateral / maintenance margin; Phoenix
  liquidates under 1), `projected_funding_bps_per_hour` about 0.15, `is_liquidatable: false`.
- Flat trader: `... health 78uctjAoXKCPsV4avwkd78je8Za438bjRMzzZxsFaQyj` -> `margin_ratio: null`, `positions: []`.
- Failure: `... health notakey` -> error, no output JSON.
