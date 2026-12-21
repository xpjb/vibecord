# Ripcord

Single-node Discord replacement built in Rust (originally prototyped as `vibenet`).

- **Public surface**: single binary (`vibenetd`) behind Caddy for public TLS, serving the WebSocket wire protocol, attachment API, and the compiled WASM WebGPU client.
- **Admin surface**: separate local / Tailnet-only port (`--admin-listen`) with a built-in dashboard for one-time invite links (`/#invite=...`), device pairing, instant revocation, and `text` / `forum` channel management.
- **Client**: one paint-walk + handle-event codebase (`chad` + `sanscale` grayscale text quality + `barkdown` without `syntect`) compiling to both native desktop (multi-server) and WebGPU WASM.
- **First-class bots**: bots redeem a bot invite and speak the exact same WebSocket wire protocol as human clients.

## Build Web Client & Run Server

```sh
./scripts/build-web.sh
cargo run -p vibenet-server -- \
  --public-listen 127.0.0.1:8080 \
  --admin-listen 127.0.0.1:8081 \
  --public-url https://chat.example.com
```

Open `http://127.0.0.1:8081` (or your Tailnet admin address) to create channels and generate one-time user/bot invites. Front `127.0.0.1:8080` with Caddy using [deploy/Caddyfile.example](deploy/Caddyfile.example).

## Native Desktop Client

```sh
cargo run -p vibenet-client --bin vibenet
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
