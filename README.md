# Vibecord

Single-node Discord replacement built in Rust.

- **Public surface**: single binary (`vibenetd`) behind Caddy for TLS, serving the WebSocket wire protocol, attachment API, native release downloads, and the compiled WebGPU WASM client.
- **Admin surface**: separate local / Tailnet-only port (`--admin-listen`) with a built-in dashboard for one-time invite links (`/#invite=...`), device pairing, instant revocation, feedback triage, and `text` / `forum` / `voice` channel management.
- **Client**: one codebase (`chad` + `sanscale` + `barkdown`) compiling to Linux, Windows, Android, and WebGPU WASM, with text/forum channels, threads, attachments, custom emojis (static + animated GIF), and voice/screen-share.
- **Third-party clients & bots**: bots and external clients speak the same HTTP + WebSocket JSON wire protocol defined in [crates/proto/src/lib.rs](crates/proto/src/lib.rs) and [crates/server/src/public.rs](crates/server/src/public.rs).

## Build Web Client & Run Server

```sh
./scripts/build-web.sh
cargo run -p vibenet-server -- \
  --public-listen 127.0.0.1:8080 \
  --admin-listen 127.0.0.1:8081 \
  --public-url https://chat.example.com
```

Open `http://127.0.0.1:8081` (or your Tailnet admin address) to create channels and generate one-time user/bot invites. Front `127.0.0.1:8080` with Caddy using [deploy/Caddyfile.example](deploy/Caddyfile.example).

## Native & Mobile Clients

```sh
# Desktop (Linux / Windows)
cargo run -p vibenet-client --bin vibenet

# Android APK
./scripts/build-android.sh
```

## Bot Examples (Including Qwenbot)

```sh
# Echo bot
cargo run -p vibenet-server --example bot -- \
  --server http://127.0.0.1:8080 \
  --invite <BOT_INVITE_CODE> \
  --handle echo_bot

# Qwenbot (OpenRouter Qwen with web search + multimodal images)
OPENROUTER_KEY=sk-or-... cargo run -p vibenet-qwenbot -- \
  --server http://127.0.0.1:8080 \
  --invite <BOT_INVITE_CODE> \
  --handle qwenbot
```
