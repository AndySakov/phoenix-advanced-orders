# [alerts] live test

## In the app (alerts panel)
1. Open http://127.0.0.1:8400/#/trader/EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU. An "Alerts" button sits at the bottom left; it only appears on a trader or replay page.
2. Click it, then "Turn on" and allow notifications in the browser prompt.
3. "Send test alert": a system notification "Ratchet: Test alert" appears and Recent lists it.
4. Arm a trailing stop, then Cancel it in Orders: two notifications (armed, cancelled) and two Recent rows.
5. Paste a webhook.site URL, Save, Send test alert: the status line says "webhook delivered (HTTP 200, 1 attempt)".
6. Reload the page: the panel still shows Update and Remove (this browser keeps the registration's token). Open the same trader in a private window: the panel says the webhook was set up from another browser and it can't read or change it.
7. Failure: Save `http://example.com/x`: "Not saved: webhook_url must be https, not http". Block notifications in site settings: the panel says "blocked".

## With curl

Needs a public https webhook to receive alerts: open https://webhook.site and copy "Your unique URL".
The live server refuses http, localhost and private addresses on purpose.

1. Register (replace URL):
   `curl -s -XPOST http://127.0.0.1:8400/api/alerts -H 'content-type: application/json' -d '{"trader":"EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU","webhook_url":"https://webhook.site/<id>"}'`
   You see the registration with zero deliveries and a `token`: keep it, every call below needs it.
2. Test alert: `curl -s -XPOST http://127.0.0.1:8400/api/alerts/test -H 'content-type: application/json' -d '{"trader":"EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU","token":"<token>"}'`
   The reply shows `"webhook":{"ok":true,"attempts":1,"status":200,...}` and webhook.site shows a JSON body with `"event":"test","mode":"shadow"`.
3. Arm an order on that trader in the app (or `POST /api/orders`), then cancel it: webhook.site gets `"event":"armed"` then `"event":"cancelled"`, with order_id, symbol and kind.
4. Status: `curl -s 'http://127.0.0.1:8400/api/alerts?trader=EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU&token=<token>'` counts delivered, failed and dropped.
5. Failure cases: the same GET without `&token=` is a 403, and so is re-registering or DELETE without it; a test alert without it reaches browsers only, never the webhook. register `"webhook_url":"https://169.254.169.254/x"` or `"http://example.com"`: 400 with the reason. Register `"telegram_chat_id":"123"`: 400, Telegram isn't set up (no bot token). A webhook.site URL set to answer 500 shows `attempts: 3` on the test.

Registrations live in memory: a server restart (every merge) forgets them.
