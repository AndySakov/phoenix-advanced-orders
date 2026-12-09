# live-sessions: what to check

1. Sign in as the owner on the live trader and arm or open the page. Restart the app (`fly machine restart`). Reload: Open orders still lists the orders, and arming works without a new signature.
2. Reload the page with the network slowed: the last orders, positions and transactions show at once with "Showing what you last saw here at ..., refreshing...", then the server's view replaces them.
3. Mock, signed out: https://ratchet-app.teminife.com/?mock=1&seed=1&short=1#/trader/27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh, wait a few seconds, then open the same link with `&signedout=1`. Open orders and Transactions keep the last rows with "Your sign-in ended ... Sign in again", never an empty list.
4. Transactions on a live trailing stop read "Trailing stop placed at 60.56", "Trailing stop moved to 60.06", and on a close "Stop hit, closed 0.16 SOL at 60.06", with size, price, fee and builder fee. No "Order (simulated)" row appears for a live order.
5. Disconnect the wallet: reloading shows no cached view.
