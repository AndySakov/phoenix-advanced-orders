# [account] progress

Owner: `pao::account` (`crates/pao/src/account.rs`).

## Done
- `trader_view`: decodes a trader account and its conditional-orders account into the
  contract's `TraderView` (positions with side, base lots, size, mark, entry price and
  unrealized PnL; native stops with trigger price and kind; owner, pda index, subaccount,
  position authority, `delegated_to_app`, `swap_disabled`, collateral).
- `read_trader`, `read_wallet`: one `getMultipleAccounts` per 50 traders (trader plus
  conditional-orders account), marks from Phoenix's public `/v1/market/{symbol}/mark-price`.
  `read_wallet` finds a wallet's traders with `getProgramAccounts` filtered on the header's
  `authority`, and keeps only accounts that are the PDA of (owner, pda_index, subaccount).
- `pao account trader|wallet|samples|save` CLI for live checks and fixtures.
- `sample_traders(rpc, metadata, symbol, max)`: delegated traders (position authority not
  the owner) holding a position in `symbol`, those with a native stop-loss leg first. Scans
  trader headers with a narrow `dataSlice` (authority through position_authority), reads
  traders 100 at a time until it has 3 x `max` holders, and reads conditional orders only
  for holders. About 27 s cold on public RPC (was 72 s before the narrow slice), then
  cached 5 minutes per (symbol, max). Concurrent callers wait on one scan.
  Suggestion for app-server: call it once at startup so the first click is cached.

## Checked against Phoenix's API
`GET /v1/view/trader/4jFc9m…` at slot 479066591: `collateralBalance` 25.793414, `entryPrice`
59.84 and `unrealizedPnl` -0.6889 (at mark 59.01) match ours; Phoenix lists unsettled funding
(-0.003735) separately.

## How the numbers are derived
- Entry price: Phoenix's effective entry, `|virtual quote lots| / |base lots|`.
- Unrealized PnL: `base * mark + virtual quote`, Phoenix's own `calculate_unrealized_pnl`,
  in USDC. Unsettled funding is not included.
- Collateral: `trader_state.quote_lot_collateral`, quote lots / 1e6.
- Stop kind: on a long, the below leg is a stop loss and the above leg a take profit
  (reversed on a short). With no position on that market: `trigger_below` / `trigger_above`.
- `mark` is `null` when Phoenix's mark endpoint doesn't answer for that market (the
  contract lists it as a number; the UI should show "no mark").
- Positions on markets missing from `data/exchange/exchange.json` are listed by asset id in
  `unknown_assets` rather than shown with invented sizes.

## Wired into `pao app`
- `/api/trader/{trader}`, `/api/wallet/{owner}/traders`, `/api/sample-traders` call
  `pao::account`; conversions to `app::types` live in `account.rs` so the app module only
  changes handler bodies. 404 for no trader account, 400 for an unknown market, 502 with the
  reason when RPC or Phoenix's API fails.
- `serve()` starts the SOL sample scan at startup.
- Measured on public RPC: trader about 1 s, wallet about 6 s (`getProgramAccounts` by
  authority), samples 27 s cold, 0.03 s cached.

## Status (8 Dec, 20:40 EAT)
Merged: #27 (TraderView), #34 (sample traders), #36 (served by `pao app`). Live on :8400.

## Follow-ups (not done)
- Error responses: `upstream` here and `rpc_failed` (#45) put the error text in the 502
  body. RPC errors are URL-stripped, so no `RPC` key leaks, but with the public tunnel it is
  safer to log the detail and answer a generic message.
- `read_wallet` depends on `getProgramAccounts`; an RPC that disables it breaks the route.
  A fallback over derived PDAs (pda 0..N x sub 0..M) would cover that.
- `scout traders`/`stops` still carry their own copy of the delegated-trader scan;
  they could call `pao::account`.
- Most samples have no stop (the scan stops at 3 x max holders). Scanning all delegated
  traders for stops costs about a minute more, once per 5 minutes.
- `app::types::TraderView` drops the signed `base_lots`, `unknown_assets` and `slot` that
  `pao::account::TraderView` carries; serve the latter directly if the UI needs them.
