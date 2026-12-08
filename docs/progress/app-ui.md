# app-ui progress

User-facing name: Ratchet, "Smart orders for Phoenix" (code stays pao). Wordmark and favicon are a green staircase on a near-black tile.

Static UI in `crates/pao/web/` (index.html, app.css, app.js, api.js, wallet.js, chart.js, mock.js, fonts). No build step; ES modules.

- API base: same origin, or `?api=<base>` for a gh-pages build. `?mock=1` runs a contract mock in the browser (all data invented, labeled on screen); `&empty=1` makes the mock wallet have no trader.
- Wallet: Wallet Standard discovery and `signAndSendTransaction`, same as `pao register-page`. The page only hands the server's unsigned `tx_base64` to the wallet when the Review is `signable`, every check passes and the simulation succeeded.
- Screens: start (your accounts, public traders, paste address, replay), trader view (delegation status and Delegate/Revoke review, positions and native stops, live chart of mark and stop staircase, order ticket for the five kinds with plain-language preview, orders with cancel, transactions with fills and fees, events, builder fees).

## Needs from app-server
- Serve the whole `crates/pao/web/` directory at `/` (not only index.html): app.js, api.js, wallet.js, chart.js, mock.js, app.css, fonts/*.woff2.
- `POST /api/demo` returning `trader` next to `session_id` lets the replay show the sample trader's account; without it the replay view shows only the stream.

## Safety
- `?api=` accepts only the page's own origin, loopback (127.0.0.1, localhost, [::1]) or https `*.ratchet.teminife.com`; anything else is ignored and the footer says so.
- Before offering Sign, the page decodes `tx_base64` itself (`txcheck.js`) and requires the exact pinned instructions: legacy, no lookup tables, no trailing bytes, the wallet the only signer and payer, Phoenix `delegate_trader` with every account in its slot (new authority = health `app_key` for delegate, the wallet for revoke), plus `update_trader_preference_bits` with the swap-off toggle on a delegate, and nothing else (no ComputeBudget: the wallet adds and shows its own fee). The app key comes from the server, which generates it per instance, so it cannot be pinned in the page; the Review names it as the key that will trade. Tests: `node --test crates/pao/web-tests/`.
- Stub data from the server (`stub: true`, `health.stubs`) is labeled "placeholder" in the UI.

## Open
- The public app is https://ratchet-app.teminife.com, a tunnel to `pao app`, so the page and API share an origin. `?api=` stays for pointing a page at a local server.

## Status (22:30 EAT, final for 8 Dec)
- Merged since 21:30: #87 (mock margin route), #96 (cancel and reconnect keep the orders table true), #97 (account page as a perp terminal; "Play the demo"), #98 (plain copy), #99 (Alerts list and sentence builder; Transactions filters), #100 (UI files sent with `Cache-Control: no-cache`), #101 (demo note and server details in plain words; program names under Technical details). No app-ui PR is open.
- Account page: summary strip (Equity, Unrealized PnL, Margin ratio with bar, Available, Funding); tabs Positions | Open orders | Alerts | Transactions with counts; one header control (Enable trading / Trading enabled with Revoke / Viewing read-only). Left out for lack of data in /api: liquidation price, per-position margin, a Close action, signature links.
- Alerts: order alerts by browser or webhook through `/api/alerts`; price-cross alerts run in the page from the live marks and only while it is open (no server route for them).
- Server-written details are reworded in the page by `plain()` in app.js. The runtime's own strings still say keeper, native, backstop and slot; changing them at the source would let `plain()` shrink.
- Checked on the live server: every order kind arms; bracket, time exit, liquidation buffer, auto-protect and breakeven armed and cancelled from the app; presets load; the margin block, alerts token flow and the plain Review render on real data.
- Not verified: the Sign button with a real wallet (only Temi signs); real desktop notifications and a real webhook delivery from the page.
- Open: Cloudflare still holds pre-#97 copies of app.css and app.js for ratchet-app.teminife.com until its four-hour cache expires or the zone is purged once (needs the Cloudflare account). #100 prevents it after this.
- Follow-ups: the Privy rows under Technical details use technical words (privy stream); the runtime's detail strings (see above).

## Status (21:30 EAT)
- Merged: #28 (the app), #39, #41, #44, #53 (near-black palette, Inter Tight, Inter, JetBrains Mono), #59 (one "Simulation" chip replaces every shadow-mode callout), #65 (Alerts panel: browser notifications, webhook with the #63 token), #74 (scale-out ticket), #75 ("Connect wallet", no wallet brand names), #70 (presets from `/api/templates`, breakeven and auto-protect, shown once the server serves presets; descriptor "Smart orders for Phoenix").
- Checked on the live server, all stubs gone: trailing stop, bracket, time exit and scale-out arm from the ticket and run on the runtime (native stop 60.48; bracket legs 60.43 and 62.75; scale-out placed 3 native take-profit legs), then cancelled. Fees panel and estimate show real data (Phoenix 3.5 bps taker, builder 5 bps, couldn't collect until onboarded; onboarded 8 Dec). Alerts: token kept per trader, sent in the `x-alert-token` header (#76); 403 without it; "set up from another browser" otherwise. The page's own decode passes on the real delegate Review (#45).
- Not verified: the Sign button with a real wallet (only Temi signs); a real webhook delivery and real system notifications from a browser.
- #61 (the alerts stream's own panel) is closed in favour of #65.
- 22:05: account page rebuilt as a terminal (summary strip; Positions, Open orders, Alerts, Transactions tabs; "Enable trading" header control) and the demo card is "Play the demo". Left out for lack of data in /api: liquidation price, per-position margin, a Close action, signature links. Next: the Alerts tab's own UI and Transactions filter chips.
- 22:15: Alerts tab is its own list (condition, channel, last fired, on/off) with a "New alert" sentence builder; price-cross alerts run in the page from the live marks (no server route for them). Transactions has All / Fills / Orders / System chips; stream connects and reconnects show under System.
