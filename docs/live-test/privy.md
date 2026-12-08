# [privy]

## Policy proof (terminal)
From the repo root, with the secret injected by 2pass:
`PRIVY_APP_ID=cmxf12cji003k0hkzozft9byw ~/.bun/bin/2password run --env "PRIVY_APP_SECRET=op://ywl4zds6jjefxqmey2u7nkdzke/ra6zidjxgvaqhf4kw2elyhowja/credential" -- cargo run --bin pao -- privy proof`
Expect:
- Privy refuses the system transfer and the Phoenix withdraw (400, policy violation).
- Privy signs the Phoenix cancel and the Flight placement.
- The signed placement simulates with "signature accepted by the RPC" and err `InvalidAccountForFee`.

Failure case: run without `PRIVY_APP_SECRET`. It stops with "PRIVY_APP_ID and PRIVY_APP_SECRET must be set".

## Delegate review with a Privy wallet (app)
The live instance must run with Privy on: wrap `pao app` in `2password run` with PRIVY_APP_ID and PRIVY_APP_SECRET.
1. Open http://127.0.0.1:8400/api/health. Expect `"delegate_signer":"privy"`.
2. In the app, connect the owner wallet and open one of its trader accounts, then click Delegate. The review shows a "Delegate key" row:
   - "This trader's own Privy server wallet <address>" with the wallet id.
   - The policy id.
   - Three rules: Compute Budget (any instruction), Flight `proxy_instruction`, and Phoenix `cancel_conditional_order` and `create_conditional_orders_account`. Each says who checks it.
3. Every server check and the page's own byte check pass. Rebuild: the same wallet address comes back.

Failure case: with the env vars unset, health says `"local"` and the review has no "Delegate key" row (the local key, as before).

## Enable trading works on every click (idempotency fix)
1. On https://ratchet-app.teminife.com connect the owner wallet, open a trader account and click Enable trading. The review shows "Delegate key" with a Privy wallet address. There is no "Couldn't build it: Privy failed ... Idempotency key was reused" error.
2. Click Rebuild, and Enable trading again after a reload. The same wallet address comes back every time.
3. For a trader that already had a wallet (yours, `27M9AcPRL…BpUh`, is `DfpXHB…huHP`), the review shows that address, not a new one.

Failure case: a trader not owned by the connected wallet gets no Privy wallet, and the review's owner check fails.
