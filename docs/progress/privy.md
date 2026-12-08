# [privy] Privy server wallets as per-trader delegate keys

## Built
- `pao::privy`: Privy REST client (create policy, create wallet, get wallet, set a wallet's policy, `signTransaction`). There is no sign-and-send call. Credentials come only from `PRIVY_APP_ID` and `PRIVY_APP_SECRET` in the environment. Errors leave out the URL and headers, and `Config`'s Debug output hides the secret.
- One Privy Solana wallet per trader account, created on first use and stored in `keys/privy-<app id>.json` (git-ignored). The file holds only ids and addresses. A changed policy gets a new policy id, and existing wallets are moved onto it (PATCH).
- Policy, deny by default, every instruction checked:
  - Compute Budget: any instruction (Privy matches the program id).
  - Flight: Privy matches the program id. The instruction (`proxy_instruction`) is pinned by Ratchet's own check (`privy::check`) before Privy is asked.
  - Phoenix: only `cancel_conditional_order` and `create_conditional_orders_account`. Privy matches the program id plus the discriminator, through an Anchor IDL that declares each instruction's exact args.
- `privy::fake`: an in-process stand-in for Privy's API with the same paths and shapes and real ed25519 keys. It enforces policies the way real Privy behaved tonight. Tests run against it over HTTP.
- `pao privy proof [trader]`: the proof against the real API (below).

## Proof against real Privy (2026-12-08, about 21:47 EAT, app cmxf12cji003k0hkzozft9byw)
Wallet `DfpXHBRdaejDj1ybZGwujFuAbpZ2EYA1KUP4gJ8qhuHP` for trader `27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh` (our builder's trader account), policy `l3ydkum213fedy36hwpmqk26`. A first run used a mistyped trader address. The Privy results were the same, because the policy doesn't depend on the trader. Ratchet's local check was bypassed for this run, so these are Privy's own decisions:
- System transfer of 0.001 SOL: **refused** (400, "RPC request denied due to policy violation").
- Phoenix `withdraw_funds` of 1 USDC: **refused** (400, same).
- Phoenix `cancel_conditional_order`: **signed**.
- Flight `proxy_instruction` (native stop on SOL): **signed**. Simulated on mainnet with `sigVerify: true`, never sent: the RPC accepted Privy's signature. The result error is `InvalidAccountForFee`, because the wallet holds 0 SOL by design.

## In the app (`pao app` with PRIVY_APP_ID and PRIVY_APP_SECRET set)
- Health shows `delegate_signer: "privy"`, or `"local"` without the env vars.
- `POST /api/delegate` creates or reuses the trader's Privy wallet, but only when the trader is a Phoenix account the named owner owns. It builds the delegation to that wallet and returns `privy: { wallet_id, address, policy_id, rules }`. No handler calls Privy's sign endpoint: the app only creates wallets and policies.
- At most 200 new wallets per process (`MAX_NEW_WALLETS`). Traders that already have a wallet keep working after the cap.
- Verify and the trader view use the trader's Privy wallet as the app key.
- Run against real Privy at about 22:05: the delegate review for `27M9AcPRL…BpUh` (owner `FcweyJ…aUA8`) passed every check. The mainnet simulation succeeded, with position authority set to `DfpXHB…huHP`, swaps disabled, and 5000 lamports out (the network fee). A second call returned the same wallet. A wrong owner got no wallet.

## Found on the way
- Privy can match instruction data only through an Anchor IDL, and only when the data decodes as exactly the declared args. Flight's `proxy_instruction` carries the raw Phoenix instruction after its discriminator, which no IDL describes. Every IDL variant tried was refused for it. So Privy enforces Flight at program level, and Ratchet pins the discriminator before signing. The README previously said both were matched by discriminator on Privy. That is now corrected.
- Some throwaway probe wallets and policies were created in the Privy app while finding this out (names `ratchet probe …`). They hold nothing.
- Shared `CARGO_TARGET_DIR` across worktrees served a stale `libpao` twice: a `touch crates/pao/src/lib.rs` forces a rebuild.

## Not done / open
- The wallets have no owner (no authorization key or key quorum), so the app secret alone can change their policy. In production, give each wallet an owner so a policy change needs a key the server doesn't hold.
- No funded fee payer: nothing is sent, so the Flight placement can't simulate end to end as the Privy wallet until a trader has delegated to it on chain (only the owner can do that, with their wallet).
