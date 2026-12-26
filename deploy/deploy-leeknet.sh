#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

HOST="${DEPLOY_HOST:-root@45.77.218.179}"
REMOTE_ROOT="${DEPLOY_ROOT:-/opt/leeknet}"
SSH=(ssh -T -o BatchMode=yes -o ConnectTimeout=15)
RSYNC_RSH='ssh -T -o BatchMode=yes -o ConnectTimeout=15'

./scripts/build-web.sh
cargo build --release -p vibecord-server --bin vibecordd

TARGET_DIR=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')

"${SSH[@]}" "$HOST" "mkdir -p $REMOTE_ROOT/data $REMOTE_ROOT/releases $REMOTE_ROOT/web-dist $REMOTE_ROOT/fonts"
rsync -rtz --delete --chmod=D755,F644 -e "$RSYNC_RSH" web-dist/ "$HOST:$REMOTE_ROOT/web-dist/"
rsync -rtz --chmod=D755,F644 -e "$RSYNC_RSH" assets/fonts/ "$HOST:$REMOTE_ROOT/fonts/"
if [[ -d dist ]]; then
    rsync -rtz --delete --chmod=D755,F644 -e "$RSYNC_RSH" dist/ "$HOST:$REMOTE_ROOT/releases/"
fi
rsync -tz --chmod=F755 -e "$RSYNC_RSH" "$TARGET_DIR/release/vibecordd" "$HOST:$REMOTE_ROOT/vibecordd.new"
rsync -tz --chmod=F644 -e "$RSYNC_RSH" deploy/leeknet.service "$HOST:/etc/systemd/system/leeknet.service"

"${SSH[@]}" "$HOST" bash -s -- "$REMOTE_ROOT" <<'REMOTE'
set -euo pipefail
cd "$1"
mv -f vibecordd.new vibecordd
systemctl daemon-reload
systemctl enable leeknet.service
systemctl restart leeknet.service
systemctl is-active --quiet leeknet.service
REMOTE
