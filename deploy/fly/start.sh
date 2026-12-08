#!/bin/sh
# keys/ is the Fly volume: the app's delegate key and its Privy wallet list live there across deploys.
# On the first boot, seed them from secrets (DELEGATE_KEY_B64, PRIVY_STORE_B64, base64 of the files) if given.
set -e
cd /app
mkdir -p keys
if [ ! -s keys/delegate.json ] && [ -n "$DELEGATE_KEY_B64" ]; then printf '%s' "$DELEGATE_KEY_B64" | base64 -d > keys/delegate.json; fi
if [ -n "$PRIVY_APP_ID" ] && [ ! -s "keys/privy-$PRIVY_APP_ID.json" ] && [ -n "$PRIVY_STORE_B64" ]; then printf '%s' "$PRIVY_STORE_B64" | base64 -d > "keys/privy-$PRIVY_APP_ID.json"; fi
unset DELEGATE_KEY_B64 PRIVY_STORE_B64
exec pao app --port 8080 --bind 0.0.0.0 --web /app/web --public-host ratchet-app.teminife.com --public-host ratchet-app.fly.dev
