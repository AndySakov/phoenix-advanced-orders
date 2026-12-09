# live-auth2

1. Connect the owner wallet of 27M9…BpUh, open the trader and arm an order: the wallet asks once to sign a message saying the sign-in covers every trader this wallet owns. In devtools, Application > Cookies shows `ratchet_session` as HttpOnly, Secure, SameSite=Strict, and Session Storage holds no `ratchet.session.*`.
2. Open another trader the same wallet owns and arm there: no second signature.
3. In a private window, not signed in, open the same trader: the chart and positions show, Open orders is empty, and Transactions rows carry no order ids. `curl -N 'https://ratchet-app.teminife.com/api/alerts/stream?trader=27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh'` answers 401.
4. Copy the cookie into a request from another origin: `curl -XPOST https://ratchet-app.teminife.com/api/orders -H 'origin: https://ratchet.teminife.com' -H 'cookie: ratchet_session=<value>' -H 'content-type: application/json' -d '{"trader":"27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh","symbol":"SOL","kind":"time_exit","params":{"at_unix_ms":1}}'` answers 403 "this sign-in was made on https://ratchet-app.teminife.com, not on this page".
5. Play the demo without a wallet and arm an order in its ticket: it arms, simulated. Play the demo in another browser: that demo has its own id and doesn't show the order. (Anyone you send your demo link to does see it: the id in the link is the key.)
