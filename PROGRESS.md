# Progress

Scope and schedule: `~/Code/go/projectz/omnimarket/docs/phoenix-orders-plan.md` (Saturday rows).
Hard rules: no transaction is ever sent by us, no wallet funded or imported, no real keys in
the repo. Shadow mode only. Since 2026-12-06 Temi may register the Flight builder himself,
from his own wallet, through `pao register-page`: his wallet signs and sends, we never hold
or see his key.

## Decisions (Temi, 2026-12-05)

1. **No live mainnet runs, no funded wallet.** The demo is built entirely from shadow
   simulations against mainnet plus recorded replays. The shadow path must be demo-grade:
   simulate against real public Phoenix trader accounts and real mark moves, and show the
   explanation timeline.
2. **Delegate key: a local keypair.** The Privy policy is described in the README as the
   production design.
3. **Flight builder at 5 bps is wanted, but not registered.** (Registered by Temi on
   2026-12-06; see "Builder registered".) Registering needs an on-chain
   transaction from a funded wallet. What it needs is below, for Temi to decide later.
4. **(Second round)** Shadow runs may name a real registered builder's public key, behind
   an explicit flag, to show the full Flight path. Attempt registration in simulation and
   stop before any send. Add an engine-side keeper backstop after `Crossed`.

### What registering a Flight builder needs (simulated 2026-12-05)

`cargo run --release --bin register` simulates each case against mainnet with signature
checks off. Nothing is signed or sent. Output: `data/shadow/register-builder.txt`. Our
local key is `ETau6papGMVudoPYbdDJF9a2hQGvC2tXjFu5DFfpeo9Q` (`keys/delegate.json`, git-ignored,
0 lamports, no trader account, no builder_state).

| Case | Result |
|---|---|
| 1. `register_builder` for our key, our key pays | `AccountNotFound`: the fee payer has no lamports |
| 2. same, a funded public wallet pays the fee | Flight `InvalidAccountData`: **no trader account, no builder** |
| 3. `register_trader` (funded wallet pays its rent) + `register_builder` for our key | trader registers; builder fails `Transfer: insufficient lamports 0, need 1747520`: **rent is the only failure left** |
| 4. `register_trader` for our key, 128 positions | OK, account 5,360 bytes, rent 27,879,040 lamports |
| 4b. same, 1 position | OK, account 1,520 bytes, rent 8,371,840 lamports |
| 5. control: a funded wallet with a trader account registers a builder | OK, `builder_state` 216 bytes, 1,747,520 lamports, fee_bps 5 |
| 6. control: a funded wallet registers a fresh 1-position trader and a builder on it, one transaction | OK, 33,196 CU; the authority paid exactly **10,124,360 lamports** |

Findings:
- **The trader-account prerequisite is real**: Flight refuses `register_builder` without
  the builder's Phoenix trader account (case 2).
- **No referral needed** to register a trader account directly on chain: `register_trader`
  succeeded with no referral account, and it doesn't even need the authority's signature;
  any payer can create it (cases 3, 4). Referral codes only gate the app and API sign-up
  paths.
- **A 1-position trader account works** for a builder (case 6). It only collects fees.
- `register_builder` makes the builder authority pay `builder_state` rent itself, so the
  authority must hold SOL. A separate payer can't cover it (case 3).

**Superseded (2026-12-06): use `pao register-page`** (see "Register page"). Kept for the
reasoning. The original steps for Temi, if you decide to register (the only step left is a
real send):
1. Pick the builder authority. Our local key is the obvious one (the docs recommend a
   fresh, empty wallet); it is git-ignored and has never signed anything.
2. Fund it with **0.0102 SOL** minimum. That covers the 0.01012436 SOL measured in case 6
   (8,371,840 + 1,747,520 + 5,000 lamports), plus margin for a priority fee. 0.015 SOL is
   comfortable.
3. Send one transaction signed by that key: `register_trader(payer = key, trader = key,
   max_positions 1, pda 0, sub 0)`, then `register_builder(trader_pda_index 0,
   subaccount_index 0, fee_bps 5)`. This is case 6 with our key in place of the control
   wallet; `crates/pao/src/bin/register.rs` builds both instructions. Use pda 0 / sub 0,
   because `Executor` assumes the builder's trader account is there.
4. After that, drop `--stand-in-builder` and point `Executor` at our key.

Other notes:
- **Fee:** set at registration (5 bps), changeable later with `update_fee`. No cap
  documented. The SDK rejects overrides above 10,000 bps on the client only.
- **Payouts:** a market order's builder fee lands in the same transaction: 5 bps of
  proceeds after Phoenix's fee (see the stand-in section). Conditional-order fills (our
  ratcheted stops) pay as pending, T+1, and the builder authority must claim them.
- ~~Not verified: that a freshly registered 1-position builder trader account receives a
  Flight fee.~~ Answered 2026-12-06: it doesn't until Phoenix onboards it (no `CAN_DEPOSIT`;
  see "Our builder as the default"). Phoenix onboarded our builder on 2026-12-08 (a deposit).

## Step 1: workspace, triggers, det, mark feed (done)

Works:
- Workspace with `phoenix-rise = "=0.17.0"` (features `api`, `ws`, `tx-builder`, `events`)
  and OmniMarket's `det` and `types`. They were path-depended at first; they are now vendored
  (see "CI").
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

## Step 2: shadow executor (done)

Works:
- `scout exchange`: saves `/v1/exchange` and the exchange snapshot as fixtures
  (`data/exchange/`). The executor builds offline from them.
- `scout traders SOL`: finds real trader accounts with a delegated position authority and an
  open position. On 2026-12-05: 74,439 trader accounts, of which 15,202 have a position
  authority that isn't the owner wallet (Phoenix app embedded wallets, presumably). Uses
  `getProgramAccounts` with a memcmp on the trader discriminant and a 224-byte header slice,
  then `getMultipleAccounts`. Public RPC answered it.
- `executor`: a reduce-only IOC built with `PhoenixTxBuilder::place_market_order`
  (`OrderFlags::ReduceOnly`), signed by the position authority, with the owner's trader PDA.
  It is wrapped with `PhoenixFlightClient::try_wrap_order_instruction(ix, signer, true)`,
  built from the snapshot's exchange store for the root authority, with a placeholder
  builder (`sha256("phoenix-advanced-orders:placeholder-builder")` =
  `DHpcEp8wdEiLGgoXwt7H23cKBgqe5kktCYRqzEs3VQaB`). The transaction is legacy with zeroed
  signatures and a 1M CU limit, simulated with `sigVerify: false`,
  `replaceRecentBlockhash: true` and `innerInstructions: true`. Phoenix events are decoded
  with the spike's decoder (`events.rs`).
