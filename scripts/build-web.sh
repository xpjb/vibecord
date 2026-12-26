#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mkdir -p web-dist/pkg assets/fonts

# Use lean Liberation Sans/Mono (~1.5 MB raw, ~600 KB compressed) instead of 2.4 MB DejaVu.
if [[ -f /usr/share/fonts/liberation/LiberationSans-Regular.ttf ]]; then
    cp /usr/share/fonts/liberation/LiberationSans-Regular.ttf assets/fonts/sans.ttf
    cp /usr/share/fonts/liberation/LiberationSans-Bold.ttf assets/fonts/sans-bold.ttf
    cp /usr/share/fonts/liberation/LiberationSans-Italic.ttf assets/fonts/sans-italic.ttf
    cp /usr/share/fonts/liberation/LiberationMono-Regular.ttf assets/fonts/mono.ttf
elif [[ ! -f assets/fonts/sans.ttf ]]; then
    cp /usr/share/fonts/TTF/DejaVuSans.ttf assets/fonts/sans.ttf
    cp /usr/share/fonts/TTF/DejaVuSans-Bold.ttf assets/fonts/sans-bold.ttf
    cp /usr/share/fonts/TTF/DejaVuSans-Oblique.ttf assets/fonts/sans-italic.ttf
    cp /usr/share/fonts/TTF/DejaVuSansMono.ttf assets/fonts/mono.ttf
fi

cargo build --release --target wasm32-unknown-unknown -p vibecord-client --lib

TARGET_DIR=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
WASM="$TARGET_DIR/wasm32-unknown-unknown/release/vibecord_client.wasm"
wasm-bindgen --target web --remove-name-section --remove-producers-section \
    --out-name app --out-dir web-dist/pkg "$WASM"
cp web/index.html web/app.js web/webrtc.js web/favicon.svg web-dist/

python3 - <<'PY'
import hashlib, json, pathlib
files = {
    "wasm": pathlib.Path("web-dist/pkg/app_bg.wasm"),
    "sans": pathlib.Path("assets/fonts/sans.ttf"),
    "bold": pathlib.Path("assets/fonts/sans-bold.ttf"),
    "italic": pathlib.Path("assets/fonts/sans-italic.ttf"),
    "mono": pathlib.Path("assets/fonts/mono.ttf"),
    "emoji": pathlib.Path("assets/fonts/emoji.ttf"),
}
manifest = {}
for key, path in files.items():
    data = path.read_bytes()
    manifest[key] = {
        "bytes": len(data),
        "hash": hashlib.sha256(data).hexdigest()[:16],
    }
pathlib.Path("web-dist/pkg/manifest.json").write_text(json.dumps(manifest))
PY

ls -lh web-dist/pkg/app_bg.wasm assets/fonts/*.ttf
