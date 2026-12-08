# [live-persist] progress

- Orders (armed and finished), live sends that may still land, events (last 200 per trader) and alert registrations are kept in `keys/state/` and loaded on startup. Atomic writes (tmp, fsync, rename).
- A live signature is on disk before it reaches the RPC; on startup its trader is held until the chain settles it, then its orders re-arm from a fresh chain read.
- Scale-outs are not re-armed (could double take-profits); they end in error with the reason.
- Corrupt files: moved aside, printed, in `/api/health` `persist_problems`; server starts without them.