- The local delegate is a fresh keypair at `keys/delegate.json` (git-ignored, holds
  nothing, never signs). It differs per machine.
- `shadow close <trader> SOL live [percent]`: reads the trader account from chain and the
  live mark from the WS. It simulates the close five ways. Runs saved in `data/shadow/`.

Verified (simulations against mainnet, 2026-12-05, slots 477551646-477551667):

| Trader | Signer | Wrapped | Result |
|---|---|---|---|
| `M5dSGm…` long 1,159 lots (11.59 SOL) | its real position authority `4AfGJy…` | no | **success**, 231,690 CU. Sold 1,159 lots for 651.8216 USDC (avg 56.24, mark 56.17), fee 0.205324 |
| same | same | Flight | `InvalidAccountData` in Flight, 11,230 CU, Phoenix never invoked |
| same | our local delegate | no | `IncorrectAuthority` from Phoenix |
| same | our local delegate | Flight | `InvalidAccountData` in Flight |
| same | owner wallet, no position-authority tail | Flight | `InvalidAccountData` in Flight |
| `nf6FHe…` short 100 lots (1 SOL) | its real position authority | no | **success**, 147,927 CU. Bought 100 lots for 56.31 USDC (mark 56.25), fee 0.017738, position after 0 |

So:
- **A position authority can place a reduce-only market order on chain** (a plan item that
  was unverified).
- **Phoenix rejects a key the trader didn't delegate to** (`IncorrectAuthority`).
- **The Flight failure is the unregistered builder**, not the position-authority path: the
  owner-signed wrap fails the same way, and the placeholder's `builder_state`
  (`64JGpJAm…`) doesn't exist on chain.
- An IOC limited at mark ±1% didn't fill when I fed a stale mark (56.0 against a market of
  about 56.6). The limit works; shadow runs now take the live mark.

Golden test (`tests/golden_ix.rs`, `data/golden/reduce_only_ioc.txt`):
- Literal checks: Phoenix `place_market_order` and Flight `proxy_instruction`
  discriminants, computed in Python as `sha256("global:<name>")[..8]`; the position
  authority is the only signer; the trader PDA is writable; 1,159 lots and client order ID
  1 are in the data; Flight's data is its discriminant followed by the inner data verbatim;
  the wrap adds two tail accounts (`Hy4AQX…`, `J1sGrE…`).
- Then the full rendering (program, accounts with flags, data hex) is compared against the
  golden file.

Recording: `data/marks/sol-btc-600s.det` (10 minutes, 2,711 distinct updates per market,
SOL 56.32 to a high of 57.07 and back to 56.43). It replays to its live summary.

## Step 3: TrailingStop state machine (done)

Works (`crates/pao/src/trailing.rs`):
- Pure, in integer ticks. Long and short. The trail is bps or ticks. Stops are rounded away
  from the mark (long `floor(high * (10000 - bps) / 10000)`, short `ceil(...)`), so a stop
  is never tighter than asked.
- A ratchet happens only when the stop improves by at least `min_step` ticks, and at most
  once per `min_interval_slots`. A rate-limited run is reported once, and the stop catches
  up on the first allowed mark. Stops never loosen.
- Once the mark reaches the live stop, it reports `Crossed` and does nothing more. Phoenix's
  keeper fires the native stop.
- Steps: `Armed`, `NewHigh`, `Ratcheted`, `RateLimited`, `Crossed`. `Armed` and
  `Ratcheted` each need a transaction (step 4).
- Slots are the clock for the rate limit: they're recorded in each mark, so replay is exact.
- `core::run_trailing`: reads marks through det, skips the server's repeated frames,
  converts marks to ticks with the SDK's `MarketCalculator::price_to_ticks` (Decimal,
  round to nearest), and drives any number of trailing stops.

Verified:
- 10 unit tests on literal prices: arming and rounding for long and short (SOL 56.07 at
  0.30%: 5590 and 5624; BTC 45,906 short: 46,044), exact trails, tick trails, ratchets up
  and down, the minimum step, rate limiting and catch-up, crossing as terminal, and bad
  configs.
- Replay test over the 10-minute recording, through `det::Replay`, pins the whole
  timeline for three stops: SOL long 0.30%, SOL long 0.80%, BTC short 0.30%. I checked the
  key values by hand against `marks dump`:
  - SOL 0.30%: high 56.58 at slot 477548704; floor(5658 × 0.997) = 5641; crossed at 56.41
    on slot 477548724, 13 seconds after arming.
  - BTC short 0.30%: low 45,734; ceil(45734 × 1.003) = 45,872; crossed at 45,879.
  - SOL 0.80%: armed at 56.32, ratcheted 5 times to a stop of 56.36, **above its arming
    mark**, and crossed at slot 477549686. A trailing stop that locks in a gain is the demo
    story. It crossed before SOL's later run to 57.07.
- Mark-to-ticks: SOL 56.07 → 5607 (in f64, 56.07 × 100 is 5606.999…), 57.07 → 5707, BTC
  45,906 → 45,906.

## Step 4: ratchet transaction in shadow (done)

Works:
- `executor::place_stop`: `PlacePositionConditionalOrder` with one stop leg (less-than for
  a long, greater-than for a short), IOC, `size_percent = 100`, signed by the position
  authority, which is also the rent payer. `NativeStop::with_slippage` sets the IOC price
  past the trigger, rounded away from it.
- `executor::cancel_stop`: `CancelConditionalOrder` at an index, both legs.
- `executor::ratchet`: `[cancel #i, Flight-wrapped place]` in one transaction. Flight
  doesn't route cancels; `try_wrap` leaves them unwrapped.
- `scout stops SOL`: finds delegated traders with a SOL position and an active native stop.
  123 delegated traders held SOL; 10 listed with live stops.
- `shadow ratchet <trader> SOL <bps> live`: arms a trailing stop at the live mark and
  replaces the trader's real stop. It asks `simulateTransaction` for the conditional-orders
  account's post-state and decodes the stop as it would sit on chain.
- `shadow replay <trader> SOL <recording> <bps>`: the recorded marks drive the trailing
  stop. Each `Armed`/`Ratcheted` step is simulated as the real cancel + place against the
  trader's live stop. `Crossed` (Phoenix's keeper fires) and `Breached` (the engine exits)
  are simulated as a reduce-only IOC. Runs are saved in `data/shadow/`.

Verified (simulations against mainnet, 2026-12-05):

