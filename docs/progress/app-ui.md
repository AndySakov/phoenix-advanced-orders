# app-ui progress

Static UI in `crates/pao/web/` (index.html, app.css, app.js, api.js, wallet.js, chart.js, mock.js, fonts). No build step; ES modules.

- API base: same origin, or `?api=<base>` for a gh-pages build. `?mock=1` runs a contract mock in the browser (all data invented, labeled on screen); `&empty=1` makes the mock wallet have no trader.
- Wallet: Wallet Standard discovery and `signAndSendTransaction`, same as `pao register-page`. The page only hands the server's unsigned `tx_base64` to the wallet when the Review is `signable`, every check passes and the simulation succeeded.
- Screens: start (your accounts, public traders, paste address, replay), trader view (delegation status and Delegate/Revoke review, positions and native stops, live chart of mark and stop staircase, order ticket for the five kinds with plain-language preview, orders with cancel, simulated transactions with fills and fees, events, builder fees).

## Needs from app-server
- Serve the whole `crates/pao/web/` directory at `/` (not only index.html): app.js, api.js, wallet.js, chart.js, mock.js, app.css, fonts/*.woff2.
- `POST /api/demo` returning `trader` next to `session_id` lets the replay show the sample trader's account; without it the replay view shows only the stream.
