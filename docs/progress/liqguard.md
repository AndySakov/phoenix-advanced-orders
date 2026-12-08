# [liqguard] progress

## Sources (checked live, 2026-12-08)
- Margin health: Phoenix's Hawkeye view program (`RiSeVw3Z…`), `view_margin`, read by
  `simulateTransaction` (`pao::hawkeye::margin`). It returns Phoenix's own effective collateral,
  maintenance margin, risk tier and `is_liquidatable`. Phoenix's risk tiers
  (`phoenix_rise::math::margin::Margin::risk_tier`) make an account liquidatable when effective
  collateral < maintenance margin, so Ratchet's margin ratio is effective collateral / maintenance
  margin and liquidation sits at 1.0.
- Funding: Hawkeye `view_funding` per market (`pao::hawkeye::funding`).
  `projected_1h_funding_rate_micro_bps` read 135_547 for SOL while
  `GET https://perp-api.phoenix.trade/v1/funding/SOL/rates` showed 0.001359% for the last hourly
  interval (= 135_900 micro-bps). Sign: positive means longs pay (a SOL long at a positive rate
  carried unsettled funding of -4399 quote lots).
- `current_funding_rate_micro_bps` did not track the hourly history the same way (SOL read 0,
  then 16_920), so the guard uses the projected 1h rate.

## Done
- `pao::hawkeye` (margin, funding reads), `pao health <trader>` CLI.
- `pao::orders::liquidation_buffer` and `pao::orders::funding_guard`: pure state machines, unit tested.
- `GET /api/trader/{trader}/health`, margin health and funding panel in the trader view, both kinds in the ticket and `OrderSpec`.

## Next
- Wire both kinds into the runtime once #31 lands (they are accepted by `POST /api/orders` and shown in the UI).
- Shadow runs against real traders, saved under data/shadow.