| Run | Result |
|---|---|
| `EZZecoTQ…` SOL long, real stop #1 at 52.20, ratchet at 0.80% from mark 55.05, signed by its position authority | **success**, 22,149 CU; post-state stop #1 at **54.60** (floor(5505 × 0.992)) |
| `GaGxr2Bp…` SOL isolated short (46.46 SOL), stop #1 at 62.92, ratchet from mark 55.18 | **success**, 22,135 CU; post-state #1 at **55.63** (ceil(5518 × 1.008)) |
| same two, Flight-wrapped ratchet | cancel runs, then `InvalidAccountData` in Flight (instruction 2): the placeholder builder |
| same two, signed by our local delegate | `IncorrectAuthority` on the cancel |
| `GaGxr2Bp…` replay over the 10-minute recording at 0.80% | armed 56.78, ratchets to 56.72 and 56.67 (each simulated OK, post-state matches), crossed at 56.68; the exit IOC fills all 4,646 lots for 2,595.19 USDC, fee 0.908317 |
| `EZZecoTQ…` replay at 0.80% | armed, 5 ratchets 55.86 → 56.36 all simulated OK; crossed; the exit IOC limited at 55.80 doesn't fill against today's ~55.6 book (correct) |

So:
- **A position authority can cancel and re-place conditional orders on chain** (a plan
  item that was unverified). That holds for cross and isolated subaccounts.
- **Phoenix accepts a stop that is already through the mark.** A long stop at 56.54 with
  the mark at 55.05 simulated fine, and the keeper would fire it at once. That exposed a
  bug: after a rate-limited stretch, the catch-up ratchet could place a stop through the
  mark. Fixed. `Step::Breached` is terminal, and the engine exits with a reduce-only IOC
  instead of placing the stop. The regression test failed before the fix and passes after.
- A transaction can carry other traders' `TradeSummary` events. The first one isn't
  necessarily ours. Shadow output now counts only summaries whose `trader` is the trader
  account. That probably explains the `M5dSGm…` "position after 200" reading;
  `data/shadow/close-long-M5dSGm.txt` predates the filter, and that position has since
  closed, so I couldn't recheck it.
- Real traders move: within 20 minutes `EZZecoTQ…` raised its stop to 54.80 and grew to
  1,260 lots, and `M5dSGm…` closed. Saved runs are snapshots.

Golden test (`tests/golden_ratchet.rs`, `data/golden/ratchet.txt`): cancel data is
literally `52681933f83642b8 01 01 01` (index 1, both legs). The placement is Flight
`proxy_instruction` wrapping `place_position_conditional_order` (both discriminants
computed in Python), with trigger 5460 and execution 5350 in the data. The position
authority is the only signing key. The full rendering matches the golden file. Slippage
rounding literals: long 5460 at 2% → 5350; short 5563 → 5675.

Tests: 32 pass (`cargo test`), clippy clean (at the time of step 4).

## Stand-in builder for full Flight simulations (done)

Shadow runs use the unregistered placeholder by default. `--stand-in-builder` swaps in a
registered builder's **public** authority, in simulation only:

- **Stand-in:** authority `E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ` (not ours),
  `builder_state` `yqxoCAMbm2QtRdXYweAFheSumzN87ERNEKFQWY3K1BC`, fee 5 bps, builder trader
  account `8yg2JR7UxPgyjkLrT35pCAtvJ5HfwsBMVLUzbqdsAvoM` (pda 0, sub 0, exists, owned by
  Phoenix). Picked as the first of the 40 builders charging 5 bps, matching our plan.
- It appears only in `executor::stand_in_builder()` and the shadow flag. Nothing signs
  for it; the builder is a read-only account in every instruction. A test pins the
  stand-in's builder_state and trader PDAs as literals.
- **`builder_state` layout** (216 bytes, decoded by `scout builders` from 178 accounts):
  discriminant, authority at 8, the builder's trader account at 40, a u64 at 72 (1 in every
  account seen), fee bps (u64) at 80. Every builder's trader account is its own trader PDA,
  177 at pda 0/sub 0 and one at sub 1. Fees seen: 10 bps (69), 5 (40), 1 (23), 0 (15), 2
  (14), others below 10. Six accounts with the builder_state discriminant aren't derived
  from the key at 8 (another layout); skipped.

Verified with the stand-in (mainnet simulation, 2026-12-05):

| Run | Result |
|---|---|
| `EZZecoTQ…` close 1,811 lots, Flight-wrapped, position authority signs | **success**, 204,282 CU: Proxy, Place Market Order, Authorized Transfer Collateral. Builder fee **521,041 quote lots** (0.521041 USDC) to `8yg2JR7U…` |
| `EZZecoTQ…` ratchet 55.80 → 57.04, Flight-wrapped | **success**, 47,299 CU; post-state stop at 57.04. No fee transfer in the transaction (conditional fees are pending, T+1) |
| `EZZecoTQ…` replay at 0.80%, all Flight-wrapped | armed, 5 ratchets each OK at about 47.3k CU, crossed; exit IOC fills 1,811 lots, builder fee 521,427 quote lots |
| `GaGxr2Bp…` replay | 3 wrapped ratchets OK; exit IOC limited at 57.25 doesn't fill with SOL at ~57.5 (correct) |
| any replay with the default placeholder | `InvalidAccountData` from Flight, as before |

- **The builder fee is 5 bps of proceeds after Phoenix's fee:** floor(0.0005 × (1,042,411,600
  − 328,360)) = 521,041. It is not charged on gross notional.
- `shadow replay` now builds what production would send: every ratchet and exit is
  Flight-wrapped. The earlier `replay-*.txt` runs (without the `-stand-in` suffix) used
  unwrapped transactions.
- Saved: `data/shadow/{close-long-EZZeco,ratchet-long-EZZeco,replay-long-EZZeco,replay-short-GaGxr2}-stand-in.txt`.

Not verified: how Flight accrues the pending fee on a conditional order, or that it pays
when the keeper fires the stop. That needs a real fill on chain.

## Keeper backstop (done)

After `Crossed` (the keeper should fire our native stop) or `Breached` (the engine exits at
once), `trailing::Backstop` watches the position. On each fresh read at or after the due slot
(default `DEFAULT_BACKSTOP_SLOTS` = 20, about 4.3 s at the measured 215 ms slots, not the
8 s first written; `--backstop-slots N` in shadow) it returns
`Step::Backstop { base_lots }` sized to what is left. It then re-arms for another threshold
in case that close doesn't fill. A flat read returns `Step::Closed`, and so does a read on
the other side, because a long's backstop never buys. Every close is a reduce-only IOC.

Tests: `the_backstop_closes_what_the_keeper_left_after_the_threshold` and
`the_backstop_stands_down_when_the_keeper_fills_first` use literal slots and lots. Both failed
against a no-op stub of `on_position` before the implementation, and both pass now.

