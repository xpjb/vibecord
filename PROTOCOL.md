# Vibecord Wire Protocol

**Single source of truth for all JSON types and frames:** [crates/proto/src/lib.rs](crates/proto/src/lib.rs)
**Public HTTP + WebSocket router:** [crates/server/src/public.rs](crates/server/src/public.rs)

This document describes the transport lifecycle and conventions without duplicating field tables from `vibecord-proto`.
Want a protocol change or addition for a third-party client? Open a PR against [crates/proto/src/lib.rs](crates/proto/src/lib.rs).

---

## 1. Versioning & Compatibility

- `PROTOCOL_VERSION` (currently `1`) is returned by `GET /api/info` (`ServerInfo.protocol_version`) and `ServerFrame::Hello.protocol_version`.
- Clients MUST ignore unknown JSON fields and unknown `ServerFrame` variants so servers can add optional features without breaking third-party clients.
- All public `/api/*` routes return CORS headers (`Access-Control-Allow-Origin: *`, `OPTIONS` preflight -> `204`) so third-party web clients work cross-origin.

---

## 2. Authentication & HTTP Endpoints

Authenticated routes require `Authorization: Bearer <access_token>`. Error responses return JSON `ErrorResponse { code, message }`.

| Method | Path | Auth | Request / Response (`vibecord-proto`) |
|---|---|---|---|
| `GET` | `/api/info` | None | `-> ServerInfo` |
| `POST` | `/api/invites/inspect` | None | `InspectInviteRequest -> InspectInviteResponse` |
| `POST` | `/api/invites/redeem` | None | `RedeemInviteRequest -> RedeemInviteResponse` |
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
6. History pagination: send `ClientFrame::Subscribe { channel_id, thread_id, before_seq, limit }`; server replies `ServerFrame::History { messages, has_more, pinned_messages, .. }`.

---

## 4. Minimal Core vs Optional Client Layers

A minimal third-party client or bot only needs:
- `POST /api/invites/redeem` (once, to persist `access_token`)
- `/ws` with `Auth`, `Subscribe`, `SendMessage`, `Ping`, and handling `Hello`, `History`, `MessageCreated`

Everything else is **optional** and can be ignored safely:
- **Rich text & custom emojis (rendering layer)**: Message bodies are plain UTF-8 text (official client renders CommonMark/GFM Markdown). Custom server emojis are listed in `Hello.custom_emojis` (and kept fresh via `EmojiCreated` / `EmojiUpdated` / `EmojiDeleted`). Both inline text and `ToggleReaction.emoji` use `:name:` shortcodes (case-insensitive on send; normalized to lowercase `:name:` by the server, matching Unicode emoji reactions uniformly). A client that does not render custom emojis can simply show `:name:` as text.
- **Attachments**: Upload via `POST /api/attachments` first, then pass the returned `attachment.id` in `SendMessage.attachment_ids`, `CreateThread.attachment_ids`, `UpdateAvatar`, or `CreateEmoji`/`UpdateEmoji`.
- **Threads / Forums**: `ChannelKind::Forum` channels use `ListThreads`, `CreateThread`, and `Subscribe` / `SendMessage` with `thread_id: Some(...)`.
- **Voice & Screen-Share (optional / provisional)**:
  - Presence in voice channels uses `VoiceJoin`, `VoiceLeave`, `VoiceState`, and `ServerFrame::VoiceUpdated`.
  - Peer WebRTC signaling currently rides inside `ClientFrame::RtcSignal` / `ServerFrame::RtcSignal` (`{ sdp }` / `{ candidate }` JSON payloads; see [web/webrtc.js](web/webrtc.js)).
  - Native desktop screen-share currently also uses a provisional binary WebSocket relay (`hub.rs:relay_voice_binary`). Voice/video transport is subject to unification before being frozen for third-party clients.
