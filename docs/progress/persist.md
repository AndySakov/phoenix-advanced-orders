# [live-persist] progress

- Orders (armed and finished), live sends that may still land, events (last 200 per trader) and alert registrations are kept in `keys/state/` and loaded on startup. Atomic writes (tmp, fsync, rename).
- A live signature is on disk before it reaches the RPC; on startup its trader is held until the chain settles it, then its orders re-arm from a fresh chain read.
- Scale-outs are not re-armed (could double take-profits); they end in error with the reason.
- Corrupt files: moved aside, printed, in `/api/health` `persist_problems`; server starts without them.
- [live-persist2] Pending sends moved to `pending.json`, loaded by the live gate itself and cleared by it when a send settles (landing result or later chain check). The world never clears one, so a kill-switch restart keeps it. Unreadable record: no live sends for 3 minutes after startup. Events are append-only `.jsonl`, written outside the history lock, compacted at 400 lines to the last 200. Every write fsyncs the file and, for renames and new files, the directory.
- [live-persist2] Alert registrations record their owner wallet; on startup, ones saved before owner auth (no owner) are dropped once and the count logged.
- [live-persist3] Alert tokens hashed on disk; the owner can replace or remove without the token; owners re-checked on chain at startup; dropped counts in persist_problems; no repeat armed alerts on restart; a new volume or an unparseable saved signature gets the 3-minute refusal window.
- [live-db] State moved to SQLite (keys/state/ratchet.db) with machine runtime state, atomic order+pending writes, JSON import, Litestream in start.sh.
