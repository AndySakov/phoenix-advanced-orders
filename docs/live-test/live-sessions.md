# live-sessions: what to check

1. Sign in as the owner on the live trader and arm or open the page. Restart the app (`fly machine restart`). Reload: Open orders still lists the orders, and arming works without a new signature.
2. Reload the page with the network slowed: Open orders and Transactions say "Loading ..." until the server answers, then show its orders and transactions. Never "No open orders" before that.
3. Mock, signed out: https://ratchet-app.teminife.com/?mock=1&seed=1&short=1&signedout=1#/trader/27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh. Open orders and Transactions show "Your sign-in ended ... Sign in again", not an empty list. Live, with the owner wallet connected and the sign-in ended, the same.
4. Transactions on a live trailing stop read "Trailing stop placed at 60.56", "Trailing stop moved to 60.06", and on a close "Stop hit, closed 0.16 SOL at 60.06", with size, price, fee and builder fee. No "Order (simulated)" row appears for a live order.
5. Nothing about the account is in localStorage (DevTools, Application).
