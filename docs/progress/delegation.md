# [delegation] stream

`pao::delegation` (crates/pao/src/delegation.rs), modelled on `register.rs`.

## Done
- `prepare_delegate(rpc, owner, trader, app_key)` and `prepare_revoke(rpc, owner, trader)` return a
  `Review { action, owner, trader, new_position_authority, tx_base64, instructions, checks,
  simulation: { ok, error, units, logs }, lamports_out, network_fee, signable }`.
  - Delegate = `delegate_trader` (position authority -> app key) + `update_trader_preference_bits`
    with one toggle (PositionAuthoritySwap, set false). Toggles only touch the bit they name, so
    the other preference bits stay as they are.
  - Revoke = `delegate_trader` (position authority -> owner). It leaves the preference bits alone:
    DisablePositionAuthoritySwap stays on, which only gates swaps signed by a position authority.
  - Owner is the fee payer and only signer. Fresh `confirmed` blockhash, simulated with
    sigVerify off and the blockhash kept.
  - Refuses before building when the trader account is missing, isn't Phoenix's, or its owner
    isn't the connected wallet; checks the address derives from (owner, pda, sub).
  - Pinned check: the built transaction must be byte for byte the hand-written one (program ids,
    discriminants, account order and flags, data). Golden tests pin the bytes and check the SDK
    agrees.
  - After simulation: only Phoenix invoked, position authority is the new one, preference bits are
    exactly before | DISABLE_POSITION_AUTHORITY_SWAP (delegate) or unchanged (revoke), owner and
    index unchanged, lamports out = network fee, trader account balance unchanged.
  - `tx_base64` is null unless `signable` (deviation from the contract shape: nullable).
- `verify(rpc, owner, trader, action, signature, reviewed_out) -> Landed`: status, programs,
  lamports out, warnings (ComputeBudget/Lighthouse added by the wallet, extra lamports, another
  payer), the trader's position authority and swap bit now, and `done`.
- CLI: `pao delegation delegate|revoke <owner> <trader> [--app-key K]`,
  `pao delegation verify delegate|revoke <owner> <trader> <signature>`.

## Verified (simulation against mainnet, 8 Dec 2026)
- Real trader `PFaQCg…` (owner `4oHE2S…`), delegate to a placeholder key: signable, 14,884 CU,
  preference bits 0b00 -> 0b10, 5,000 lamports out = network fee.
- Same trader, revoke: signable, 7,089 CU, bits unchanged, 5,000 lamports.
- Same trader with another wallet connected: refused before building, no transaction.
- `set: false` on PositionAuthoritySwap is what turns DISABLE_POSITION_AUTHORITY_SWAP on (the SDK
  names toggles after the capability, the account after the restriction); the simulation's
  post-state proves it.

## Not verified
- No wallet has signed one of these: `verify` is untested against a landed delegation.
- Not wired into `pao app` yet: that's the app-server stream's `POST /api/delegate|revoke`.
