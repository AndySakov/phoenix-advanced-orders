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
- Fly's docs say nothing about fsync or crash consistency. The app syncs every write itself: each JSON file is written to a temporary file, fsynced, renamed, and its directory fsynced; each event line is appended and fsynced. A process crash or a machine restart loses nothing that was written. A host or drive failure loses whatever came after the last snapshot.

What that means for live mode:

- A restore from a snapshot can bring back an old `pending.json`. Each send in it holds its trader until the chain says it landed or expired. Old signatures settle at once, so this costs one RPC check per trader.
- A restore can also bring back old orders. They resume from a fresh read of the chain, so check the orders list after a restore. Orders and stops placed on Phoenix since the snapshot are on chain, but the app doesn't know about them.
- A lost or new volume starts empty: no orders, no pending sends. The server can't know what an earlier machine sent, so on a volume with no state it sends nothing live for 3 minutes after it starts, longer than a blockhash stays valid. That covers a machine that stopped before the new one started. If the old machine might still be running, stop it first.
