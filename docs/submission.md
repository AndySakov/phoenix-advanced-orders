# Submission: pitch video and demo video

Two videos. The pitch (about 3 minutes) explains the gap, the product, the trust model and
the business, and cuts in about 60 seconds of the demo. The demo video (about 2 minutes) is
the engine running on a real Phoenix trader's position, recorded from the terminal.

Every claim below is in `PROGRESS.md` with the run that verified it. Say "simulated against
mainnet" wherever a transaction appears: nothing in this project is ever sent.

## Pitch video script (about 3:00)

Narration is about 430 words, at roughly 145 words a minute.

### 0:00-0:20 The gap

On screen: Phoenix's order types next to two empty rows, "trailing stop" and "trigger on
another market".

> Phoenix perps already have TP/SL, TWAP and scaled ladders. Two things traders ask for
> are missing. There is no trailing stop. And every conditional order fires on its own
> market's mark, so "close my SOL long if BTC drops" can't be expressed at all.

### 0:20-0:55 What we built

On screen: the architecture diagram from the README (mark feed, det record and replay, the
two state machines, executor, Flight wrap, simulate).

> Phoenix Advanced Orders adds both. The trailing stop doesn't replace Phoenix's stop. It
> ratchets it: cancel and re-place a native position stop, in one transaction, as the mark
> makes new highs. Phoenix's own keeper still executes it, so if our engine goes down, the
> last stop stays live. If the keeper is slow, a backstop closes what's left with a
> reduce-only order sized from a fresh read.
>
> The cross-market order watches one market and acts on another: close a share of the
> position, or place a native stop. Phoenix doesn't dedupe orders by client order ID. We
> showed a duplicate close fills twice. So the engine keeps one close in flight at a time,
> sized from a fresh position read.

### 0:55-1:25 Who signs

On screen: the `withdraw` run: two `IncorrectAuthority` lines, then the owner's control
`ok`.

> The user signs once, delegating a position authority with Phoenix's DelegateTrader. That
> key can trade but can't withdraw. We checked it on four real delegated accounts: a
> withdraw signed by the position authority fails with IncorrectAuthority, into any
> account, and the same withdraw signed by the owner goes through. In production that key
> would be a Privy server wallet per user, with a policy that only signs Phoenix, Flight and
> compute-budget instructions. Our engine only sends reduce-only orders.

### 1:25-2:25 Demo

On screen: cut from the demo video, shots 3 to 7.

> Here it is on a real trader's SOL long, with marks recorded minutes earlier. Every
> transaction is built for real and simulated against mainnet. The stop ratchets up behind
> the mark, and each line shows the stop as it sits on chain after the simulation. BTC
> crosses its level, the cross-market order fires and sells half the position through
> Flight, and the builder fee shows up in the same transaction. Then SOL pulls back
> through the trailing stop. Phoenix's keeper would fire it. Twenty slots later the
> backstop closes the rest.

### 2:25-2:50 Business model

On screen: the fee numbers from `PROGRESS.md` (stand-in section).

> Every order goes through Flight with our builder code at 5 basis points. Market orders
> pay in the same transaction: in simulation, closing 1,811 SOL lots paid the builder 0.521
> USDC, 5 bps of proceeds after Phoenix's fee. Conditional fills pay T+1. Our builder is
> registered on chain at 5 bps, for about 0.01 SOL; once Phoenix onboards its trading
> account, those fees land in it.

### 2:50-3:00 Status

On screen: the README's "Verified and not verified" list.

> Everything you saw ran in shadow mode against mainnet. Next: get the builder account
> onboarded by Phoenix, put the key in Privy, and go live with a small position.

## Demo video shot list (about 2:00)

### Prep (off camera, within 10 minutes of recording)

A replay simulates against today's book, so record the marks just before filming. A replay
of older marks prices its closes away from the book and shows "no fill".

1. `cargo build --release`
2. `./target/release/marks record 240 data/marks/fresh.det SOL BTC`. Note BTC's low and high
   in `data/marks/fresh.det.summary.txt`.
3. `./target/release/scout stops SOL` and pick a delegated **long** with a live less-than stop
   (`less` > 0). Shorts work too; the script below assumes a long.
4. Pick a BTC level the recording crosses about halfway through, for example a little below
   its high for `above`. A trail of 20 bps suits a quiet 4-minute window; widen it if SOL
   moved a lot.
5. Terminal: 120 columns or wider, a large font, dark theme. Leave `NO_COLOR` unset so the
   colors and the status line show.
6. Dry run once at `--speed 40` to check the trail ratchets, the cross order fires and the
   closes fill. If they don't, re-record (step 2) or switch to the live fallback.

### Shots

| # | Time | Command or screen | What to point at |
|---|---|---|---|
| 1 | 0:00-0:10 | README, "The problem" | The two gaps |
| 2 | 0:10-0:20 | `./target/release/scout stops SOL` | Real delegated traders with live native stops; the one we use |
| 3 | 0:20-0:35 | `./target/release/pao demo <trader> SOL --trail 20 --cross "BTC above <level> close 50" --replay data/marks/fresh.det --speed 4 --stand-in-builder`, header | Position, the delegated signer, the builder, the live stop, the armed orders, "nothing is sent" |
| 4 | 0:35-1:05 | Same run: `[trail] ARMED` and `RATCHET` lines | The status line moving with the mark; "on chain after: #1 at …" matches each new stop |
| 5 | 1:05-1:25 | `[cross] FIRED` then `CLOSE` | BTC crossing the level; half the position sold through Flight; the builder fee in the same transaction; `done` with no second close |
| 6 | 1:25-1:40 | `[trail] CROSSED` then `[backstop]` | The keeper fires the native stop (not simulated); 20 slots later the backstop closes what's left at the latest mark |
| 7 | 1:40-1:45 | Summary line | Transactions simulated, none failed, total builder fees, position to 0 |
| 8 | 1:45-1:55 | `./target/release/withdraw <trader>` | Position authority: `IncorrectAuthority` twice; owner: ok |
| 9 | 1:55-2:00 | `cargo test` | All green; the replay tests pin recorded sessions slot for slot |

### Fallbacks

- **The replay's closes don't fill** (the market moved since recording): re-record, or run
  live with levels near the current marks:
  `./target/release/pao demo <trader> SOL --trail 10 --cross "BTC below <just above BTC's mark> close 50" --live 60 --stand-in-builder`.
  A `below` level just above the current mark fires on the first BTC tick.
- **The trader closed their position** between prep and filming: pick another from
  `scout stops SOL`. Real accounts move within minutes.
- **No network**: show `data/shadow/demo-replay-4jFc9m-stand-in.txt`, a saved run of shots 3
  to 7 (recorded and simulated on 2026-12-06), and `data/shadow/withdraw-denied-Bhbopn.txt`.
  The market was flat, so the stop arms at 61.74 and never ratchets further. The cross
  close and the backstop each sell 241 lots at 61.74, paying a builder fee of 0.0744 USDC.

### Things not to say

- That anything was sent or filled on chain. Fills are simulations against the live book.
- That we earn fees today. Our builder is registered (`FcweyJu…`, 5 bps), but its trader
  account isn't onboarded by Phoenix yet, so a fill paying it fails with
  `Trader(CapabilityDenied)`. The demo names an onboarded builder's public key
  (`--stand-in-builder`), so the simulation shows the fee end to end. Say "registered,
  awaiting Phoenix onboarding" if asked.
- That the keeper's firing was shown. The keeper isn't simulated; the backstop is.
