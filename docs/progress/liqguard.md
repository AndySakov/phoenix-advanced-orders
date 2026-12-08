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

- `pao liqguard buffer|funding`: shadow runs on a real trader. Each close is the Flight-wrapped
  reduce-only IOC, simulated with Hawkeye `view_margin` after it in the same transaction, so the run
  shows Phoenix's ratio after the fill. Saved runs: `data/shadow/liqguard-*`. On 4jFc9m… (SOL long,
  83 lots, ratio 25.70) a 25% trim simulated fine with the stand-in builder and Phoenix put the ratio
  at 34.39. With our builder the same trim failed `Trader(CapabilityDenied)` (not onboarded yet then). Since then our builder was onboarded on 8 Dec (a deposit), and closes through it now pay the builder fee.

- Runtime: both kinds run in `pao::runtime` (`runtime/health.rs`). The world reads Phoenix's margin
  and funding through `Shadow::health` every 15 s (by mark arrival time) for traders with these
  orders. After a simulated fill it takes Phoenix's margin from the close simulated with
  `view_margin` after it (`Shadow::margin_after`), because the chain never sees the fill. A second
  trim is reported, not simulated. Three failed simulations put an order in Error. Live runs:
  `data/shadow/liqguard-runtime-*`.

## Next
- Armed from the app: `POST /api/orders` runs both kinds on the runtime (#71, #64). Until our builder was onboarded on 8 Dec, every close failed `TraderCapabilityDenied` and the orders ended in Error after 3 tries. Closes through it now pay the builder fee.
