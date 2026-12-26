#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGET_DIR=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
CLIENT_VERSION=$(python3 -c 'import tomllib; print(tomllib.load(open("crates/client/Cargo.toml","rb"))["package"]["version"])')
SERVER_VERSION=$(python3 -c 'import tomllib; print(tomllib.load(open("crates/server/Cargo.toml","rb"))["package"]["version"])')
PROTO_VERSION=$(python3 -c 'import re; print(int(re.search(r"PROTOCOL_VERSION:\s*u32\s*=\s*(\d+)", open("crates/proto/src/lib.rs").read()).group(1)))')

echo "Building Vibecord client v$CLIENT_VERSION / server v$SERVER_VERSION (protocol v$PROTO_VERSION)..."
cargo build --release -p vibecord-client --bin vibecord -p vibecord-server --bin vibecordd
cargo xwin build --release -p vibecord-client --bin vibecord --target x86_64-pc-windows-msvc
./scripts/build-android.sh

mkdir -p dist
cp "$TARGET_DIR/release/vibecord" dist/Vibecord-linux-x86_64
cp "$TARGET_DIR/release/vibecordd" dist/vibecord-server-linux-x86_64
cp "$TARGET_DIR/x86_64-pc-windows-msvc/release/vibecord.exe" dist/Vibecord-windows-x86_64.exe
chmod 755 dist/Vibecord-linux-x86_64 dist/vibecord-server-linux-x86_64
chmod 644 dist/Vibecord-windows-x86_64.exe dist/Vibecord-arm64.apk

(cd dist && sha256sum Vibecord-arm64.apk Vibecord-linux-x86_64 Vibecord-windows-x86_64.exe vibecord-server-linux-x86_64 > SHA256SUMS.txt)

for f in dist/Vibecord-linux-x86_64 dist/Vibecord-windows-x86_64.exe dist/vibecord-server-linux-x86_64; do
    gzip -6 -c "$f" > "$f.gz"
    chmod 644 "$f.gz"
done

python3 - "$CLIENT_VERSION" "$SERVER_VERSION" "$PROTO_VERSION" <<'PY'
import hashlib, json, pathlib, sys
client_version, server_version, proto_version = sys.argv[1], sys.argv[2], int(sys.argv[3])
assets = {}
mapping = {
    "windows-x86_64": "Vibecord-windows-x86_64.exe",
    "linux-x86_64": "Vibecord-linux-x86_64",
    "android-arm64": "Vibecord-arm64.apk",
    "server-linux-x86_64": "vibecord-server-linux-x86_64",
}
for key, fname in mapping.items():
    p = pathlib.Path("dist") / fname
    if p.exists():
        raw = p.read_bytes()
        assets[key] = {
            "file": fname,
            "sha256": hashlib.sha256(raw).hexdigest(),
            "size": len(raw),
        }
manifest = {
    "version": client_version,
    "server_version": server_version,
    "protocol_version": proto_version,
    "assets": assets,
}
pathlib.Path("dist/latest.json").write_text(json.dumps(manifest, indent=2) + "\n")
PY

ls -lh dist/
cat dist/latest.json
