# app-ui (Ratchet app): how to test it live

Open http://127.0.0.1:8400/. For invented data without the server: `python3 -m http.server 8411 --bind 127.0.0.1 -d crates/pao/web`, then http://127.0.0.1:8411/?mock=1 (a dashed "Mock data" chip shows in the header).

## Look
- Near-black page, hairline borders, white primary buttons. One quiet "Simulation" chip next to the wordmark (hover: nothing is sent unless you sign in your wallet); no other shadow-mode or "simulated" labels anywhere. Wordmark "Ratchet, Smart orders for Phoenix"; the tab title is "Ratchet: smart orders for Phoenix"; the tab icon is a green staircase.
- Green only for protected or positive (stop staircase, armed orders, delegated, gains, passed checks); red only for loss or failure (negative PnL, failed checks and simulations, errors).
- Phone width: chart, ticket and orders come first; tables scroll sideways.

## Start screen
- "Play the demo" card: one line and a white "Play the demo" button.
- "Watch a public trader" lists sample traders; Watch opens one. Placeholder rows carry a "placeholder" chip.
- Paste `abc` and press Open: "That isn't a Solana address". (failure)
- `/?api=https://example.com`: the footer says the `?api` was ignored. (failure)

## Trader view
- Chart: mark line, Ratchet's stop as a green staircase, stops on Phoenix dashed grey (legend: price, Ratchet's stop, stop on Phoenix) (or named below the chart when far away).
- Positions: "no mark" where Phoenix has no mark; stops on Phoenix named Stop loss, Take profit, Trigger below or Trigger above.
- Ticket: switch between the kinds; the preview sentence quotes the live mark. Trail 0 or 6000: "Trail must be 1 to 5,000 bps". (failure) Arm: the order shows `armed`; Cancel turns it `cancelled`.
- Transactions: a failed simulation shows its whole error, wrapped. (failure)
- Builder fees: "What would a close pay?" 10000 USDC of SOL shows Phoenix's fee and the builder's 5 bps of the rest; without the fees route it says "the server returned no estimate". (failure)

## Demo
- "Play the demo": marks stream for SOL and BTC. Once the runtime drives it, an "About this demo" box says how the recorded marks were rebased onto today's. The heading reads "Demo", the crumb "Accounts / Demo", the stream state "playing".

