# live-auth

1. Watch any trader you don't own (e.g. a sample on the Accounts page). The ticket says only the owner's wallet can arm orders, and Arm order is disabled. `curl -XPOST https://ratchet-app.teminife.com/api/orders -H 'content-type: application/json' -d '{"trader":"27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh","symbol":"SOL","kind":"time_exit","params":{"at_unix_ms":1}}'` answers 401 "sign in with this trader's owner wallet ...".
2. Connect the owner wallet of 27M9…BpUh, open the trader and arm an order. The wallet asks you to sign a message (not a transaction) naming the trader and a nonce. After signing, the order arms. Arm another: no second prompt for 30 minutes.
3. Cancel that order from a second browser or device after connecting the same wallet: it cancels after one signature there.
4. Simulate: on 27M9…BpUh the toggle starts off; switch it on and arm: the order and its transactions say "simulated" and nothing is sent. On any other account you own, the toggle is on and locked with "Live trading is opening soon. Orders here are simulated."
5. No Live or Simulation badges anywhere; a refused send still shows "Not sent" and why.