Shadow (`shadow replay … --stand-in-builder`, 2026-12-05). At the due slot it re-reads the
real position and simulates the Flight-wrapped close, then two races. In each race, the
keeper's fill (stood in for by the trader's own reduce-only IOC) lands just before the
backstop's close, and both are sized from the same read:

| Run | Result |
|---|---|
| `EZZecoTQ…` long, backstop at crossing + 20 slots | re-read 1,811 lots; reduce-only close fills all 1,811, position after 0, builder fee 514,077 quote lots |
| race, keeper fills everything first | backstop **refused**: `OrderReduceOnlyIncreaseExposure (position: 0 base lots, order: 1811 base lots, order side: Ask)` |
| race, keeper fills half first (905) | backstop's 1,811-lot order **clamped** to the 906 left; position after 0, not flipped |
| `GaGxr2Bp…` short | same: closes 6,879; full race refused (`order side: Bid`); half race clamped to 3,440, position after 0 |

So a close can't double up. Re-reading the position limits the backstop to what is left.
Phoenix's reduce-only check is the second guard: it refuses the order once the position is
flat and clamps it when the position is smaller. In production the backstop is its own
transaction, so a refused one costs only the signature fee and the keeper's fill stands.
(In the simulated race both share one transaction, so the refusal reverts both. That's why
it reads FAILED.)

Not verified: real keeper timing on mainnet. 20 slots is a guess at "comfortably longer
than the keeper usually takes". Measure it from real stop fills before choosing a final
value. The recording doesn't include the keeper's fill, so shadow uses today's position as
the read at the due slot.

## Cross-market conditional (done)

Works (`crates/pao/src/cross.rs`):
- A `CrossOrder` watches a reference market's mark (`AtOrBelow` / `AtOrAbove` a USD level)
  and acts on the trader's position in another market: `Close { percent }` (Flight-wrapped
  reduce-only IOC) or `Stop { trigger }` (a native position stop on the target, placed
  through Flight).
- The reference side is the vendored `triggers::Book`: each order fires exactly once, and
  the firing id (`sha256(order id ‖ firing count)`) gives the `client_order_id` (its first 16
  bytes, little-endian), stable across replays.
- The target side is driven by position reads. The first read after a firing fixes how much
  the action leaves (`open - floor(open × pct / 100)`, at least one lot closed). Every read
  after closes only what is above that. One close is out at a time: reads return nothing
  until the caller calls `close_settled(id, slot)`, and reads older than that slot are
  ignored. So a retry after a partial fill, a read taken while a close is in flight, or a
  lagging RPC read can't close more than asked. A flat or flipped target at firing is left
  alone (`Flat`): a long's close never buys. Lots the trader adds after the firing are
  closed too, down to the same `leave`.
- A stop that is already at or through the target's mark would fire at once, so the order
  closes the whole position instead (`Breached`, then `Close`), as the trailing stop does.
- A stop transaction that fails is placed again on the next read; one that lands is `Done`.
- `core::run_cross` arms the orders and runs them over marks through det, recording the
  target's last mark (ticks) at each firing.
- `shadow cross <trader> <TARGET> <REF> <below|above> <level> <recording.det> <close PCT|stop
  PRICE>` replays a recording, and at the firing reads the real trader's position and
  simulates the action. The simulated post-state goes back in as the next read.

Verified:
- 17 unit tests on literal prices and lots: fires once at the level and never on the target's
  mark, the client order id is the firing id (a literal computed in Python), above/below,
  full and partial closes, a retry closes only the rest (50% of 1,811 is 905; after a
  600-lot fill the retry asks for 305), a read while a close is out sends nothing, a read
  older than the settled close is ignored, an unfilled close is retried, added lots are
  closed down to `leave`, done when flat, flat or flipped targets left alone, shorts,
  one-lot minimum, stop placed / failed and placed again / landed, a stop through the mark
  closes instead, bad configs.
- `a_read_while_a_close_is_out_sends_nothing` failed on 79e006a (a second `Close { 905 }`
  with the first still in flight; watchdog's finding) and passes now.
- Replay test over `sol-btc-600s.det` (`tests/cross_replay.rs`), checked by hand against
  `marks dump`: BTC ≥ 46,050 fires at slot 477549131 (46,061; SOL 56.26), BTC ≤ 45,700
  fires at slot 477551056 (45,696; SOL 56.61), BTC ≤ 45,600 never fires (low 45,624). Two
  replays give the same firings.

Shadow (mainnet simulation, `--stand-in-builder`, 2026-12-05):

| Run | Result |
|---|---|
| `EZZecoTQ…` SOL long 1,811 lots, close 50% if BTC ≤ 45,700 | fired at BTC 45,696; Flight-wrapped reduce-only IOC sold **905 lots** for 511.05 USDC, position after 906, builder fee 255,446 quote lots; the post-state read finishes the order with **no second transaction** |
| same, the identical IOC twice in one transaction (no guard) | **both fill**: 2 × 905 lots, position after **1** |
| `GaGxr2Bp…` SOL short 6,879 lots, stop at 57.00 if BTC ≥ 46,050 | fired at BTC 46,061; Flight-wrapped `PlacePositionConditionalOrder` OK, 40,343 CU; post-state stops `[(1, 61.10), (2, 57.00)]`: the trader's own stop and ours |
| same, stop at 56.20 (through the SOL mark 56.26) | `Breached`; closes all **6,879 lots** for 3,888.5087 USDC, position after 0, builder fee 1,944,934 quote lots; the same IOC twice is refused (`OrderReduceOnlyIncreaseExposure`, position 0): a full close is safe from duplicates on chain too |

Saved: `data/shadow/cross-{close-half-long-EZZeco,stop-short-GaGxr2,breached-short-GaGxr2}-stand-in.txt`.

**Phoenix does not dedupe by `client_order_id`.** The same 905-lot IOC, same client order
id, sent twice in one transaction filled twice: 1,810 lots sold, position after 1 (the
`EZZecoTQ…` run prints it). Reduce-only only stops a flip. So the engine is the guard
against a double close: one close in flight at a time, sized from a read taken after the
last one settled, down to the fixed `leave`. The firing id in `client_order_id` is for
tracing fills back to a firing, not for dedupe.

Not verified:
- The fills simulate against today's book, not the book at the recorded firing.

## Demo CLI (done)

```
pao demo <trader_account> <SYMBOL> [--trail BPS] [--cross "REF below|above LEVEL close PCT|stop PRICE"]...
         (--replay <recording.det> [--speed N] | --live <secs>) [--stand-in-builder] [--backstop-slots N]
```

Works (`crates/pao/src/bin/pao.rs`):
- A header with the trader's position, its position authority (the signer), the builder,
  the trader's live native stop and the armed orders. Then one line per engine step, each
  followed by its simulated transaction: ratchets show the stop as the simulation left it
  on chain; closes show lots, average price, USDC, Phoenix's fee and the Flight builder fee.
  A status line shows the marks, the high-water mark, the live stop and the position. Colors
  and the status line only on a terminal (`NO_COLOR` turns them off), so piped output is a
  clean log.
- Marks from a recording, paced by recorded arrival time (`--speed`, default 8x), or from
  the live WebSocket. The trail ratchets the trader's live native stop (a trader without one
  is refused, with a pointer to `scout stops`). Cross orders target the shown position.
