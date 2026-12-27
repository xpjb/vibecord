<h1>
  <img src="assets/icon.svg" width="34" align="absmiddle" alt="Vibecord icon" />
  Vibecord
</h1>

Self-hosted chat for private communities. Native Rust client that runs on Windows, Linux, Android, and the web, backed by a single server you run yourself.

<p>
  <img src="docs/screenshots/desktop.png" width="73%" alt="Vibecord desktop client" />
  &nbsp;
  <img src="docs/screenshots/mobile.png" width="23%" alt="Vibecord mobile client" />
</p>

## Features

- Text channels, forums, replies, pins, and reactions
- Voice channels and screen sharing
- Markdown, inline image/video viewer, file uploads, and custom emojis (PNG & GIF)
- Chat minimap, custom avatars, and optional inline translation
- Invite-only access, multi-device login, and a private admin panel
- One-click in-place updates on desktop
- First-class bot support and an open protocol ([PROTOCOL.md](PROTOCOL.md))

## Self-Hosting

Start the server (`vibecordd`):

```sh
./scripts/build-web.sh
cargo run --release -p vibecord-server -- \
  --server-name "My Server" \
  --public-listen 127.0.0.1:8080 \
  --admin-listen 127.0.0.1:8081 \
  --public-url https://chat.example.com
```

Open `http://127.0.0.1:8081` to manage channels and invites, and put TLS in front of `--public-listen` (see [deploy/Caddyfile.example](deploy/Caddyfile.example)).

Build clients:

```sh
cargo run --release -p vibecord-client --bin vibecord  # Linux / Windows
./scripts/build-web.sh                                 # Web
./scripts/build-android.sh                             # Android APK
```

## Bots & Protocol

Bots and third-party clients use the same HTTP/WebSocket protocol documented in [PROTOCOL.md](PROTOCOL.md) (see [crates/qwenbot](crates/qwenbot) for an example AI bot). Open a PR against [crates/proto/src/lib.rs](crates/proto/src/lib.rs) if you want protocol changes.
