#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGET_DIR=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
VERSION=$(python3 -c 'import tomllib; print(tomllib.load(open("crates/client/Cargo.toml","rb"))["package"]["version"])')

echo "Building Vibecord v$VERSION release artifacts..."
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

python3 - "$VERSION" <<'PY'
import hashlib, json, pathlib, sys
version = sys.argv[1]
assets = {}
mapping = {
    "windows-x86_64": "Vibecord-windows-x86_64.exe",
    "linux-x86_64": "Vibecord-linux-x86_64",
    "android-arm64": "Vibecord-arm64.apk",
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
manifest = {"version": version, "assets": assets}
pathlib.Path("dist/latest.json").write_text(json.dumps(manifest, indent=2) + "\n")
PY

ls -lh dist/
cat dist/latest.json