- Each simulation runs against the account as it is on chain, so the demo moves the shown
  position by the lots that filled; later steps size from it. Nothing is sent.
- The backstop prices each close at the latest mark, not the crossing mark, so a retry
  follows the market. Retries with the same outcome are folded into a count.
- `core::Engine`: the mark-driven half of the engine (trailing stops and cross orders, one
  mark at a time, repeated frames skipped). `run_trailing` and `run_cross` now drive it, so
  the existing replay tests cover the loop the demo runs; they pass unchanged.
- `report.rs`: `live_stops`, `fill_report` and `builder_fee` moved out of the shadow binary
  for both binaries to share.
- `data/marks/sol-btc-240s-demo.det`: 4 minutes recorded 2026-12-05 04:34-04:38 EAT, SOL
  55.78-56.20, BTC 44,018-44,340, for a demo whose prices match the book.

Verified (mainnet simulation, `--stand-in-builder`, 2026-12-05):
- `EqnDH7Vg…` SOL long 1,150 lots, `--trail 20 --cross "BTC above 44300 close 50"` over the
  4-minute recording at 4x (about 60s): armed at 55.86 (stop 55.74), 5 ratchets to 56.05, all
  OK at 47,179 CU with the post-state stop matching; BTC 44,327 fired the cross order, which
  sold 575 lots (builder fee 0.1601 USDC); the trail crossed at 56.05; the backstop closed
  the other 575 at the latest mark. 8 transactions, 0 failed, position 1,150 → 0.
  Saved: `data/shadow/demo-replay-EqnDH7-stand-in.txt`.
- `--live 30` on the same trader with a 0.10% trail and a cross order that fires on the
  first BTC mark: armed, fired, closed 25%, crossed, backstop closed the rest, 3
  transactions, 0 failed.
- 4 unit tests on argument parsing (flags in any order, one source and one order required,
  a cross spec becomes the literal order).

Findings:
- **Slots are about 215 ms, not 400.** `sol-btc-600s.det` spans 2,786 slots in 598.5 s. So
  `DEFAULT_BACKSTOP_SLOTS` = 20 is about 4.3 s, not "about 8 s", and the trail's 25-slot rate
  limit is about 5.4 s. Live, 20 slots took about 5 s. See the backstop section and Open
  questions.
- A replay simulates against today's book, so once the market moves away from the
  recording, closes don't fill (the 10-minute recording at 56.3-57.1 against a 55.6 book
  showed "no fill" on every close). Record fresh marks just before a demo.
- On `EqnDH7Vg…`, some reduce-only IOCs that wouldn't fill failed with
  `MarginInsufficient` or `MarginInvalidStateChange` instead of returning no fill. Probably
  Phoenix's margin check applying to an order that doesn't reduce risk on an account SOL's
  drop had weakened. Not investigated.

Demo recipe (for the video):
```
cargo build --release
./target/release/marks record 240 data/marks/fresh.det SOL BTC
./target/release/scout stops SOL        # a delegated long or short with a live native stop
./target/release/pao demo <trader> SOL --trail 20 --cross "BTC above <level> close 50" \
    --replay data/marks/fresh.det --speed 4 --stand-in-builder
```

Follow-ups (not in this change):
- `shadow replay` still prices its backstop close at the crossing mark.

## A position authority can't withdraw (verified by simulation)

`withdraw <trader_account> [usdc]` simulates `WithdrawFunds` from a real delegated trader
three ways. A public funded wallet (`FUNDED`, as in `register`) pays the fees and creates
the destination token accounts, so the owner and the position authority sign nothing but
the withdraw itself. Nothing is signed or sent.

| Trader | Position authority signs, to its own account | Position authority signs, to the owner's account | Control: owner signs |
|---|---|---|---|
| `BhbopnGM…` (cross), 1 USDC | `IncorrectAuthority` | `IncorrectAuthority` | **ok**, 38,460 CU |
| `GaGxr2Bp…` (isolated sub), 1 USDC | `IncorrectAuthority` | `IncorrectAuthority` | **ok**, 44,087 CU |
| `56Hy5dUC…` (isolated sub 7), 0.01 USDC | `IncorrectAuthority` | `IncorrectAuthority` | **ok**, 31,229 CU |
| `78uctjAo…`, 0.01 USDC | `IncorrectAuthority` | `IncorrectAuthority` | **ok**, 41,585 CU |
| `EqnDH7Vg…`, 1 USDC | `IncorrectAuthority` | `IncorrectAuthority` | `MarginInsufficientCollateral`: past the authority check, no free collateral |

So **Phoenix refuses a withdraw signed by the position authority** (the plan's open
"(verify)"), into any destination, while the same request signed by the owner goes through.
The delegate model holds on chain: it can trade, it can't withdraw.

Saved: `data/shadow/withdraw-denied-{Bhbopn,GaGxr2-isolated,56Hy5d-isolated,78uctj,EqnDH7-no-free-collateral}.txt`.
EqnDH7's control is the one that didn't succeed; reading its `MarginInsufficientCollateral`
as "past the authority check" is an inference from the error kind.

