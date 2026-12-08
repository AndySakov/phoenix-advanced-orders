# Restarts keep orders, events and alerts ([live-persist])

1. Open http://127.0.0.1:8400 (or https://ratchet-app.teminife.com), pick a trader with a SOL position (read-only demo), arm a trailing stop and a time exit, and register a webhook in Alerts.
2. Restart the server (a deploy, or `flyctl machine restart` on Fly).
3. Reload the page. Expect both orders listed with their old ids, a `resumed` step on each in the event list, the trailing stop showing `native stop at …` again after the next mark, and the old events still above them. The Alerts panel still shows the webhook.
4. `curl -s https://ratchet-app.teminife.com/api/health`: `persist_problems` is `[]`.

Failure case: stop the server, write junk into `keys/state/runtime.json`, start it. `/api/health` lists the file under `persist_problems` (moved to `runtime.json.corrupt-<ms>`), the app shows no armed orders, and arming a new one works.
