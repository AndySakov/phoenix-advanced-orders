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
- Where app.ratchet.teminife.com gets its API: same origin if `pao app` is hosted there, else `?api=http://127.0.0.1:8400` to a local server (allowed). The server's CORS must then allow that origin.

## Status (20:40 EAT)
- Merged: #28 (the app), #39, #41, #44.
- Open: #53 (near-black palette, Inter Tight, Inter, JetBrains Mono). Next PR: one "Simulation" chip in the header replaces every shadow-mode banner, label and footnote (Temi's call); the chart follows the trader's first position, not SOL by default.
- Held: branch `ui/scale-out-2`, the scale-out ticket, until #54 accepts `scale_out` in `POST /api/orders`.
- Checked on the live server: the page's own decode passes on the real delegate Review served by #45 (`signable: true`, every server check ok). Real account data from #36 renders: several markets, a stop on a market with no position, duplicate stop entries.
- Not verified: the Sign button with a real wallet (only Temi signs).
- Follow-up: the tunnel host from #32 is `ratchet-app.teminife.com`, outside the `?api=` allowlist (`*.ratchet.teminife.com`). Same-origin use there works; only a cross-origin `?api=` pointing at it would be refused.
