# Deploying the app to Fly.io

The live app at https://ratchet-app.teminife.com runs on Fly (app `ratchet-app`, region `lhr`,
one shared-cpu-1x machine with 512 MB). From the repo root:

    flyctl deploy --remote-only --ha=false

- `Dockerfile` builds `pao` in release mode on Fly's builder and ships it with `data/` and the web UI.
- `deploy/fly/start.sh` runs `pao app` on port 8080 with both public hosts.
- `keys/` is the Fly volume `ratchet_keys`: the app's delegate key and its Privy wallet list.
  On a fresh volume, `start.sh` seeds them from the `DELEGATE_KEY_B64` and `PRIVY_STORE_B64` secrets.
- Secrets: `PRIVY_APP_SECRET`, `DELEGATE_KEY_B64`, `PRIVY_STORE_B64`. `PRIVY_APP_ID` is in `fly.toml`.
  Set them through a pipe inside `2password run`, never through its stdout, which masks values:

      2password run --env 'PRIVY_APP_SECRET=op://...' -- sh -c \
        'printf "PRIVY_APP_SECRET=%s\n" "$PRIVY_APP_SECRET" | flyctl secrets import --app ratchet-app'

- DNS: `ratchet-app.teminife.com` is a DNS-only CNAME to Fly; Fly issues its certificate.
