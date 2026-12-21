use crate::{AppState, error_response};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
};
use std::sync::Arc;
use vibenet_proto::{
    AdminCreateChannelRequest, AdminCreateInviteRequest, AdminCreateInviteResponse, AdminStatus,
    ServerFrame,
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
        .route("/admin/api/channels/{id}", delete(delete_channel))
        .route("/admin/api/feedback", get(list_feedback))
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
    let ttl_secs = (req.ttl_hours.unwrap_or(24) as i64) * 3600;
    match state.store.create_invite(
        req.kind,
        &req.label,
        req.target_member_id.as_deref(),
        ttl_secs,
    ) {
        Ok(inv) => {
            let invite_url = format!(
                "{}/#invite={}",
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

const ADMIN_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Vibecord Admin</title>
<style>
  :root { color-scheme: dark; --bg:#12151b; --card:#191e27; --border:#273040; --fg:#e5ebf5; --muted:#8c9ab0; --accent:#4ea8de; --danger:#e06c75; --ok:#6cc68c; }
  * { box-sizing: border-box; }
  body { margin:0; font:14px/1.45 system-ui,-apple-system,sans-serif; background:var(--bg); color:var(--fg); padding:20px; max-width:1100px; margin:0 auto; }
  h1,h2 { margin:0 0 12px; font-weight:600; }
  h1 { font-size:20px; display:flex; align-items:center; justify-content:space-between; }
  h2 { font-size:15px; color:var(--accent); text-transform:uppercase; letter-spacing:.05em; }
  .grid { display:grid; grid-template-columns:repeat(auto-fit,minmax(320px,1fr)); gap:16px; margin-bottom:16px; }
  .card { background:var(--card); border:1px solid var(--border); border-radius:8px; padding:16px; }
  .stats { display:flex; flex-wrap:wrap; gap:16px; color:var(--muted); margin-bottom:16px; }
  .stats strong { color:var(--fg); }
  .row { display:flex; gap:8px; flex-wrap:wrap; margin-bottom:10px; align-items:center; }
  input, select, button { font:inherit; padding:7px 10px; border-radius:6px; border:1px solid var(--border); background:#101319; color:var(--fg); }
  input { flex:1; min-width:140px; }
  button { cursor:pointer; background:#1f2a3a; border-color:#2e3d54; }
  button:hover { background:#27364c; }
  button.primary { background:#1e5678; border-color:var(--accent); }
  button.danger { background:#3c1f24; border-color:#6e313b; color:#f4b4ba; }
  table { width:100%; border-collapse:collapse; font-size:13px; }
  th, td { text-align:left; padding:7px 6px; border-bottom:1px solid var(--border); vertical-align:top; }
  th { color:var(--muted); font-weight:500; }
  .badge { display:inline-block; padding:2px 6px; border-radius:4px; font-size:11px; font-weight:600; background:#232c3b; color:var(--muted); }
  .badge.ok { background:#183324; color:var(--ok); }
  .badge.bot { background:#2b2342; color:#b89cff; }
  .badge.danger { background:#3a1d22; color:var(--danger); }
  .result { background:#0f1722; border:1px solid #2b4c68; border-radius:6px; padding:10px; margin-top:8px; word-break:break-all; }
  code { font-family:ui-monospace,SFMono-Regular,monospace; font-size:12px; }
  .muted { color:var(--muted); font-size:12px; }
</style>
</head>
<body>
<h1>
  <span>Vibecord Admin Dashboard</span>
  <button onclick="refreshAll()">Refresh</button>
</h1>
<div class="stats" id="stats">Loading...</div>

<div class="grid">
  <section class="card">
    <h2>Create Invite</h2>
    <div class="row">
      <select id="inv-kind">
        <option value="user">User</option>
        <option value="bot">Bot</option>
      </select>
      <input id="inv-label" placeholder="Label (e.g. alex, weather-bot)">
      <input id="inv-ttl" type="number" value="24" min="1" max="720" style="max-width:90px" title="TTL hours">
      <button class="primary" onclick="createInvite()">Generate</button>
    </div>
    <div id="inv-output"></div>
  </section>

  <section class="card">
    <h2>Create Channel</h2>
    <div class="row">
      <select id="ch-kind">
        <option value="text">Text (#)</option>
        <option value="forum">Forum (threads)</option>
        <option value="voice">Voice / Livestream</option>
      </select>
      <input id="ch-name" placeholder="channel-name">
      <input id="ch-topic" placeholder="Topic (optional)">
      <button class="primary" onclick="createChannel()">Create</button>
    </div>
    <div id="ch-error" class="muted"></div>
  </section>
</div>

<section class="card" style="margin-bottom:16px">
  <h2>Channels</h2>
  <table>
    <thead><tr><th>Name</th><th>Kind</th><th>Topic</th><th></th></tr></thead>
    <tbody id="channels-body"></tbody>
  </table>
</section>

<section class="card" style="margin-bottom:16px">
  <h2>Members &amp; Devices</h2>
  <table>
    <thead><tr><th>Member</th><th>Status</th><th>Devices</th><th>Actions</th></tr></thead>
    <tbody id="members-body"></tbody>
  </table>
</section>

<section class="card" style="margin-bottom:16px">
  <h2>Invites</h2>
  <table>
    <thead><tr><th>Label</th><th>Kind</th><th>Status</th><th>Expires</th><th></th></tr></thead>
    <tbody id="invites-body"></tbody>
  </table>
</section>

<section class="card">
  <h2>Feedback Log</h2>
  <table>
    <thead><tr><th>Time</th><th>From</th><th>Context</th><th>Feedback</th></tr></thead>
    <tbody id="feedback-body"></tbody>
  </table>
</section>

<script>
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const fmtTime = ts => ts ? new Date(ts * 1000).toLocaleString() : '-';
const fmtBytes = b => b < 1024 ? b + ' B' : b < 1048576 ? (b/1024).toFixed(1) + ' KiB' : (b/1048576).toFixed(2) + ' MiB';

async function api(path, opts) {
  const r = await fetch(path, opts);
  if (!r.ok) {
    const t = await r.text();
    throw new Error(t || r.statusText);
  }
  return r.status === 204 ? null : r.json();
}

function showInviteBox(inv) {
  document.getElementById('inv-output').innerHTML = `
    <div class="result">
      <div><strong>Invite Link:</strong> <code id="copy-url">${esc(inv.invite_url)}</code>
        <button onclick="navigator.clipboard.writeText(${JSON.stringify(inv.invite_url)})">Copy Link</button>
      </div>
      <div style="margin-top:6px"><strong>Raw Code:</strong> <code>${esc(inv.code)}</code>
        <button onclick="navigator.clipboard.writeText(${JSON.stringify(inv.code)})">Copy Code</button>
      </div>
      <div class="muted" style="margin-top:4px">Single-use. Expires ${fmtTime(inv.expires_at)}.</div>
    </div>`;
}

async function createInvite(targetMemberId = null, labelOverride = null) {
  const kind = targetMemberId ? 'user' : document.getElementById('inv-kind').value;
  const label = labelOverride ?? document.getElementById('inv-label').value;
  const ttl_hours = targetMemberId ? 1 : (parseInt(document.getElementById('inv-ttl').value, 10) || 24);
  const inv = await api('/admin/api/invites', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ kind, label, target_member_id: targetMemberId, ttl_hours })
  });
  showInviteBox(inv);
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
  } catch (e) { errEl.textContent = e.message; }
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

async function refreshAll() {
  const [st, channels, members, invites, feedback] = await Promise.all([
    api('/admin/api/status'),
    api('/admin/api/channels'),
    api('/admin/api/members'),
    api('/admin/api/invites'),
    api('/admin/api/feedback')
  ]);
  document.title = (st.server_name || 'Vibecord') + ' Admin';
  document.querySelector('h1 span').textContent = (st.server_name || 'Vibecord') + ' Admin Dashboard';
  document.getElementById('stats').innerHTML = `
    <span>Server: <strong>${esc(st.server_name)}</strong></span>
    <span>Public URL: <strong>${esc(st.public_url)}</strong></span>
    <span>Online: <strong>${st.online_members}</strong> / ${st.total_members}</span>
    <span>Channels: <strong>${st.total_channels}</strong></span>
    <span>Threads: <strong>${st.total_threads}</strong></span>
    <span>Messages: <strong>${st.total_messages}</strong></span>
    <span>Blobs: <strong>${fmtBytes(st.blob_bytes)}</strong></span>`;

  document.getElementById('channels-body').innerHTML = channels.map(ch => `
    <tr>
      <td><strong>${ch.kind === 'forum' ? 'forum/' : ch.kind === 'voice' ? 'voice/' : '#'}${esc(ch.name)}</strong></td>
      <td><span class="badge">${esc(ch.kind)}</span></td>
      <td class="muted">${esc(ch.topic)}</td>
      <td><button class="danger" onclick="deleteChannel('${ch.id}')">Delete</button></td>
    </tr>`).join('');

  document.getElementById('members-body').innerHTML = members.map(m => {
    const devs = m.devices.map(d => `
      <div style="margin-bottom:4px">
        <code>${esc(d.label)}</code>
        <span class="muted">seen ${fmtTime(d.last_seen_at)}</span>
        ${d.revoked_at ? '<span class="badge danger">revoked</span>' : `<button class="danger" style="padding:2px 6px;font-size:11px" onclick="revokeDevice('${d.id}')">Revoke</button>`}
      </div>`).join('');
    return `<tr>
      <td><strong>${esc(m.member.handle)}</strong> ${m.member.kind === 'bot' ? '<span class="badge bot">BOT</span>' : ''}</td>
      <td>${m.revoked_at ? '<span class="badge danger">revoked</span>' : (m.online ? '<span class="badge ok">online</span>' : '<span class="badge">offline</span>')}</td>
      <td>${devs || '<span class="muted">none</span>'}</td>
      <td>${m.revoked_at ? '' : `
        <button onclick="createInvite('${m.member.id}', 'pair:${esc(m.member.handle)}')">Pair Device</button>
        <button class="danger" onclick="revokeMember('${m.member.id}')">Revoke</button>`}
      </td>
    </tr>`;
  }).join('');

  const now = Math.floor(Date.now() / 1000);
  document.getElementById('invites-body').innerHTML = invites.map(inv => {
    let status = '<span class="badge ok">pending</span>';
    let action = `<button class="danger" onclick="revokeInvite('${inv.id}')">Revoke</button>`;
    if (inv.revoked_at) { status = '<span class="badge danger">revoked</span>'; action = ''; }
    else if (inv.redeemed_at) { status = '<span class="badge">redeemed</span>'; action = ''; }
    else if (inv.expires_at < now) { status = '<span class="badge">expired</span>'; action = ''; }
    const kindBadge = inv.target_member_id ? '<span class="badge">pair</span>' : `<span class="badge ${inv.kind === 'bot' ? 'bot' : ''}">${esc(inv.kind)}</span>`;
    return `<tr>
      <td>${esc(inv.label || '(unlabeled)')}</td>
      <td>${kindBadge}</td>
      <td>${status}</td>
      <td class="muted">${fmtTime(inv.expires_at)}</td>
      <td>${action}</td>
    </tr>`;
  }).join('');

  document.getElementById('feedback-body').innerHTML = feedback.length
    ? feedback.map(fb => `<tr>
        <td class="muted">${fmtTime(fb.created_at)}</td>
        <td><strong>@${esc(fb.handle)}</strong></td>
        <td class="muted">${esc(fb.context || '-')}</td>
        <td style="white-space:pre-wrap">${esc(fb.body)}</td>
      </tr>`).join('')
    : '<tr><td colspan="4" class="muted">No feedback submitted yet.</td></tr>';
}

refreshAll();
</script>
</body>
</html>
"##;
