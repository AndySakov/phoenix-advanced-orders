# Live test: [delegation]

The live instance runs origin/main at http://127.0.0.1:8400.

- `curl -s -XPOST -H 'content-type: application/json' http://127.0.0.1:8400/api/delegate -d '{"owner":"4oHE2SqJ4udbdGFWodYpBPFbb9GKa9icqT92h4f3zYMZ","trader":"PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG"}'`
  -> `"signable": true`, two Phoenix instructions, every check `ok: true`, `lamports_out` 5000, a `tx_base64`.
- Same at `/api/revoke` -> one instruction, signable.
- Failure: owner `GWK6bHRKQvkdTMip9h4Lr2fvX3cwYwyhiZG2UddyUAWN` -> `"signable": false`, `tx_base64: null`,
  "connected wallet owns the trader" false. Owner `nope` -> 400.
- `POST /api/delegate/verify` with `{"owner":"HjWoAyZGTbPZz8NfdnB3dvYT8GACiPeVXt2nEb27Zj1e","trader":"27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh","action":"delegate","signature":"5d44ZY1PvNQ5EzoH38J4AxpgbqV4vKYsrrbe8HNrBTdXaqWSR87tyswc8Q696MFkcfLUppFFFvbReosqYHBGSe1v"}`
  -> finalized, two warnings (ComputeBudget, Lighthouse), `swap_disabled: false`, `done: false` (Phoenix's own app left swaps on).
- CLI, same review: `cargo run -q --bin pao -- delegation delegate|revoke <owner> <trader>`.
