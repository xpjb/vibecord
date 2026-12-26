# Vibecord Wire Protocol

**Single source of truth for all JSON types and frames:** [crates/proto/src/lib.rs](crates/proto/src/lib.rs)
**Public HTTP + WebSocket router:** [crates/server/src/public.rs](crates/server/src/public.rs)

This document describes the transport lifecycle and conventions without duplicating field tables from `vibecord-proto`.
Want a protocol change or addition for a third-party client? Open a PR against [crates/proto/src/lib.rs](crates/proto/src/lib.rs).

---

## 1. Versioning & Compatibility

- `PROTOCOL_VERSION` (currently `1`) is returned by `GET /api/info` (`ServerInfo.protocol_version`) and `ServerFrame::Hello.protocol_version`. It only increments on wire-breaking changes (`vibecord-proto` crate major tracks `PROTOCOL_VERSION`).
- `vibecord-server` (`ServerInfo.server_version`) and `vibecord-client` are versioned independently of each other and of `PROTOCOL_VERSION`.
- Clients MUST ignore unknown JSON fields and unknown `ServerFrame` variants so servers can add optional features without breaking third-party clients.
- All public `/api/*` routes return CORS headers (`Access-Control-Allow-Origin: *`, `OPTIONS` preflight -> `204`) so third-party web clients work cross-origin.

---

## 2. Authentication & HTTP Endpoints

Authenticated routes require `Authorization: Bearer <access_token>`. Error responses return JSON `ErrorResponse { code, message }`.

| Method | Path | Auth | Request / Response (`vibecord-proto`) |
|---|---|---|---|
| `GET` | `/api/info` | None | `-> ServerInfo` (includes `auth_modes`: `["invite", "passphrase"]`) |
| `GET` | `/invite/{code}` | None | Canonical shareable invite URL (HTML landing/redirect for web; clients parse `/invite/{code}` and legacy `/#invite={code}`) |
| `POST` | `/api/invites/inspect` | None | `InspectInviteRequest -> InspectInviteResponse` (`kind`: `join \| recovery \| pair`, `expires_at`, `uses_remaining`) |
| `POST` | `/api/invites/redeem` | None | `RedeemInviteRequest -> RedeemInviteResponse` (optional `passphrase` on `join`; required new `passphrase` on `recovery`) |
| `POST` | `/api/auth/login` | None | `LoginRequest -> RedeemInviteResponse` (handle + passphrase multi-device sign-in) |
| `POST` | `/api/auth/passphrase` | Bearer | `SetPassphraseRequest -> 204` (set or change passphrase; optionally revokes other devices) |
| `GET` | `/api/devices` | Bearer | `-> Vec<DeviceInfo>` (caller's active devices) |
| `POST` | `/api/devices/pair` | Bearer | `PairDeviceRequest -> PairDeviceResponse` |
| `DELETE` | `/api/devices/{id}` | Bearer | Revokes one of the caller's devices -> `204` |
| `POST` | `/api/attachments` | Bearer | `multipart/form-data` file field (<= `MAX_ATTACHMENT_BYTES`) `-> UploadAttachmentResponse` |
| `GET` | `/api/attachments/{id}` | Bearer | Raw attachment bytes (`Accept-Ranges: bytes`, HTTP `Range` supported) |
| `POST` | `/api/feedback` | Optional | `SubmitFeedbackRequest -> FeedbackEntry` |

---

## 3. WebSocket Lifecycle (`/ws`)

1. Connect to `ws://<host>/ws` or `wss://<host>/ws` (preserving any base path prefix from `public_url`).
2. Send `ClientFrame::Auth { token }` as the **first** text frame within 10 seconds.
3. Server responds with `ServerFrame::Hello { ... }` containing the initial snapshot (channels, members, online IDs, recent threads, pinned threads, custom emojis, voice participants, ICE servers).
4. All subsequent JSON text frames are tagged with `"type"` in `snake_case` (`ClientFrame` / `ServerFrame` in [crates/proto/src/lib.rs](crates/proto/src/lib.rs)).
5. Keepalive: send `ClientFrame::Ping`; server replies `ServerFrame::Pong`.
6. History pagination & catch-up: send `ClientFrame::Subscribe { channel_id, thread_id, before_seq, after_seq, limit }` (`before_seq` loads older messages backward; `after_seq` loads newer messages forward on reconnect); server replies `ServerFrame::History { messages, has_more, pinned_messages, .. }`.
7. Cross-device read state: `ServerFrame::Hello.read_states` maps `channel_id -> last_read_seq`. Send `ClientFrame::MarkRead { channel_id, seq }` as messages are viewed; the server persists it and syncs your other sessions via `ServerFrame::ReadStateUpdated`.

---

## 4. Minimal Core vs Optional Client Layers

A minimal third-party client or bot only needs:
- `POST /api/invites/redeem` (once, to persist `access_token`)
- `/ws` with `Auth`, `Subscribe`, `SendMessage`, `Ping`, and handling `Hello`, `History`, `MessageCreated`

Everything else is **optional** and can be ignored safely:
- **Rich text & custom emojis (rendering layer)**: Message bodies are plain UTF-8 text (official client renders CommonMark/GFM Markdown). Custom server emojis are listed in `Hello.custom_emojis` (and kept fresh via `EmojiCreated` / `EmojiUpdated` / `EmojiDeleted`). Clients render both Discord-style `<:name:id>` / `<a:name:id>` tokens (resolved by stable `id`, surviving renames) and `:name:` shortcodes. `ToggleReaction.emoji` accepts Unicode emoji, `:name:`, or `<:name:id>` (server canonicalizes matching `:name:` reactions to `<:name:id>`). A client that does not render custom emojis can simply show the text token.
- **Attachments**: Upload via `POST /api/attachments` first, then pass the returned `attachment.id` in `SendMessage.attachment_ids`, `CreateThread.attachment_ids`, `UpdateAvatar`, or `CreateEmoji`/`UpdateEmoji`.
- **Threads / Forums**: `ChannelKind::Forum` channels use `ListThreads`, `CreateThread`, and `Subscribe` / `SendMessage` with `thread_id: Some(...)`.
- **Voice & Screen-Share (optional)**:
  - Presence in voice channels uses `VoiceJoin`, `VoiceLeave`, `VoiceState`, and `ServerFrame::VoiceUpdated`.
  - Both voice audio (Opus 48 kHz) and screen-share video (H.264) use standard P2P WebRTC signaled over `/ws` via typed `ClientFrame::RtcSignal` / `ServerFrame::RtcSignal` (`RtcSignalPayload::Sdp` / `RtcSignalPayload::Candidate` in [crates/proto/src/lib.rs](crates/proto/src/lib.rs)). There are no custom binary WebSocket frames.
