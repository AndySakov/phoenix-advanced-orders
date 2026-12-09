#!/bin/sh
# keys/ is the Fly volume: the app's delegate key, its Privy wallet list and the database
# (keys/state/ratchet.db) live there across deploys.
# On the first boot, seed the keys from secrets (DELEGATE_KEY_B64, PRIVY_STORE_B64, base64 of the files) if given.
set -e
cd /app
mkdir -p keys/state
if [ ! -s keys/delegate.json ] && [ -n "$DELEGATE_KEY_B64" ]; then printf '%s' "$DELEGATE_KEY_B64" | base64 -d > keys/delegate.json; fi
if [ -n "$PRIVY_APP_ID" ] && [ ! -s "keys/privy-$PRIVY_APP_ID.json" ] && [ -n "$PRIVY_STORE_B64" ]; then printf '%s' "$PRIVY_STORE_B64" | base64 -d > "keys/privy-$PRIVY_APP_ID.json"; fi
unset DELEGATE_KEY_B64 PRIVY_STORE_B64
APP="pao app --port 8080 --bind 0.0.0.0 --web /app/web --public-host ratchet-app.teminife.com --public-host ratchet-app.fly.dev"
DB=/app/keys/state/ratchet.db
if [ -n "$LITESTREAM_BUCKET" ] && [ -n "$LITESTREAM_ENDPOINT" ] && [ -n "$LITESTREAM_ACCESS_KEY_ID" ] && [ -n "$LITESTREAM_SECRET_ACCESS_KEY" ]; then
  : "${LITESTREAM_PATH:=ratchet}"; export LITESTREAM_PATH
  if [ ! -s "$DB" ]; then
    # A new or replaced volume: take the database back from the replica, if there is one.
    if ! litestream restore -config /etc/litestream.yml -if-replica-exists "$DB"; then
      # Never crash-loop, and never trade live on a database that may be missing state:
      # start with live sending switched off and say why.
      echo "litestream restore failed: starting with RATCHET_LIVE=0 (no live sends) until this is fixed"
      export RATCHET_LIVE=0
      exec env -u LITESTREAM_ACCESS_KEY_ID -u LITESTREAM_SECRET_ACCESS_KEY $APP
    fi
    # pao treats sends the restored database didn't record as unknown: no live send for 3 minutes.
    if [ -s "$DB" ]; then touch "$DB.restored"; fi
  fi
  # pao never sees the bucket credentials: only litestream needs them.
  exec litestream replicate -config /etc/litestream.yml -exec "env -u LITESTREAM_ACCESS_KEY_ID -u LITESTREAM_SECRET_ACCESS_KEY $APP"
fi
echo "LITESTREAM_BUCKET, LITESTREAM_ENDPOINT, LITESTREAM_ACCESS_KEY_ID or LITESTREAM_SECRET_ACCESS_KEY not set: ratchet.db is not replicated"
exec $APP
