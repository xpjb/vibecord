use crate::{AppState, db::StoreError, error_response};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
};
use std::sync::Arc;
use tokio::fs;
use vibecord_proto::{
    AdminCreateChannelRequest, AdminCreateInviteRequest, AdminCreateInviteResponse,
    AdminReorderChannelsRequest, AdminStatus, InviteKind, ServerFrame,
};

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(dashboard_html))
        .route("/admin/api/status", get(get_status))
        .route("/admin/api/invites", get(list_invites).post(create_invite))
        .route("/admin/api/invites/{id}/revoke", post(revoke_invite))
        .route("/admin/api/members", get(list_members))
        .route("/admin/api/members/{id}/revoke", post(revoke_member))
        .route("/admin/api/devices/{id}/revoke", post(revoke_device))
        .route("/admin/api/channels", get(list_channels).post(create_channel))
        .route("/admin/api/channels/reorder", post(reorder_channels))
        .route("/admin/api/channels/{id}", delete(delete_channel))
        .route("/admin/api/feedback", get(list_feedback))
        .route("/admin/api/feedback/{id}/done", post(set_feedback_done))
        .route("/admin/api/attachments/{id}", get(download_attachment))
        .with_state(state)
}

async fn dashboard_html() -> Html<&'static str> {
    Html(ADMIN_HTML)
}

