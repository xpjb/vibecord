<h1>
  <img src="assets/icon.svg" width="34" align="absmiddle" alt="Vibecord icon" />
  Vibecord
</h1>

Self-hosted chat for private communities. One Rust binary and SQLite database on the server; one GPU-rendered client that compiles for Linux, Windows, Android, and WebGPU browsers.

<p>
  <img src="docs/screenshots/desktop.png" width="73%" alt="Vibecord desktop client" />
  &nbsp;
  <img src="docs/screenshots/mobile.png" width="23%" alt="Vibecord mobile client" />
</p>

## Features

- **Text, forums, and threads**: text channels, forum channels with recent-activity tracking and personal thread pins, replies, edits, pinned messages, and reactions.
- **Markdown and media**: CommonMark/GFM rendering, clickable links, inline image/video previews with a zoomable viewer, file uploads, and server custom emojis (static PNG and animated GIF with optional corner background removal).
- **Voice and screen share**: P2P WebRTC voice (Opus) and screen sharing (H.264) signaled over `/ws`, with speaking indicators and audio cues.
- **Chat minimap and navigation**: GPU-rendered minimap with sender icons, scrollback history, `@mention` and `:emoji:` autocomplete, circular avatar cropping, and optional inline translation via any OpenAI-compatible API.
- **Private access**: invite-only sign-up (`/invite/<code>`, reusable or single-use), optional passphrases for multi-device login, device pairing and instant revocation, and an admin panel isolated on `--admin-listen` (localhost or Tailnet).
- **One client codebase**: built on [`chad`](https://github.com/xpjb/chad), [`sanscale`](https://github.com/xpjb/sanscale), and [`barkdown`](https://github.com/xpjb/barkdown) for Linux, Windows, Android, and WebGPU WASM, with in-place click-to-update on desktop.
- **Bots and third-party clients**: bots and external clients speak the same HTTP + WebSocket JSON protocol. See [PROTOCOL.md](PROTOCOL.md) and [crates/proto/src/lib.rs](crates/proto/src/lib.rs).

## Layout

- `crates/server` (`vibecordd`): single-node HTTP/WebSocket server, SQLite store, attachment storage, web/release asset host, and admin dashboard.
- `crates/client` (`vibecord`): desktop, Android, and WASM client.
- `crates/proto` (`vibecord-proto`): shared wire types and `PROTOCOL_VERSION`.
- `crates/qwenbot` (`vibecord-qwenbot`): example AI bot using OpenRouter with web search and image inputs.

## Running a Server

Build the web client bundle, then start `vibecordd`:

```sh
./scripts/build-web.sh
cargo run --release -p vibecord-server -- \
  --server-name "My Server" \
  --public-listen 127.0.0.1:8080 \
  --admin-listen 127.0.0.1:8081 \
  --public-url https://chat.example.com
```

Open `http://127.0.0.1:8081` (or your Tailnet admin address) to manage channels, create user/bot invites, revoke devices, and triage user feedback. Put Caddy in front of `--public-listen` for TLS using [deploy/Caddyfile.example](deploy/Caddyfile.example).

## Building Clients

```sh
# Desktop (Linux / Windows)
cargo run --release -p vibecord-client --bin vibecord

# WebGPU WASM bundle (outputs to web-dist/)
./scripts/build-web.sh

# Android APK (outputs to dist/Vibecord-arm64.apk)
./scripts/build-android.sh

# Full release bundle + gzipped downloads + latest.json
./scripts/build-releases.sh
```

## Bots

Create a bot invite in the admin panel, then run a bot against your server:

```sh
# Minimal echo bot
cargo run -p vibecord-server --example bot -- \
  --server http://127.0.0.1:8080 \
  --invite <BOT_INVITE_CODE> \
  --handle echo_bot

# Qwenbot (OpenRouter)
OPENROUTER_KEY=sk-or-... cargo run -p vibecord-qwenbot -- \
  --server http://127.0.0.1:8080 \
  --invite <BOT_INVITE_CODE> \
  --handle qwenbot
```

## Protocol & Contributions

Wire compatibility is tracked by `PROTOCOL_VERSION` in [crates/proto/src/lib.rs](crates/proto/src/lib.rs), independent of client and server release versions. If you are building a third-party client or bot and want a protocol change, open a PR against [crates/proto/src/lib.rs](crates/proto/src/lib.rs).