Not verified: other ways collateral could move, such as `TransferCollateral` between
subaccounts signed by a position authority (the plan's other "(verify)"), and native swaps
by a position authority (the account preference `DisablePositionAuthoritySwap` exists to
turn those off).

## Self-review fixes

A fresh-context review of the engine (trailing, cross, core, executor, triggers::Book and
the demo) wrote a failing probe for each suspected bug.

- **A zero mark crossed a long trailing stop** (fixed). `price_to_ticks` turns a sub-tick
  price (SOL 0.004) into 0 ticks, not an error. `on_mark(_, 0)` crossed a long (and the demo's
  backstop would then close the whole position), moved a `Ticks` short's stop to 20, and
  pinned a `Bps` short's best mark at 0 so it never ratcheted again. `Engine` also stored
  the 0 as the target mark a cross order prices from (a cross `Stop` then read as breached
  and closed the whole position, with a limit of 0), and a 0.004 BTC frame fired an
  at-or-below cross order. Now `Engine::on_tick` drops a frame that isn't at least one tick
  before anything sees it, and `TrailingStop` refuses (`arm`) or ignores (`on_mark`) a zero
  mark as a second line. Regression tests in `trailing.rs` and `tests/engine_marks.rs`, all
  failing before the fix.
- **`NativeStop::with_slippage` panicked** (fixed) on slippage over 10,000 bps (`u32`
  underflow) and on a short trigger whose limit doesn't fit a `u64`. It now clamps: a long's
  limit to 0, a short's to `u64::MAX`, both meaning any price. Every caller passes 200 bps.
- **`close_settled` at an older slot let the pre-close read back in** (fixed). Settling at a
  slot before the read a close was sized from (a lagging clock or RPC) made that same read
  fresh again, and it sent a second 905-lot close. Now the next fresh slot is at least one past
  the sizing read. The demo settles at `read_slot + 1`, so it wasn't affected.
- **Arming replaced the trader's tighter stop** (fixed). `pao demo` and `shadow replay`
  cancelled the trader's live stop and placed the trail's first stop without comparing
  (`shadow ratchet` did compare). A 3% trail on `EqnDH7Vg…` (live stop 55.00) would have
  replaced it with about 54.18. `TrailingSpec.live_stop` and `TrailingStop::arm_over` now
  start the trail from the live stop when it is at least as tight (`Step::KeptLive`, nothing
  placed). Re-run: `pao demo … --trail 300` prints KeptLive and simulates 0 transactions.
- **A cross order that fired before the target had a mark was lost** (fixed). The Book
  moves a fired order to firing, so it never fires again, and the demo printed "no mark yet"
  and dropped it. `Engine` now holds such a firing and hands it out on the target's first
  mark; `CrossFiring.target_mark` is a `u64`, so a firing without one can't be represented.
- **`Engine` ignored a trail that could never arm** (fixed). `Engine::new` checked cross
  orders but not trailing specs, and `on_tick` skipped an `arm` error on every mark, so
  `pao demo --trail 0` printed the armed order and then nothing. `TrailConfig::check` (the
  mark-independent half of `arm`) now runs in `Engine::new`, which returns a
  `core::ConfigError` naming the spec; `run_trailing` returns it too.

Follow-ups, not planned: a failed `PlaceStop` in the demo isn't retried; the Backstop
resends without an in-flight guard (Phoenix's reduce-only clamp makes it safe); an
at-or-above order id sorting after `"\u{10FFFF}"` misses a fire at exactly its level.

## Submission doc (done)

`docs/submission.md`: a pitch-video script (about 3 minutes, about 430 words of narration,
timed sections with what is on screen) and a demo-video shot list (about 2 minutes: prep
within 10 minutes of filming, nine shots with the exact commands, fallbacks, and what not
to claim). Every claim in it is backed by a run in this file.
## Session-aware exit (done)

`session::SessionExit` flattens an equity-perp position `lead_minutes` before the market
goes from `open` to `afterHours`, read from Phoenix's public
`/v1/market/{symbol}/next-market-calendar-transition`. Phoenix has two calendar states only
(`MarketCalendarStateView::{Open, AfterHours}`). On `us_equities_extended`, after hours is
Friday 20:00 ET to Sunday 20:00 ET (plus holidays); overnight, pre-market, cash and
post-market are all `open`. So the exit fires about once a week.

- Pure state machine on unix milliseconds: fires once per transition from `lead` before it,
  fires late on a stale `open` answer past the transition, does nothing after hours or with
  no transition. The client order id is sha256(id ‖ transition time) truncated, so the same
  transition gives the same id.
- `shadow session <trader> <SYMBOL> <lead_minutes> [--rehearse]`. The live answer on
  Saturday is "AfterHours now, Open at 2026-12-07 01:00 UTC": nothing to do. `--rehearse`
  replaces it with "open, after hours in `lead_minutes`" and labels that in the output.

Verified:
- 7 unit tests on literal times (Friday 2026-12-11 20:00 ET is 1,797,037,200,000 ms) and the
  saved endpoint answer `data/calendar/NVDA-next-transition.json`.
- Mainnet simulation, `--rehearse`, 2026-12-05 03:45 UTC: NVDA long `dfY88Rfk…` 1,648 lots
  and short `3MeqAq7R…` 67,967 lots both closed to 0 with the builder fee paid. Saved:
  `data/shadow/session-{rehearse-long-dfY88R,rehearse-short-3MeqAq,live-calendar-dfY88R}*.txt`.

Finding: Phoenix's equity books fill reduce-only closes while the calendar says
`afterHours` (Saturday). The exit isn't about the book closing; it gets out before regular
trading ends, when the price can gap.

Not verified: a real open-to-after-hours transition (next: Friday 2026-12-11 20:00 ET); a
close that doesn't fill is not retried (one flatten per transition); not wired into `pao demo`.

## Where pao-build stopped (2026-12-05 07:00 EAT)

Open PRs, merge in this order (each is stacked on the one before; #15 replaces #9, which
GitHub closed when #8's branch was deleted):
1. #15 slippage clamp (approved as #9)
2. #10 `close_settled` monotonic (approved)
3. #12 never loosen the trader's stop when arming
4. #13 hold a cross firing until the target has a mark (approved)
5. #14 refuse a trail that can never arm (approved)
6. #16 session-aware exit (this section's previous one)

Next:
- `withdraw` should print the subaccount index, so "cross" and "isolated" in the table are
  in the saved output (#7 review, non-blocking).
- ~~Re-record the saved demo run.~~ Done: `data/shadow/demo-replay-4jFc9m-{stand-in,ours}.txt`
  replace `demo-replay-EqnDH7-stand-in.txt`.
- Before filming: record fresh marks within 10 minutes (`docs/submission.md`, Prep).
- Follow-ups not planned: a failed `PlaceStop` in the demo isn't retried; the Backstop has
  no in-flight guard; a session flatten that doesn't fill isn't retried; the session exit
  isn't in `pao demo`.

## Register page (built, not run)

Temi's ask (2026-12-06): a local page so he can register the Flight builder from his own
Phantom or Solflare wallet.

- `pao register-page [--port N]` serves one page on 127.0.0.1. It connects through the
  Wallet Standard (`standard:connect`, `solana:signAndSendTransaction`), which both wallets
  implement. It passes raw transaction bytes, so the page needs no web3.js and loads
  nothing from outside.
- The server builds `register_trader` (1 position, pda 0, sub 0) and `register_builder`
  (5 bps) for the connected key with phoenix-rise, using a fresh confirmed blockhash and no
  compute-budget instruction. It simulates those exact bytes (`simulate_exact`: sigVerify
  off, blockhash kept).
- `register::check` accepts only a byte-for-byte match with `pinned_transaction`. That is
  the same registration written out by hand: program and account constants, PDA seeds and
  data bytes, read from phoenix-rise 0.17.0. A change in the SDK's layout is refused rather
  than trusted.
- The simulation result must also pass `register::refusals`:
  - it succeeded;
  - it invoked only Phoenix, Flight and System;
  - it created exactly the trader account and `builder_state`;
  - fee_bps is 5;
  - each new account holds exactly `getMinimumBalanceForRentExemption` for its size;
  - the lamports leaving the wallet equal that rent plus `getFeeForMessage`.
- Otherwise the page shows why and has no sign button. It also refuses a wallet that is
  already a builder or already has a pda-0 trader account. `Executor` names the builder's
  trader account at pda 0, so a fallback to pda 1 would register a builder our orders
  can't use.
- After the wallet sends, `/verify` reads `getSignatureStatuses`, then `getTransaction`
  (programs called, lamports out) and `builder_state` (owner Flight, fee_bps 5). It warns
  about ComputeBudget, Lighthouse (Phantom's guard, ID from its repo), any other program,
  and more lamports out than reviewed.
- The server answers only Host `127.0.0.1:<port>`, and Origin `http://127.0.0.1:<port>`
  on POST. It reads with a 5 s timeout and returns errors as JSON. `SolanaRpc` still
  asserts it never calls `sendTransaction`, and its errors no longer include the RPC URL,
  which may carry an API key.
- `register`'s instruction builders moved into `pao::register`; the `register` bin reuses
  them (its eight cases rerun with the same results).

Verified (`pao register-page --check`, saved in `data/shadow/register-page-check-*.txt`):

| Wallet (public keys, stand-ins) | Result |
|---|---|
| funded, no Phoenix account (`5tzFki…`) | offered: 2 instructions. Creates the trader account (1,520 bytes, 8,371,840 lamports) and `builder_state` (216 bytes, 1,747,520), each exactly its rent-exempt minimum. **10,124,360 lamports out**, fee 5,000, 33,046 CU |
| funded, has a pda-0 trader account (`FzHyfG…`) | refused: trader account exists |
| already a builder (`E32qxm…`) | refused: `builder_state` exists |
| empty | refused: simulation failed `InvalidAccountForFee` |

`tests/register_tx.rs` (11 tests):
- the whole 445-byte transaction for a fixed key and blockhash, as literal hex;
- the SDK instructions equal to the pinned ones;
- data bytes, fee_bps 5, and the connected key as the only signer, payer, trader and
  builder authority;
- `check` refusing eleven other transactions: another wallet, an appended transfer, a
  transfer in place of `register_trader`, a compute-budget instruction, fee 6,
  128 positions, another payer, a filled signature slot, pda 1, an added account, two
  accounts swapped;
- `refusals` on the mainnet review (offered) and on seven changes to it, each with its
  literal message;
- `landed_warnings`.

Removing the rent-plus-fee guard, or the pinned comparison, now fails tests.

Not verified: the page itself was not run (Temi's instruction), so neither the wallet
connection, nor the wallet's acceptance of the bytes, nor the HTTP layer has been exercised.
Whether either new account's rent can be recovered: phoenix-rise has `CloseTraderAccount`,
but no Flight instruction that closes `builder_state` was found.

Done after Temi registered: `our_builder()` is the default (see "Our builder as the
default").

## Builder registered (Temi, 2026-12-06), verified read-only

Temi registered through `pao register-page` from his own wallet. Found with
`getProgramAccounts` (Flight, 216-byte accounts, 186 of them) and `getSignaturesForAddress`
on each: one `builder_state` had a history that began in the last two hours. Every value
below is read from chain at finalized commitment.

- **Builder authority:** `FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8`
- **Signature:** `3qQYKMNJVvqkcewDz1awVsGjYBJkbaTUiqBNHVf1CT7aUyu9bFZQ2aEZJUiFrCfjmhnGERuHfoWLBWuKw9RRE9LN`,
  slot 478,296,664, 2026-12-06 22:17:46 EAT, finalized, no error, 41,165 CU.
- **`builder_state`** `GSJR4pT4rKJ59th8oLgLSpbXx5ww913pfg75nVHovnpD`: owner Flight, 216 bytes,
  1,747,520 lamports, authority at offset 8 = the key above, trader account at 40 =
  `27M9Ac…`, **fee_bps 5**.
- **Builder trader account** `27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh`: pda 0, sub 0
  (where `Executor` looks), owner Phoenix, 1,520 bytes, 8,371,840 lamports.
- **Cost: 10,166,360 lamports** (0.0102 SOL) left the wallet: 10,119,360 rent + 47,000 fee.
  The fee is 5,000 base plus a 42,000 priority fee Phantom added: ComputeBudget limit
  420,000 CU at 100,000 micro-lamports per CU. Phantom also added a Lighthouse assertion.
  Our two instructions landed byte for byte as the page built them; the 42,000 over the
  page's 10,124,360 is the priority fee.

## Our builder as the default (PR: real builder)

`executor::our_builder()` is Temi's key, and `pao` and `shadow` use it unless
`--stand-in-builder` is passed. The unregistered placeholder is deleted. The golden files
changed only in the builder's three accounts (authority, trader account, `builder_state`).

**Finding: Flight can't pay a builder fee into our trader account yet.**
- A Flight-wrapped fill that pays the builder fails with `Trader(CapabilityDenied)`, at the
  deposit into `27M9Ac…` ("Ensure selected trader capability failed",
  `deposit_and_validate_margin_state_change for TransferCollateralRegular`).
- Phoenix trader capability flags are the cause:
  - `register_trader` created `27M9Ac…` with flags `0x6` (place limit and market orders).
  - The stand-in's account and ordinary traders have `0x3e`, which adds `CAN_DEPOSIT`,
    `CAN_WITHDRAW` and risk-increase.
  - Only `onboard_trader_delegated` (Phoenix's delegated onboarding authority) or Flight's
    `onboard_trader` (a builder's onboarder signer) set them, and we can sign neither.
- This answers the old "not verified": a freshly registered 1-position builder account does
  **not** receive fees until Phoenix onboards it.
- Same trade, same slot range (`78uctj…` closing 1,529 SOL lots):
  - stand-in: fills, builder fee 472,830 quote lots to `8yg2JR…`;
  - ours: `Custom(16385)`.
- Placing or ratcheting a stop through Flight pays nothing and works with our builder:
  `4jFc9m…` 58.93 → 61.35, Flight-wrapped, no error.
- `pao demo` over a fresh recording (`data/marks/sol-btc-fresh-600s.det`, 2026-12-06),
  same trader (`4jFc9m…`, 482 lots), `--trail 20 --cross "BTC below 46100 close 50"`:
  - stand-in: 3 transactions, 0 failed, 482 → 0. The cross close and the backstop each pay
    0.0744 USDC, 5 bps of proceeds after Phoenix's fee.
  - ours: the ratchet succeeds. The cross close and every backstop retry fail with
    `TraderCapabilityDenied` (78 simulated, 77 failed).
  - Saved: `data/shadow/demo-replay-4jFc9m-{stand-in,ours}.txt`,
    `close-long-78uctj-{ours,stand-in}.txt`, `ratchet-long-4jFc9m-ours.txt`.
- Not rerun: `shadow session --rehearse` (NVDA). Its close is the same Flight-wrapped
  reduce-only IOC, so it would hit the same `CapabilityDenied`.
- `chain::can_receive_fees` reads the flag. `shadow` and `pao demo` print it next to the
  builder, so a demo says why a close fails instead of showing a bare `0x4001`. A test
  pins both accounts' bytes (`data/accounts/`).

~~BLOCKED: Temi: Phoenix has to onboard the builder trader account `27M9Ac…` (set
`CAN_DEPOSIT`) before Flight can pay builder fees into it.~~ Resolved: Phoenix onboarded our builder on 2026-12-08 (a deposit),
which set `CAN_DEPOSIT`; closes through our builder now pay the fee. Signing in to the app didn't do
it (below). Until then, demos that show the fee use `--stand-in-builder`.

**App sign-in (Temi, 2026-12-06 23:19 EAT), checked read-only:** it did **not** grant
`CAN_DEPOSIT`.
- **One transaction,** `5d44ZY1PvNQ5EzoH38J4AxpgbqV4vKYsrrbe8HNrBTdXaqWSR87tyswc8Q696MFkcfLUppFFFvbReosqYHBGSe1v`
  (slot 478,314,019, finalized). Fee payer `HjWoAyZGTbPZz8NfdnB3dvYT8GACiPeVXt2nEb27Zj1e`
  (60,000 lamports, not Temi's), co-signed by the builder wallet.
- **Phoenix `UpdateTraderPreferenceBits`:** logged "PositionAuthoritySwap -> set". Byte 116
  of `27M9Ac…` went from 2 to 0.
- **Phoenix `DelegateTrader`:** the position authority (bytes 120..151) went from the
  wallet itself to `2sXoHiAbH3NSw19YcF2U8tsSPayRMgSTqH4LGXK2qx4v`, presumably the app's
  session key.
- **Plus** ComputeBudget and Lighthouse.
- **Nothing else changed:**
  - same 1,520 bytes and 8,371,840 lamports;
  - capability flags still `0x6`, `chain::can_receive_fees` false;
  - no new trader account: of pda 0..3 × sub 0..3 for the wallet, only `27M9Ac…` exists.
- Saved: `data/accounts/builder-trader-27M9Ac-ours-after-app-signin.b64`. The fee-capability
  test checks it.
- **Still missing:** `CAN_DEPOSIT` (and `CAN_WITHDRAW`, risk-increase) on `27M9Ac…`. Only
  `onboard_trader_delegated` (Phoenix's delegated onboarding authority) or Flight's
  `onboard_trader` (a builder's onboarder signer) set them. In the app, that likely comes
  with completing onboarding (access code, or a first deposit), not with sign-in. Not
  verified.
- **Side effect to know:** the account's trades can now be signed by the app's key
  `2sXoHi…`. Our engine never signs for this account; it is the builder, not a trader we
  manage.
- Demo not rerun with our builder: fees still can't be paid, so it would fail as before.

## CI (done)

`.github/workflows/ci.yml` runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`
and `cargo test` on Rust 1.98.1, on every PR and on pushes to `main`. No secrets, no network:
every test reads fixtures from `data/`.

- `det` and `types` were path dependencies into the private OmniMarket checkout, which CI
  can't fetch without a secret. Both are now vendored under `crates/` from OmniMarket
  `bab8805`, as `triggers` was. `det` drops the Kafka, object-store and chain-type modules
  (and with them rdkafka, object_store and protox). The one protobuf message it needs,
  `InputRecord`, is derived by hand with prost on the same field numbers, so existing `.det`
  recordings decode unchanged: `marks_replay` and `trailing_replay` read them.
- Any future test that needs mainnet must be `#[ignore]` or gated behind an env flag.

## README (draft)

`README.md` for judges: the problem, what it does, the delegation model, the Flight fee model, the Privy production design against the local demo key, how to run, and a verified / not verified list drawn from this file. Its Demo CLI section is a placeholder.

## Not verified

- Flight's pending-fee path for conditional orders (see the stand-in section). Fee
  collection on market orders and the position-authority tail are now verified with the
  stand-in.
- Whether a native stop placed by a position authority is fired by Phoenix's keeper like
  one placed by the owner. The simulations prove placement, not execution.
- Fills simulate against the book at simulation time, not the recorded moment.
- Phoenix's limit on active conditional orders per market. One cancel + place keeps the
  count flat.
- The legacy-transaction size headroom: 935 bytes for the Flight-wrapped ratchet, under
  the 1,232 limit, before any priority-fee instruction.

## Open questions

- ~~`TradeSummary.base_lot_position` read 200 after `M5dSGm…` sold all 1,159 lots.~~
  Resolved: filtered to the trader's own summary, the `EZZecoTQ…` long close (1,811 lots)
  reads position after 0, unwrapped and Flight-wrapped. The 200 was another trader's.
- ~~Should `Crossed` trigger an engine-side backstop?~~ Yes (Temi); added, see "Keeper
  backstop".
- How long Phoenix's keeper takes to fire a native stop on mainnet, to tune
  `DEFAULT_BACKSTOP_SLOTS`. Slots are about 215 ms (`sol-btc-600s.det`: 2,786 slots in
  598.5 s), so the default 20 is about 4.3 s. If the intent was 8 s, that's about 37 slots.
  Unchanged until keeper timing is measured.
- Why some unfillable reduce-only IOCs on `EqnDH7Vg…` fail with `MarginInsufficient` or
  `MarginInvalidStateChange` instead of returning no fill (see "Demo CLI").
- ~~Whether `register_builder` needs a pre-existing trader account, and whether the
  no-referral path is open.~~ Resolved by simulation: it needs one, and registering one
  needs no referral (see "What registering a Flight builder needs").

## Blockers

None.
