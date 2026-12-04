# Progress

Scope and schedule: `~/Code/go/projectz/omnimarket/docs/phoenix-orders-plan.md` (Saturday rows).
Hard rules: no transaction is ever sent, no Flight builder registered, no wallet funded or
imported, no real keys in the repo. Shadow mode only.

## Decisions (Temi, 2026-12-05)

1. **No live mainnet runs, no funded wallet.** The demo is built entirely from shadow
   simulations against mainnet plus recorded replays. The shadow path must be demo-grade:
   simulate against real public Phoenix trader accounts and real mark moves, and show the
   explanation timeline.
2. **Delegate key: a local keypair.** The Privy policy is described in the README as the
   production design.
3. **Flight builder at 5 bps is wanted, but not registered.** Registering needs an on-chain
   transaction from a funded wallet. What it needs is below, for Temi to decide later.

### What registering a Flight builder needs

From `phoenix-rise-ix-0.17.0/src/flight/register_builder.rs:122-149`, Phoenix's docs and
mainnet reads on 2026-12-05:

- **One transaction**, `register_builder(trader_pda_index, subaccount_index, fee_bps)`,
  signed by the builder authority as a **writable signer** (it pays). Accounts: Flight global
  state, Phoenix program, builder authority, the builder's Phoenix trader account
  (writable), the new `builder_state` PDA (`[phoenix_program, authority, "builder_state"]`
  under Flight), System program. The docs route it through the dashboard at
  https://flight.phoenix.trade.
- **A Phoenix trader account must already exist** for the builder authority. Inferred, not
  stated in the docs: `register_builder` passes the trader account as an existing writable
  account and creates only `builder_state`. The docs say only that registration "ties your
  wallet ... to a Phoenix trader account".
- **Getting that trader account** (docs, `sdk/register.md`, referral program page):
  - Phoenix app sign-up with a referral code. Codes come from traders with at least $10,000
    lifetime volume.
  - SDK with a referral code: `POST /v1/referral/activate-tx`. The authority signs.
  - SDK without a referral code: `POST /v1/exchange/build-register-ixs` then
    `POST /v1/exchange/send-register-ixs`, with a payer for fees and rent.
  - Not stated whether the no-referral path is open to anyone, or whether it works for a
    builder's own wallet. **Ask on Phoenix Discord.**
- **SOL needed** (none stated in the docs; from mainnet):
  - `builder_state`: 216 bytes. Rent-exempt minimum `getMinimumBalanceForRentExemption(216)`
    = 1,747,520 lamports (0.00175 SOL). Of 184 accounts of that size under Flight, 124 hold
    2,394,240 and 56 hold 1,747,520. That they are builder states is inferred from size and
    count, not decoded.
  - Phoenix trader account: 320 bytes (checked on `8VSZQ8VW...`). Rent-exempt minimum
    2,275,840 lamports (0.00228 SOL); that account holds 2,837,184.
  - Plus signature fees (5,000 lamports each) and any priority fee.
  - **Budget about 0.01 SOL** for the trader account, `builder_state` and a few
    transactions. Collateral is not required to register, per the docs; fees accrue as
    collateral on the builder's trader account.
- **Fee:** set at registration (5 bps planned), changeable later with `update_fee`. No cap
  documented. The SDK rejects overrides above 10,000 bps on the client only.
- **Payouts:** direct fees (market orders, crossing limit orders) land in the same
  transaction. Conditional-order fills (our ratcheted stops) pay as pending, T+1, and must be
  claimed by the builder authority before withdrawal.
- The docs recommend a fresh, empty wallet as the builder authority.

## Step 1: workspace, triggers, det, mark feed (done)

Works:
- Workspace with `phoenix-rise = "=0.17.0"` (features `api`, `ws`, `tx-builder`, `events`)
  and OmniMarket's `det` and `types` path-depended. They build together.
- `crates/triggers`: vendored from OmniMarket `bab8805` with the key swap. `Address` becomes
  `AssetId = u32`, keccak becomes sha256, `block_number`/`block_time_ms` become
  `slot`/`time_ms`. Added `Kind::StopLossShort` (fires at or above).
- `crates/pao`: `MarkTick` (fixed binary layout, exact `f64` bits), the live feed from
  `PhoenixWSClient::subscribe_to_mark_price`, a single-threaded core read through
  `det::EventSource`, recording to a det log file and replay.
- `marks record <secs> <out> [SYMBOL...]`, `marks replay <file>`, `marks dump <file>`.

Verified:
- `cargo test`: triggers 8/8 (including a literal sha256 firing id computed independently in
  Python), pao 4/4.
- Recorded 60s of live SOL and BTC marks (`data/marks/sol-btc-60s.det`, 15.8 KB). Replay
  reproduced the live summary exactly. The fixture test asserts the literal summary and that
  a core that stops early diverges.

Findings:
- The mark channel pushes about every 50ms and repeats the last mark. 60s gave 1,172 BTC
  ticks but only 258 distinct (slot, slot index) updates. The core counts both.
- det's `object_store` enables rustls' aws-lc-rs and Phoenix's reqwest enables ring, so
  rustls can't pick a provider. `pao::init_tls()` installs aws-lc-rs at startup.
- No auth was needed for the mark-price WS channel.

## Open questions

- Whether `register_builder` really needs a pre-existing trader account, and whether the
  no-referral registration path is open (ask Phoenix).

## Blockers

None.
