#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mkdir -p web-dist/pkg assets/fonts

if [[ ! -f assets/fonts/sans.ttf ]]; then
    cp /usr/share/fonts/TTF/DejaVuSans.ttf assets/fonts/sans.ttf
    cp /usr/share/fonts/TTF/DejaVuSans-Bold.ttf assets/fonts/sans-bold.ttf
    cp /usr/share/fonts/TTF/DejaVuSans-Oblique.ttf assets/fonts/sans-italic.ttf
    cp /usr/share/fonts/TTF/DejaVuSansMono.ttf assets/fonts/mono.ttf
fi

cargo build --release --target wasm32-unknown-unknown -p vibenet-client --lib

WASM="target/wasm32-unknown-unknown/release/vibenet_client.wasm"
wasm-bindgen --target web --out-name app --out-dir web-dist/pkg "$WASM"
cp web/index.html web/app.js web/webrtc.js web-dist/

ls -lh web-dist/pkg/app_bg.wasm
