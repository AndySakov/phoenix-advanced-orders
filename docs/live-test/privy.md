# [privy]

## Policy proof (terminal)
From the repo root, with the secret injected by 2pass:
`PRIVY_APP_ID=cmxf12cji003k0hkzozft9byw ~/.bun/bin/2password run --env "PRIVY_APP_SECRET=op://ywl4zds6jjefxqmey2u7nkdzke/ra6zidjxgvaqhf4kw2elyhowja/credential" -- cargo run --bin pao -- privy proof`
Expect:
- Privy refuses the system transfer and the Phoenix withdraw (400, policy violation).
- Privy signs the Phoenix cancel and the Flight placement.
- The signed placement simulates with "signature accepted by the RPC" and err `InvalidAccountForFee`.

Failure case: run without `PRIVY_APP_SECRET`. It stops with "PRIVY_APP_ID and PRIVY_APP_SECRET must be set".
