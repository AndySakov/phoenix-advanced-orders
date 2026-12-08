# [fees] progress

## Done
- `pao::fees` (PR 1):
  - `builder_fee_quote_lots(quote, phoenix_fee)`: 5 bps of proceeds after Phoenix's fee, rounded
    down. Test: the README's measured close, 1,042,411,600 quote lots with a Phoenix fee of
    328,360, gives 521,041.
  - `taker_fee_rate(snapshot, symbol)` reads `takerFee` from `data/exchange/snapshot.json`
    (SOL 0.00035, EURUSD/GBPUSD/USDJPY 0.000035). `estimate(volume_usdc, rate)` is the calculator.
  - `FillLots::from_simulation` sums our trader's `TradeSummary` events and the collateral it
    transferred out (Flight's builder fee). `to_fill` gives the API's `fill` shape in USDC.
  - `Ledger` keeps fills by order, with totals overall and per order. `FeesView` is the
    `GET /api/fees` body.
  - `builder_status(rpc, builder)` reads `builder_state` (owner Flight, fee_bps) and the
    builder's trader account (`CAN_DEPOSIT`). `onboarded` = registered at 5 bps and can deposit.
  - `pao fees [--volume USDC] [--symbol SOL] [--builder PUBKEY]` prints both.

- `pao report [dir]` (PR 2): one Markdown table of every saved run in `data/shadow`: builder,
  transactions simulated, failed, fills, builder fees in the run, failure names. Reads the five
  line formats the shadow binaries print, and counts the demo's folded backstop retries.
  Output saved in `docs/shadow-runs.md`. Test: the saved demos match their own summary lines
  (ours 78 simulated, 77 failed; stand-in 3 ok, 0.1488 USDC from the printed per-fill fees).

## Observed
- 2026-12-08 19:55 EAT, `pao fees`: our builder `FcweyJ…` has `builder_state` owned by Flight with
  fee_bps 5, and trader account `27M9Ac…` exists with CAN_DEPOSIT false: not onboarded. The
  stand-in `E32qxm…` reads as onboarded (CAN_DEPOSIT true).
- Later on 2026-12-08 Phoenix onboarded our builder (a deposit). `pao fees` on 2026-12-09 00:55 EAT:
  trader account `27M9Ac…` CAN_DEPOSIT true, "onboarded: a fill can pay this builder".
- The measured close's Phoenix fee (328,360 on 1,042,411,600, about 3.15 bps) is below SOL's
  listed taker fee of 3.5 bps. Trader accounts carry a `taker_fee_override_multiplier`, so the
  calculator says it uses the listed rate and that a trader with an override pays a different
  Phoenix fee. Not investigated further.

- `/api/fees` and `/api/health` wired (#49): a task records every `sim` event with a fill that
  the runtime publishes (`Runtime::published()`, live and demo) into the ledger. `/api/fees` returns `FeesView` with the live builder read and, given
  `?volume=&symbol=`, an estimate at that market's listed taker fee. `builder_onboarded` comes
  from the same cached read.

## Next
- README could link `docs/shadow-runs.md` (left out to avoid README conflicts during the sprint).
