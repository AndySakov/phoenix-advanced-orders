# Deploying the app to Fly.io

The live app at https://ratchet-app.teminife.com runs on Fly (app `ratchet-app`, region `lhr`,
one shared-cpu-1x machine with 512 MB). From the repo root:

    flyctl deploy --remote-only --ha=false

- `Dockerfile` builds `pao` in release mode on Fly's builder and ships it with `data/` and the web UI.
- `deploy/fly/start.sh` runs `pao app` on port 8080 with both public hosts.
- `keys/` is the Fly volume `ratchet_keys`: the app's delegate key and its Privy wallet list, and
  `keys/state/` (orders, live sends that may still land, events, alerts: see the Restarts
  section of `docs/live-mode.md`). On a fresh volume, `start.sh` seeds the key and the wallet
  list from the `DELEGATE_KEY_B64` and `PRIVY_STORE_B64` secrets.
- Secrets: `PRIVY_APP_SECRET`, `DELEGATE_KEY_B64`, `PRIVY_STORE_B64`. `PRIVY_APP_ID` is in `fly.toml`.
  Set them through a pipe inside `2password run`, never through its stdout, which masks values:

      2password run --env 'PRIVY_APP_SECRET=op://...' -- sh -c \
        'printf "PRIVY_APP_SECRET=%s\n" "$PRIVY_APP_SECRET" | flyctl secrets import --app ratchet-app'

- DNS: `ratchet-app.teminife.com` is a DNS-only CNAME to Fly; Fly issues its certificate.

## The volume and what survives

From Fly's docs (https://docs.fly.io/volumes/overview, https://docs.fly.io/volumes/snapshots, read 9 Dec 2026):

- A volume is "a slice of an NVMe drive on the same physical server as the Machine", "not network storage". It persists across deploys and machine restarts. It can be attached to only one Machine, which is why this app runs one machine (`--ha=false`).
- It isn't replicated: "If you only have a single copy of your data on a single volume, and that drive fails, then the data is lost." If that host fails, the app is down until the volume is restored or replaced.
- Fly takes daily block-level snapshots, kept five days by default. A restore from a snapshot can be up to a day old.
- Fly's docs say nothing about fsync or crash consistency. The app keeps its state in SQLite with `synchronous=FULL` in WAL mode: a process crash or a machine restart loses nothing that was committed. A host or drive failure loses whatever came after the last Litestream sync (or, without Litestream, the last snapshot).

What that means for live mode:

- A restore from a snapshot can bring back old pending sends. Each send in it holds its trader until the chain says it landed or expired. Old signatures settle at once, so this costs one RPC check per trader.
- A restore can also bring back old orders. They resume from a fresh read of the chain, so check the orders list after a restore. Orders and stops placed on Phoenix since the snapshot are on chain, but the app doesn't know about them.
- A lost or new volume starts empty: no orders, no pending sends. The server can't know what an earlier machine sent, so on a volume with no state it sends nothing live for 3 minutes after it starts, longer than a blockhash stays valid. That covers a machine that stopped before the new one started. If the old machine might still be running, stop it first.

## Litestream: replicating the database to R2

`deploy/fly/start.sh` runs pao under Litestream (`litestream replicate -exec "pao app ..."`), which streams `keys/state/ratchet.db` to an S3-compatible bucket. Config: `deploy/fly/litestream.yml` (installed as `/etc/litestream.yml`; the image installs Litestream v0.3.13).

Setup (once):

1. In Cloudflare, create an R2 bucket (e.g. `ratchet-db`) and an R2 API token with Object Read & Write on that bucket only.
2. Set the secrets: `LITESTREAM_BUCKET` (e.g. `ratchet-db`), `LITESTREAM_ENDPOINT` (`https://<account-id>.r2.cloudflarestorage.com`), `LITESTREAM_ACCESS_KEY_ID` and `LITESTREAM_SECRET_ACCESS_KEY`. `LITESTREAM_PATH` is optional (default `ratchet`). Set them through a pipe inside `2password run`, as above.

Without all four, start.sh logs `... not set: ratchet.db is not replicated` and runs pao alone.

On a volume without `ratchet.db` (new, replaced or wiped), start.sh first runs `litestream restore -if-replica-exists`. If that brought a database back, it leaves `ratchet.db.restored`, and pao then sends nothing live for 3 minutes (the restored database can miss sends made after its last sync) and lists the restore in `/api/health` `persist_problems`.

Restore drill (on a staging app, never on the live one while it runs):

1. Arm a shadow order, wait a minute for Litestream to sync.
2. Stop the machine, destroy its volume, create a new empty one, start the machine.
3. Check the logs for the restore, `/api/health` `persist_problems` for `ratchet.db was restored from the replica`, that the order is listed and resumes, and that a live send in the first 3 minutes is refused.

One writer only: never run two machines replicating to the same replica path.
