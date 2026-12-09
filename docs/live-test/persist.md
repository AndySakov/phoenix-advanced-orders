# Restarts keep orders, events and alerts ([live-persist])

1. Open http://127.0.0.1:8400 (or https://ratchet-app.teminife.com), pick a trader with a SOL position (read-only demo), arm a trailing stop and a time exit, and register a webhook in Alerts.
2. Restart the server (a deploy, or `flyctl machine restart` on Fly).
3. Reload the page. Expect both orders listed with their old ids, a `resumed` step on each in the event list, the trailing stop showing `native stop at …` again after the next mark, and the old events still above them. The Alerts panel still shows the webhook.
4. `curl -s https://ratchet-app.teminife.com/api/health`: `persist_problems` is `[]`.

Failure case: stop the server, write junk into `keys/state/runtime.json`, start it. `/api/health` lists the file under `persist_problems` (moved to `runtime.json.corrupt-<ms>`), the app shows no armed orders, and arming a new one works.

## [live-persist2]

- After a restart, `ls keys/state` (or `flyctl ssh console -C "ls /app/keys/state /app/keys/state/events"`) shows `pending.json`, `runtime.json`, `alerts.json` and `events/<trader>.jsonl`. Event files grow by one line per event and drop back to 200 lines once they reach 400.
- Failure case: stop the server, write junk into `keys/state/pending.json`, and start it. `/api/health` lists the file under `persist_problems`. For 3 minutes, every live send for a live trader is refused with `the record of live sends that may still land was missing or unreadable at startup; …`. After that, sends go out again.