async fn get_status(State(state): State<Arc<AppState>>) -> Response {
    match state.store.status_counts() {
        Ok(counts) => {
            let online_members = state.hub.online_member_ids().len();
            (
                StatusCode::OK,
                Json(AdminStatus {
                    server_name: state.server_name.clone(),
                    public_url: state.public_url.clone(),
                    online_members,
                    total_members: counts.total_members,
                    total_channels: counts.total_channels,
                    total_threads: counts.total_threads,
                    total_messages: counts.total_messages,
                    blob_bytes: counts.blob_bytes,
                }),
            )
                .into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn list_invites(State(state): State<Arc<AppState>>) -> Response {
    match state.store.list_invites() {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(err) => error_response(err),
    }
}

async fn create_invite(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdminCreateInviteRequest>,
) -> Response {
    let invite_kind = req.invite_kind.unwrap_or_else(|| {
        if req.target_member_id.is_some() {
            InviteKind::Recovery
        } else {
            InviteKind::Join
        }
    });
    let ttl_secs = req
        .ttl_hours
        .filter(|&h| h > 0)
        .map(|h| (h as i64) * 3600);
    match state.store.create_invite(
        req.kind,
        invite_kind,
        &req.label,
        req.target_member_id.as_deref(),
        req.max_uses,
        ttl_secs,
    ) {
        Ok(inv) => {
            let invite_url = format!(
                "{}/invite/{}",
                state.public_url.trim_end_matches('/'),
                inv.code
            );
            (
                StatusCode::CREATED,
                Json(AdminCreateInviteResponse {
                    id: inv.id,
                    code: inv.code,
                    invite_url,
                    expires_at: inv.expires_at,
                    max_uses: inv.max_uses,
                }),
            )
                .into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn revoke_invite(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.store.revoke_invite(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => error_response(err),
    }
}

async fn list_members(State(state): State<Arc<AppState>>) -> Response {
    let online_ids = state.hub.online_member_ids();
    match state.store.list_members_admin(&online_ids) {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(err) => error_response(err),
    }
}

async fn revoke_member(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.store.revoke_member(&id) {
        Ok(()) => {
            if state.hub.disconnect_member(&id) {
                state.hub.broadcast(ServerFrame::VoiceUpdated {
                    participants: state.hub.voice_participants(),
                });
            }
            state
                .hub
                .broadcast(ServerFrame::MemberRevoked { member_id: id });
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn revoke_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.store.revoke_device(&id) {
        Ok(()) => {
            if state.hub.disconnect_device(&id) {
                state.hub.broadcast(ServerFrame::VoiceUpdated {
                    participants: state.hub.voice_participants(),
                });
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn list_channels(State(state): State<Arc<AppState>>) -> Response {
    match state.store.list_channels() {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(err) => error_response(err),
    }
}

async fn create_channel(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdminCreateChannelRequest>,
) -> Response {
    match state
        .store
        .create_channel(&req.name, req.kind, req.topic.as_deref())
    {
        Ok(channel) => {
            state.hub.broadcast(ServerFrame::ChannelCreated {
                channel: channel.clone(),
            });
            (StatusCode::CREATED, Json(channel)).into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn reorder_channels(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdminReorderChannelsRequest>,
) -> Response {
    match state.store.reorder_channels(&req.channel_ids) {
        Ok(channels) => {
            state.hub.broadcast(ServerFrame::ChannelsReordered {
                channels: channels.clone(),
            });
            (StatusCode::OK, Json(channels)).into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn delete_channel(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.store.delete_channel(&id) {
        Ok(()) => {
            let participants = state.hub.clear_voice_channel(&id);
            state
                .hub
                .broadcast(ServerFrame::VoiceUpdated { participants });
            state
                .hub
                .broadcast(ServerFrame::ChannelDeleted { channel_id: id });
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn list_feedback(State(state): State<Arc<AppState>>) -> Response {
    match state.store.list_feedback() {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(err) => error_response(err),
    }
}

#[derive(serde::Deserialize)]
struct SetFeedbackDoneRequest {
    done: Option<bool>,
}

async fn set_feedback_done(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let done = if body.is_empty() {
        true
    } else {
        match serde_json::from_slice::<SetFeedbackDoneRequest>(&body) {
            Ok(req) => req.done.unwrap_or(true),
            Err(err) => {
                return error_response(StoreError::BadRequest(
                    "invalid_json",
                    err.to_string(),
                ));
            }
        }
    };
    match state.store.set_feedback_done(&id, done) {
        Ok(done_at) => (
            StatusCode::OK,
            Json(serde_json::json!({ "id": id, "done_at": done_at })),
        )
            .into_response(),
        Err(err) => error_response(err),
    }
}

async fn download_attachment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let stored = match state.store.get_attachment(&id) {
        Ok(s) => s,
        Err(err) => return error_response(err),
    };
    let bytes = match fs::read(&stored.path).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(StoreError::NotFound(
                "blob_missing",
                "attachment file missing on disk".into(),
            ));
        }
    };
    let safe_name = stored.meta.filename.replace(['"', '\\', '\r', '\n'], "_");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, stored.meta.mime)
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename=\"{safe_name}\""),
        )
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from(bytes))
        .unwrap()
}

const ADMIN_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Vibecord Admin</title>
<style>
  :root { color-scheme: dark; }
  body { margin:16px auto; padding:0 16px; max-width:960px; background:#111419; color:#d5dee9; font:13px/1.5 ui-monospace,SFMono-Regular,Menlo,monospace; }
  h1 { font-size:16px; margin:0 0 6px; }
  h2 { font-size:13px; margin:18px 0 6px; border-bottom:1px solid #2b3442; padding-bottom:3px; color:#8ecae6; }
  a { color:#67d4ff; }
  fieldset { border:1px solid #2b3442; margin:12px 0; padding:10px 12px; }
  legend { color:#8ecae6; padding:0 4px; }
  label { display:inline-block; margin:4px 10px 4px 0; }
  input, select, button { font:inherit; background:#0c0f14; color:#e5edf7; border:1px solid #354154; padding:3px 6px; }
  button { cursor:pointer; background:#19212c; }
  button:hover { background:#243040; }
  button:disabled { opacity:0.4; cursor:default; }
  table { width:100%; border-collapse:collapse; margin-top:4px; }
  th, td { text-align:left; padding:4px 6px; border:1px solid #252e3b; vertical-align:top; }
  th { background:#161b23; color:#96a6bc; font-weight:normal; }
  .muted { color:#7f8fa6; }
  .err { color:#ef8a93; }
  .ok { color:#73d696; }
  pre.out { background:#0c0f14; border:1px solid #354154; padding:8px; margin:8px 0 0; overflow-x:auto; white-space:pre-wrap; word-break:break-all; }
</style>
</head>
<body>
<h1>Vibecord Admin <span id="srv-title" class="muted"></span> <button type="button" onclick="refreshAll()" style="float:right">Refresh</button></h1>
<div id="stats" class="muted">Loading...</div>

<fieldset>
  <legend>Create Invite</legend>
  <label>Kind:
    <select id="inv-kind">
      <option value="user">user</option>
      <option value="bot">bot</option>
    </select>
  </label>
  <label>Note (optional):
    <input id="inv-label" size="20" placeholder="who / group">
  </label>
  <label>Max uses:
    <select id="inv-max-uses">
      <option value="">Unlimited</option>
      <option value="1">1 (single-use)</option>
      <option value="5">5</option>
      <option value="10">10</option>
    </select>
  </label>
  <label>Expires:
    <select id="inv-ttl">
      <option value="">Never</option>
      <option value="24">24 hours</option>
      <option value="168">7 days</option>
      <option value="720">30 days</option>
    </select>
  </label>
  <button type="button" onclick="createInvite()">Generate</button>
  <div id="inv-output"></div>
</fieldset>

<fieldset>
  <legend>Create Channel</legend>
  <label>Kind:
    <select id="ch-kind">
      <option value="text">text</option>
      <option value="forum">forum</option>
      <option value="voice">voice</option>
    </select>
  </label>
  <label>Name:
    <input id="ch-name" size="18" placeholder="general">
  </label>
  <label>Topic:
    <input id="ch-topic" size="28" placeholder="optional">
  </label>
  <button type="button" onclick="createChannel()">Create</button>
  <span id="ch-error" class="err"></span>
</fieldset>

<h2>Channels</h2>
<table>
  <thead><tr><th>Order</th><th>Name</th><th>Kind</th><th>Topic</th><th>Action</th></tr></thead>
  <tbody id="channels-body"></tbody>
</table>

<h2>Members &amp; Devices</h2>
<table>
  <thead><tr><th>Handle</th><th>Status</th><th>Devices</th><th>Action</th></tr></thead>
  <tbody id="members-body"></tbody>
</table>

<h2>Invites</h2>
<table>
  <thead><tr><th>Note</th><th>Kind</th><th>Uses</th><th>Status</th><th>Expires</th><th>Action</th></tr></thead>
  <tbody id="invites-body"></tbody>
</table>

<h2>Feedback Log <button type="button" id="fb-filter-btn" style="margin-left:8px" onclick="toggleDoneFeedback()">Hide Done</button></h2>
<table>
  <thead><tr><th>Time</th><th>From</th><th>Context</th><th>Message</th><th>Status</th></tr></thead>
  <tbody id="feedback-body"></tbody>
</table>

<script>
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const fmtTime = ts => ts ? new Date(ts * 1000).toLocaleString() : '-';
const fmtBytes = b => b < 1024 ? b + ' B' : b < 1048576 ? (b/1024).toFixed(1) + ' KB' : (b/1048576).toFixed(2) + ' MB';
let currentChannels = [];
let currentPublicUrl = '';
let showDoneFeedback = true;

async function api(path, opts) {
  const r = await fetch(path, opts);
  if (!r.ok) throw new Error((await r.text()) || r.statusText);
  return r.status === 204 ? null : r.json();
}

function copyText(text, btn) {
  const done = () => {
    if (!btn) return;
    const prev = btn.textContent;
    btn.textContent = 'Copied';
    setTimeout(() => { btn.textContent = prev; }, 1200);
  };
  if (navigator.clipboard && window.isSecureContext) {
    navigator.clipboard.writeText(text).then(done).catch(() => fallbackCopy(text, done));
  } else {
    fallbackCopy(text, done);
  }
}

function fallbackCopy(text, done) {
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.style.position = 'fixed';
  ta.style.opacity = '0';
  document.body.appendChild(ta);
  ta.select();
  try { if (document.execCommand('copy')) done(); } catch {}
  ta.remove();
}

function showInviteBox(inv, heading = '') {
  const host = document.getElementById('inv-output');
  const headHtml = heading ? `<div class="muted" style="margin-top:6px">${esc(heading)}</div>` : '';
  host.innerHTML = `${headHtml}<div style="display:flex;gap:6px;margin-top:6px;align-items:center">
    <input id="inv-url-out" readonly value="${esc(inv.invite_url)}" style="flex:1" onclick="this.select()">
    <button type="button" id="inv-copy-btn">Copy</button>
  </div>`;
  const btn = document.getElementById('inv-copy-btn');
  btn.onclick = () => copyText(inv.invite_url, btn);
  copyText(inv.invite_url, btn);
  host.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
}

async function createInvite(targetMemberId = null, labelOverride = null, heading = '') {
  const kind = targetMemberId ? 'user' : document.getElementById('inv-kind').value;
  const invite_kind = targetMemberId ? 'recovery' : 'join';
  const label = labelOverride ?? document.getElementById('inv-label').value;
  const rawTtl = document.getElementById('inv-ttl').value;
  const ttl_hours = targetMemberId ? 24 : (rawTtl ? parseInt(rawTtl, 10) : null);
  const rawMax = document.getElementById('inv-max-uses').value;
  const max_uses = targetMemberId ? 1 : (rawMax ? parseInt(rawMax, 10) : null);
  const inv = await api('/admin/api/invites', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ kind, invite_kind, label, target_member_id: targetMemberId, max_uses, ttl_hours })
  });
  showInviteBox(inv, heading);
  document.getElementById('inv-label').value = '';
  refreshAll();
}

async function createChannel() {
  const errEl = document.getElementById('ch-error');
  errEl.textContent = '';
  try {
    await api('/admin/api/channels', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: document.getElementById('ch-name').value,
        kind: document.getElementById('ch-kind').value,
        topic: document.getElementById('ch-topic').value
      })
    });
    document.getElementById('ch-name').value = '';
    document.getElementById('ch-topic').value = '';
    refreshAll();
  } catch (e) { errEl.textContent = ' ' + e.message; }
}

async function moveChannel(id, dir) {
  const ch = currentChannels.find(c => c.id === id);
  if (!ch) return;
  const sameKind = currentChannels.filter(c => c.kind === ch.kind);
  const idx = sameKind.findIndex(c => c.id === id);
  const swapIdx = idx + dir;
  if (idx < 0 || swapIdx < 0 || swapIdx >= sameKind.length) return;
  const targetId = sameKind[swapIdx].id;
  const ids = currentChannels.map(c => c.id);
  const a = ids.indexOf(id), b = ids.indexOf(targetId);
  [ids[a], ids[b]] = [ids[b], ids[a]];
  await api('/admin/api/channels/reorder', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ channel_ids: ids })
  });
  refreshAll();
}

async function deleteChannel(id) {
  if (!confirm('Delete this channel and all its messages?')) return;
  await api('/admin/api/channels/' + id, { method: 'DELETE' });
  refreshAll();
}

async function revokeMember(id) {
  if (!confirm('Revoke this member and disconnect all their devices?')) return;
  await api('/admin/api/members/' + id + '/revoke', { method: 'POST' });
  refreshAll();
}

async function revokeDevice(id) {
  await api('/admin/api/devices/' + id + '/revoke', { method: 'POST' });
  refreshAll();
}

async function revokeInvite(id) {
  await api('/admin/api/invites/' + id + '/revoke', { method: 'POST' });
  refreshAll();
}

async function setFeedbackDone(id, done) {
  await api('/admin/api/feedback/' + encodeURIComponent(id) + '/done', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ done })
  });
  refreshAll();
}

function toggleDoneFeedback() {
  showDoneFeedback = !showDoneFeedback;
  const btn = document.getElementById('fb-filter-btn');
  if (btn) btn.textContent = showDoneFeedback ? 'Hide Done' : 'Show Done';
  refreshAll();
}

async function refreshAll() {
  const [st, channels, members, invites, feedback] = await Promise.all([
    api('/admin/api/status'),
    api('/admin/api/channels'),
    api('/admin/api/members'),
    api('/admin/api/invites'),
    api('/admin/api/feedback')
  ]);
  currentChannels = channels;
  currentPublicUrl = (st.public_url || '').replace(/\/+$/, '');
  const srv = st.server_name || 'unnamed';
  document.title = 'Vibecord Admin — ' + srv;
  document.getElementById('srv-title').textContent = '— server: ' + srv;
  document.getElementById('stats').innerHTML =
    `url: <a href="${esc(st.public_url)}/">${esc(st.public_url)}</a> | ` +
    `online: ${st.online_members}/${st.total_members} | ` +
    `channels: ${st.total_channels} | threads: ${st.total_threads} | ` +
    `messages: ${st.total_messages} | blobs: ${fmtBytes(st.blob_bytes)}`;

  const grouped = ['text', 'forum', 'voice'].flatMap(kind => {
    const list = channels.filter(c => c.kind === kind);
    return list.map((ch, i) => ({ ch, isFirst: i === 0, isLast: i === list.length - 1 }));
  });
  document.getElementById('channels-body').innerHTML = grouped.map(({ ch, isFirst, isLast }) => `
    <tr>
      <td style="white-space:nowrap">
        <button type="button" ${isFirst ? 'disabled' : ''} onclick="moveChannel('${ch.id}', -1)">Up</button>
        <button type="button" ${isLast ? 'disabled' : ''} onclick="moveChannel('${ch.id}', 1)">Down</button>
      </td>
      <td>${ch.kind === 'forum' ? 'forum/' : ch.kind === 'voice' ? 'voice/' : '#'}${esc(ch.name)}</td>
      <td>${esc(ch.kind)}</td>
      <td class="muted">${esc(ch.topic)}</td>
      <td><button type="button" onclick="deleteChannel('${ch.id}')">Delete</button></td>
    </tr>`).join('');

  document.getElementById('members-body').innerHTML = members.map(m => {
    const devs = m.devices.map(d =>
      `<div>${esc(d.label)} <span class="muted">(${fmtTime(d.last_seen_at)})</span> ` +
      (d.revoked_at ? '<span class="err">[revoked]</span>' : `<button type="button" onclick="revokeDevice('${d.id}')">Revoke</button>`) +
      `</div>`
    ).join('');
    const stText = m.revoked_at ? '<span class="err">revoked</span>' : (m.online ? '<span class="ok">online</span>' : 'offline');
    const passBadge = m.member.kind === 'bot' ? '' : (m.has_passphrase ? ' <span class="ok">[passphrase]</span>' : ' <span class="muted">[no passphrase]</span>');
    return `<tr>
      <td>@${esc(m.member.handle)}${m.member.kind === 'bot' ? ' [bot]' : ''}${passBadge}</td>
      <td>${stText}</td>
      <td>${devs || '<span class="muted">none</span>'}</td>
      <td style="white-space:nowrap">${m.revoked_at ? '' : `
        <button type="button" onclick="createInvite('${m.member.id}', 'recovery:${esc(m.member.handle)}', 'Passphrase recovery link for @${esc(m.member.handle)} (single-use, 24h):')">Recovery Link</button>
        <button type="button" onclick="revokeMember('${m.member.id}')">Revoke</button>`}
      </td>
    </tr>`;
  }).join('');

  const now = Math.floor(Date.now() / 1000);
  document.getElementById('invites-body').innerHTML = invites.map(inv => {
    const exhausted = inv.max_uses != null && inv.use_count >= inv.max_uses;
    const expired = inv.expires_at != null && inv.expires_at < now;
    let status = '<span class="ok">active</span>';
    let active = true;
    if (inv.revoked_at) { status = '<span class="err">revoked</span>'; active = false; }
    else if (exhausted || (inv.redeemed_at && inv.max_uses == null && inv.target_member_id)) { status = 'used'; active = false; }
    else if (expired) { status = 'expired'; active = false; }
    const copyUrl = active && inv.code ? `${currentPublicUrl}/invite/${inv.code}` : '';
    const copyBtn = copyUrl ? `<button type="button" onclick="copyText('${esc(copyUrl)}', this)">Copy</button> ` : '';
    const action = active ? `${copyBtn}<button type="button" onclick="revokeInvite('${inv.id}')">Revoke</button>` : '';
    const kind = inv.invite_kind && inv.invite_kind !== 'join' ? inv.invite_kind : inv.kind;
    const usesText = `${inv.use_count || 0} / ${inv.max_uses == null ? '∞' : inv.max_uses}`;
    const expText = inv.expires_at == null ? 'Never' : fmtTime(inv.expires_at);
    return `<tr>
      <td>${esc(inv.label || '-')}</td>
      <td>${esc(kind)}</td>
      <td class="muted">${usesText}</td>
      <td>${status}</td>
      <td class="muted">${expText}</td>
      <td style="white-space:nowrap">${action}</td>
    </tr>`;
  }).join('');

  const visibleFeedback = showDoneFeedback ? feedback : feedback.filter(fb => !fb.done_at);
  document.getElementById('feedback-body').innerHTML = visibleFeedback.length
    ? visibleFeedback.map(fb => {
        const atts = (fb.attachments || []).map(a => {
          const url = '/admin/api/attachments/' + encodeURIComponent(a.id);
          if (a.mime && a.mime.startsWith('image/')) {
            return `<div style="margin-top:6px"><a href="${url}" target="_blank"><img src="${url}" alt="${esc(a.filename)}" style="max-width:320px;max-height:220px;border:1px solid #2b3442;display:block"></a></div>`;
          }
          return `<div style="margin-top:4px"><a href="${url}" target="_blank">${esc(a.filename)}</a> (${fmtBytes(a.size)})</div>`;
        }).join('');
        const isDone = !!fb.done_at;
        const rowStyle = isDone ? ' style="opacity:0.55"' : '';
        const statusCell = isDone
          ? `<span class="ok">done</span> <button type="button" onclick="setFeedbackDone('${fb.id}', false)">Reopen</button>`
          : `<button type="button" onclick="setFeedbackDone('${fb.id}', true)">Done</button>`;
        return `<tr${rowStyle}>
          <td class="muted">${fmtTime(fb.created_at)}</td>
          <td>@${esc(fb.handle)}</td>
          <td class="muted">${esc(fb.context || '-')}</td>
          <td style="white-space:pre-wrap">${esc(fb.body)}${atts}</td>
          <td style="white-space:nowrap">${statusCell}</td>
        </tr>`;
      }).join('')
    : '<tr><td colspan="5" class="muted">none</td></tr>';
}

refreshAll();
</script>
</body>
</html>
"##;