## Wallet
- With a Solana wallet unlocked, "Connect wallet" appears top right (with the wallet's icon, never its name); your traders list (takes a few seconds on public RPC).
- On a trader you own: "Enable trading" shows "Review: enable trading": What it does, Ratchet's checks, Checked in this page, Leaves your wallet, and Technical details. Sign shows only if every check passes. If any fails: "Signing is not offered". (failure)

## Presets, breakeven and auto-protect
- Ticket: a "Presets" row from `/api/templates` (Protect my gains, Weekend mode, Breakeven after +2%, Trailing stop 1%, Cap my loss at $100). Each fills the kind and values; hover shows the description.
- Auto-protect hides the Position field (it covers the account); the sentence names the markets held now and says positions opened later are covered. "Cover: held now" limits it to those markets.
- Breakeven: the sentence quotes entry and the trigger price, and says so if the mark is already past it. Trigger 0: "The trigger must be over 0 and under 100%". (failure)

## Alerts
- Trader view, "Alerts" panel: "Notify me in this browser" asks for permission; "Send a test alert" then shows a system notification "Test alert".
- Arm a trailing stop and cancel it: two notifications, "SOL trailing stop armed" and "SOL trailing stop cancelled".
- Webhook: paste a https://webhook.site URL and Save: "0 delivered, 0 failed, 0 dropped". "Send a test alert": toast "Test alert delivered to the webhook: HTTP 200", webhook.site gets the JSON, the count goes to 1. Remove clears it.
- Failure: Save `http://example.com/x`: "webhook_url must be https, not http". Block notifications for the site in the browser: the panel says they're blocked.

## Scale out
- Ticket "Scale out": up to four levels of price and %. The sentence lists them in the order they'd fill, says each level is placed as a take-profit order on Phoenix with a close for what the keeper leaves, and names any level the mark has already passed.
- Failures: no level filled, two levels at one price, or more than 100% in total each show their own message and disable Arm; anything the server still refuses shows its text.


## Cancel after a server restart
1. http://127.0.0.1:8400/, watch trader PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG, arm a Trailing stop.
2. Restart `pao app`. The stream reads "reconnecting..." then "live", and the Orders table reloads: the order the server forgot is gone.
3. Failure case: if a Cancel is refused (for example the order is already gone), a toast reads "Couldn't cancel: …", the button works again and the table shows what the server has.

## Account page (terminal layout)
At https://ratchet-app.teminife.com, Watch trader PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG.
1. Header: "Trader PFaQ…pibG", the owner, and on the right "Viewing read-only". No delegation pill or paragraphs.
2. Summary strip under it, no card: Equity, Unrealized PnL (red when negative), Margin ratio with a small bar (green; red under 1.20×), Available, Funding (muted). Hover a label for its definition.
3. Under the chart: tabs Positions 1 | Open orders | Alerts | Transactions. No Events, Builder fees or "What would a close pay?" cards.
4. Positions: one row for SOL with a green "Long" pill, size "3.02 SOL", entry, mark, uPnL in USDC and %, funding in bps/h, TP / SL "– / –". Hover the row: "TP/SL" and "Trail" appear on the right; each points the order ticket at SOL (Bracket, Trailing stop).
5. Arm a Trailing stop. A chip "Trail 0.80% · <stop>" appears in the TP / SL cell, "Open orders 1" lists it (Market, Type, Trigger, Status, Created, Cancel), and Transactions lists the armed step and stop moves with time, market and price. Cancel it from Open orders: the count goes away.
6. Owner wallet connected (4oHE…zYMZ): the header shows a white "Enable trading" button that opens the delegate Review. Once delegated it reads "Trading enabled" with Revoke in its menu.
7. 390 px wide: summary in two columns, the tabs scroll, each position is a stacked block with labelled figures, and the positions panel comes before the chart.
8. Failure case: open `#/trader/` with an address that isn't a Phoenix trader. The header reads "Couldn't read trader …" with Try again, the summary strip is gone, and Positions reads "Positions unavailable." If only Phoenix's margin read fails, the summary shows "unavailable" (hover for the reason).
9. Wording: nowhere in the app says "replay" or "tape". Start page card "Play the demo"; with a wallet that has no trader, the card says "watch a public trader or play the demo".

## Plain copy
1. Start page: "Connect a wallet to see your Phoenix accounts, then let Ratchet manage your stops after one transaction you review and sign." The demo card says "recorded Phoenix mainnet marks". The footer reads "Connected to <host>." with no app key or builder.
2. Hover the "Simulation" chip: "Ratchet follows live prices and shows what it would do. Nothing happens on Phoenix unless you sign it in your own wallet."
3. Order form, Trailing stop: "A stop on Phoenix follows 0.80% below the highest price and never loosens… If the stop only partly fills, Ratchet closes the rest right after." Advanced shows "Smallest stop move (ticks)", "Wait between moves (blocks)", "Close what's left after (blocks)". Nowhere says keeper, slots, native or app key.
4. Stream state reads "live", "reconnecting..." or "disconnected".

## Alerts tab and Transactions filters
At https://ratchet-app.teminife.com, Watch trader PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG and open the Alerts tab.
1. Empty state: "No alerts yet. Get told when a price crosses a level or an order fires." and a "New alert" button.
2. New alert opens a sentence under the list: When [SOL] mark [crosses above] [current mark] notify [this browser]. Set a price a cent above the mark and Create alert; allow notifications when the browser asks. The row reads "SOL mark crosses above …", This browser, Last fired "never", switch on. The tab label shows "Alerts 1".
3. When the mark crosses, a system notification "SOL crossed above …" arrives, Last fired shows the time and the switch turns off (one shot).
4. New alert, When [a Ratchet order] [is armed, fires, fills, closes or fails] notify [this browser]: arm and cancel a trailing stop; a notification arrives for each, and Last fired updates.
5. New alert, a Ratchet order, notify [a webhook], https://… address: the row shows "Webhook <host>" and "0 sent". Test shows "Test alert delivered: HTTP …"; Delete removes it. From another browser the row reads "A webhook for this trader was set up from another browser…".
6. Transactions tab: chips All / Fills / Orders / System with counts. System lists "Connected to live prices" (and "Lost live prices, reconnecting" / "Reconnected…" if the server restarts). Fills with none: "No fills yet."
7. Failure cases: a price of 0 says "Enter a price above zero."; a webhook that isn't https:// says "The webhook must be an https:// address."; with notifications blocked, browser order alerts say so and price alerts show on the page instead.

## Fresh UI after a deploy
1. `curl -sI https://ratchet-app.teminife.com/app.js | grep -i cache-control` prints `cache-control: no-cache`; same for `/app.css` and `/`.
2. After a UI PR merges and `pao app` restarts, a normal reload of https://ratchet-app.teminife.com shows the new page, with no old styles next to new markup.
3. Failure case (before this change): no Cache-Control header, `cf-cache-status: HIT` with a four-hour max-age, and the page could load a new app.js with an old app.css.
## No internal terms on screen
1. Start page, Play the demo: the note under the header reads "Demo: ten minutes of real Phoenix prices from 6 Dec, shifted to today's prices." No file path, no rebasing numbers.
2. Transactions and Open orders read "stop on Phoenix at 60.38", "Phoenix would fill the stop (not simulated)", "shortly after"; never slot numbers, keeper, backstop, engine, native or file names.
3. The chart has no slot range under it.
4. Owner wallet, Enable trading: the Review says what it does in three plain lines, "All N checks passed…", and what leaves your wallet in SOL. Program and instruction names, the per-check list and logs sit under "Technical details". After signing: "Sent by your wallet. View on Solscan".
5. Failure case: if a check fails, the Checks row names it in red and Sign is not offered.

## Markets other than SOL
1. Start page, Watch a public trader: chips SOL (pressed), BTC, ETH, SUI, BNB, ZEC, LINK, plus any market your own accounts hold. Click BTC: "Looking for traders with an open BTC position. This can take a minute." then a list of BTC traders. A second click on a market you already loaded is instant.
2. A market with no traders reads "No traders with an open LINK position right now…". A failed scan shows Retry for that market only.
3. Watch a BTC trader (e.g. 134fCUtQ6MTvFYgnXwWoGS4zBBrzc44Sa7my2yzw7yuQ): summary strip filled, positions row in BTC, chart titled for BTC, ticket previews quote the BTC mark, Alerts → New alert offers BTC with the BTC mark prefilled.
4. Back to the start page: the BTC chip is still pressed.

## After Enable trading is sent
1. Owner wallet, Enable trading, sign. While waiting, the Sign button, checks and wallet note are hidden; only "Sent by your wallet. View on Solscan" and the waiting line show.
2. Once it lands the review becomes one block: green "Trading enabled", "Ratchet can place and move stops on this account. It can't withdraw.", Trading wallet (e.g. DfpX…huHP), "Left your wallet 0.000047 SOL in total, all of it fees", and View on Solscan.
3. If the wallet added a priority fee or its guard, one muted line: "Your wallet added a priority fee and its own safety check (0.000042 SOL). That's normal."
4. Red only for the unexpected: a program the review didn't include, a different payer, or extra SOL alongside one of those.
