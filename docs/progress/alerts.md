# [alerts] progress

## Done
- `POST /api/alerts { trader | session, webhook_url?, telegram_chat_id? }`, `GET`/`DELETE /api/alerts?trader=|session=`, `POST /api/alerts/test`, `GET /api/alerts/stream?trader=|session=` (SSE of alerts only).
- Alerts derived from the app's event stream: order armed, fired, done (closed), cancelled, error (on a state change only), stop ratcheted (runtime step `ratcheted`), failed simulations, simulated fills with fees.
- Delivery: one ordered queue per registration (64, drops counted when full), 5 s timeout, 3 attempts with 0.5 s and 2 s backoff on transport errors, 429 and 5xx; 4xx not retried. Redirects not followed.
- Webhook URLs are untrusted (the server is public through the tunnel): https only, no credentials, must resolve to public addresses only, pinned for the request. `RATCHET_ALLOW_LOCAL_WEBHOOKS=1` allows http and local targets for local testing.

- UI: `web/alerts.js` + `web/alerts.css` (one script line in index.html): bottom-left panel on trader and replay pages, browser notifications from `/api/alerts/stream`, ratchet notifications opt-in, webhook save/remove with delivery counts, test alert button.

## BLOCKED
- BLOCKED: Telegram needs `TELEGRAM_BOT_TOKEN` in the live server's environment (from @BotFather) and the user's chat id. Code path is built and refuses with a clear 400 until the token is set. Not tested against the real Telegram API.

## Not done / follow-ups
- Registrations are in memory; a restart forgets them.
- Each registration has a random token returned once on creation; reading, changing, removing or test-firing it to the webhook needs it. Whoever registers a trader first holds it until a restart. Binding a trader to a wallet signature is the real fix.
- The replay demo is still marks-only (runtime wire-up is PR #46), so it raises no order alerts yet; alerts follow once demo order events are published on the session topic.
