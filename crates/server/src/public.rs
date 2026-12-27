use crate::{AppState, db::StoreError, error_response};
use axum::{
    Json, Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Multipart, Path, Request, State,
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures_util::{SinkExt, StreamExt};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::fs;
use vibecord_proto::{
    ClientFrame, ErrorResponse, InspectInviteRequest, InspectInviteResponse, InviteKind,
    LoginRequest, Member, MemberKind, PROTOCOL_VERSION, PairDeviceRequest, PairDeviceResponse,
    RedeemInviteRequest, RedeemInviteResponse, ServerFrame, ServerInfo, SetPassphraseRequest,
    SubmitFeedbackRequest, UploadAttachmentResponse,
};

pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/api/info", get(server_info))
        .route("/api/feedback", post(submit_feedback))
        .route("/api/auth/login", post(login_with_passphrase))
        .route("/api/auth/passphrase", post(set_passphrase))
        .route("/api/invites/inspect", post(inspect_invite))
        .route("/api/invites/redeem", post(redeem_invite))
        .route("/api/devices", get(list_own_devices))
        .route("/api/devices/pair", post(pair_device))
        .route("/api/devices/{id}", delete(revoke_own_device))
        .route(
            "/api/attachments",
            post(upload_attachment)
                .layer(DefaultBodyLimit::max(vibecord_proto::MAX_ATTACHMENT_BYTES + 1024 * 1024)),
        )
        .route("/api/attachments/{id}", get(download_attachment))
        .layer(middleware::from_fn(api_cors));

    Router::new()
        .route("/ws", get(ws_upgrade))
        .merge(api)
        .route("/invite/{code}", get(serve_invite_page))
        .route("/releases", get(serve_releases_index))
        .route("/releases/", get(serve_releases_index))
        .route("/releases/{file}", get(serve_release_file))
        .route("/", get(serve_index))
        .route("/app.js", get(serve_app_js))
        .route("/webrtc.js", get(serve_webrtc_js))
        .route("/favicon.svg", get(serve_favicon_svg))
        .route("/pkg/{*file}", get(serve_pkg_file))
        .route("/fonts/{*file}", get(serve_font_file))
        .with_state(state)
}

async fn api_cors(req: Request, next: Next) -> Response {
    let mut resp = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h = resp.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Authorization, Content-Type, Range"),
    );
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Length, Content-Range, Accept-Ranges"),
    );
    resp
}

async fn server_info(State(state): State<Arc<AppState>>) -> Json<ServerInfo> {
    Json(ServerInfo {
        protocol_version: PROTOCOL_VERSION,
        server_version: Some(env!("CARGO_PKG_VERSION").into()),
        server_name: state.server_name.clone(),
        public_url: state.public_url.clone(),
        auth_modes: vec!["invite".into(), "passphrase".into()],
    })
}

async fn submit_feedback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SubmitFeedbackRequest>,
) -> Response {
    let member = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|tok| state.store.authenticate_token(tok).ok())
        .map(|(m, _)| m);
    match state
        .store
        .save_feedback(member.as_ref(), &req.body, req.context.as_deref(), &req.attachment_ids)
    {
        Ok(entry) => (StatusCode::CREATED, Json(entry)).into_response(),
        Err(err) => error_response(err),
    }
}

fn bearer_auth(state: &AppState, headers: &HeaderMap) -> Result<(Member, String), Response> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| {
            error_response(StoreError::Unauthorized(
                "missing_token",
                "missing Authorization: Bearer token".into(),
            ))
        })?;
    state.store.authenticate_token(raw).map_err(error_response)
}

async fn inspect_invite(
    State(state): State<Arc<AppState>>,
    Json(req): Json<InspectInviteRequest>,
) -> Response {
    match state.store.inspect_invite(&req.code) {
        Ok(info) => (
            StatusCode::OK,
            Json(InspectInviteResponse {
                server_name: state.server_name.clone(),
                is_pair: matches!(info.kind, InviteKind::Pair | InviteKind::Recovery),
                kind: info.kind,
                member_handle: info.member_handle,
                expires_at: info.expires_at,
                uses_remaining: info.uses_remaining,
            }),
        )
            .into_response(),
        Err(err) => error_response(err),
    }
}

async fn redeem_invite(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RedeemInviteRequest>,
) -> Response {
    match state.store.redeem_invite(
        &req.code,
        req.handle.as_deref(),
        req.passphrase.as_deref(),
        &req.device_label,
    ) {
        Ok(res) => {
            let mut voice_changed = false;
            for did in &res.revoked_device_ids {
                if state.hub.disconnect_device(did) {
                    voice_changed = true;
                }
            }
            if voice_changed {
                state.hub.broadcast(ServerFrame::VoiceUpdated {
                    participants: state.hub.voice_participants(),
                });
            }
            if res.created_member {
                state.hub.broadcast(ServerFrame::MemberJoined {
                    member: res.member.clone(),
                });
            }
            (
                StatusCode::OK,
                Json(RedeemInviteResponse {
                    member: res.member,
                    device_id: res.device_id,
                    access_token: res.access_token,
                }),
            )
                .into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn login_with_passphrase(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LoginRequest>,
) -> Response {
    let key = req.handle.trim().trim_start_matches('@').to_ascii_lowercase();
    let now = chrono::Utc::now().timestamp();
    {
        let mut map = state.login_failures.lock().unwrap();
        let entries = map.entry(key.clone()).or_default();
        entries.retain(|&ts| now - ts < 300);
        if entries.len() >= 10 {
            return error_response(StoreError::TooManyRequests(
                "rate_limited",
                "too many failed login attempts — try again in a few minutes".into(),
            ));
        }
    }
    match state
        .store
        .login_with_passphrase(&req.handle, &req.passphrase, &req.device_label)
    {
        Ok(res) => {
            state.login_failures.lock().unwrap().remove(&key);
            (
                StatusCode::OK,
                Json(RedeemInviteResponse {
                    member: res.member,
                    device_id: res.device_id,
                    access_token: res.access_token,
                }),
            )
                .into_response()
        }
        Err(err) => {
            if matches!(err, StoreError::Unauthorized(_, _)) {
                state
                    .login_failures
                    .lock()
                    .unwrap()
                    .entry(key)
                    .or_default()
                    .push(now);
            }
            error_response(err)
        }
    }
}

async fn set_passphrase(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetPassphraseRequest>,
) -> Response {
    let (member, device_id) = match bearer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state.store.set_passphrase(
        &member.id,
        &device_id,
        req.current_passphrase.as_deref(),
        &req.new_passphrase,
        req.revoke_other_devices,
    ) {
        Ok(revoked_ids) => {
            let mut voice_changed = false;
            for did in &revoked_ids {
                if state.hub.disconnect_device(did) {
                    voice_changed = true;
                }
            }
            if voice_changed {
                state.hub.broadcast(ServerFrame::VoiceUpdated {
                    participants: state.hub.voice_participants(),
                });
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn list_own_devices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let (member, device_id) = match bearer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state.store.list_member_devices(&member.id, &device_id) {
        Ok(devices) => (StatusCode::OK, Json(devices)).into_response(),
        Err(err) => error_response(err),
    }
}

async fn revoke_own_device(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
) -> Response {
    let (member, _device_id) = match bearer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state.store.revoke_own_device(&member.id, &target_id) {
        Ok(()) => {
            if state.hub.disconnect_device(&target_id) {
                state.hub.broadcast(ServerFrame::VoiceUpdated {
                    participants: state.hub.voice_participants(),
                });
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn pair_device(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PairDeviceRequest>,
) -> Response {
    let (member, _device_id) = match bearer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let label = if req.label.trim().is_empty() {
        format!("pair:{}", member.handle)
    } else {
        req.label
    };
    match state.store.create_invite(
        MemberKind::User,
        InviteKind::Pair,
        &label,
        Some(&member.id),
        Some(1),
        Some(600),
    ) {
        Ok(inv) => {
            let invite_url = format!("{}/invite/{}", state.public_url.trim_end_matches('/'), inv.code);
            (
                StatusCode::OK,
                Json(PairDeviceResponse {
                    code: inv.code,
                    invite_url,
                    expires_at: inv.expires_at.unwrap_or(0),
                }),
            )
                .into_response()
        }
        Err(err) => error_response(err),
    }
}

async fn upload_attachment(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let (member, _device_id) = match bearer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    while let Ok(Some(field)) = multipart.next_field().await {
        let filename = field
            .file_name()
            .map(str::to_owned)
            .unwrap_or_else(|| "upload.bin".into());
        let mime = field
            .content_type()
            .map(str::to_owned)
            .unwrap_or_else(|| "application/octet-stream".into());
        let bytes = match field.bytes().await {
            Ok(b) => b,
            Err(err) => {
                return error_response(StoreError::BadRequest(
                    "invalid_multipart",
                    err.to_string(),
                ));
            }
        };
        return match state
            .store
            .save_attachment(&member.id, &filename, &mime, &bytes)
        {
            Ok(attachment) => (
                StatusCode::OK,
                Json(UploadAttachmentResponse { attachment }),
            )
                .into_response(),
            Err(err) => error_response(err),
        };
    }

    error_response(StoreError::BadRequest(
        "missing_file",
        "multipart form requires a file field".into(),
    ))
}

async fn download_attachment(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = bearer_auth(&state, &headers) {
        return resp;
    }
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
    let total_len = bytes.len();
    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some(spec) = range_hdr.strip_prefix("bytes=")
        && let Some((s_str, e_str)) = spec.split_once('-')
        && total_len > 0
    {
        let start = if s_str.is_empty() {
            let suffix = e_str.parse::<usize>().unwrap_or(0);
            total_len.saturating_sub(suffix)
        } else {
            s_str.parse::<usize>().unwrap_or(total_len)
        };
        let end = if s_str.is_empty() || e_str.is_empty() {
            total_len - 1
        } else {
            e_str.parse::<usize>().unwrap_or(total_len - 1).min(total_len - 1)
        };
        if start <= end && start < total_len {
            let slice = bytes[start..=end].to_vec();
            return Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_TYPE, stored.meta.mime)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total_len}"),
                )
                .header(header::CONTENT_LENGTH, slice.len())
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("inline; filename=\"{safe_name}\""),
                )
                .header("X-Content-Type-Options", "nosniff")
                .body(Body::from(slice))
                .unwrap();
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, stored.meta.mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total_len)
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename=\"{safe_name}\""),
        )
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from(bytes))
        .unwrap()
}

async fn ws_upgrade(State(state): State<Arc<AppState>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(2 * 1024 * 1024 + 4096)
        .on_upgrade(move |socket| handle_ws(state, socket))
}

async fn handle_ws(state: Arc<AppState>, socket: WebSocket) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let first_msg = tokio::time::timeout(Duration::from_secs(10), ws_rx.next()).await;
    let token = match first_msg {
        Ok(Some(Ok(WsMessage::Text(text)))) => match serde_json::from_str::<ClientFrame>(&text) {
            Ok(ClientFrame::Auth { token }) => token,
            _ => {
                let _ = send_ws_frame(
                    &mut ws_tx,
                    &ServerFrame::Error {
                        code: "auth_required".into(),
                        message: "first frame must be auth".into(),
                    },
                )
                .await;
                return;
            }
        },
        _ => return,
    };

    let (member, device_id) = match state.store.authenticate_token(&token) {
        Ok(v) => v,
        Err(err) => {
            let (code, message) = error_code_msg(err);
            let _ = send_ws_frame(&mut ws_tx, &ServerFrame::Error { code, message }).await;
            return;
        }
    };

    let (session_id, mut out_rx, became_online) =
        state.hub.register(member.id.clone(), device_id.clone());
    log::info!(
        "[ws] connected @{} dev={} sid={session_id}",
        member.handle,
        &device_id[..device_id.len().min(8)]
    );

    let channels = state.store.list_channels().unwrap_or_default();
    let members = state.store.list_active_members().unwrap_or_default();
    let online_member_ids = state.hub.online_member_ids();
    let voice_participants = state.hub.voice_participants();
    let recent_threads = state.store.list_recent_threads(20).unwrap_or_default();
    let pinned_thread_ids = state
        .store
        .list_pinned_thread_ids(&member.id)
        .unwrap_or_default();
    let custom_emojis = state.store.list_custom_emojis().unwrap_or_default();
    let read_states = state.store.list_read_states(&member.id).unwrap_or_default();

    if send_ws_frame(
        &mut ws_tx,
        &ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            server_name: state.server_name.clone(),
            member: member.clone(),
            device_id: device_id.clone(),
            channels,
            members,
            online_member_ids,
            voice_participants,
            ice_servers: state.ice_servers.clone(),
            recent_threads,
            pinned_thread_ids,
            custom_emojis,
            read_states,
            has_passphrase: state.store.has_passphrase(&member.id).unwrap_or(false),
        },
    )
    .await
    .is_err()
    {
        if let Some((mid, went_offline, left_voice)) = state.hub.unregister(session_id) {
            if went_offline {
                state.hub.broadcast(ServerFrame::Presence {
                    member_id: mid,
                    online: false,
                });
            }
            if left_voice {
                state.hub.broadcast(ServerFrame::VoiceUpdated {
                    participants: state.hub.voice_participants(),
                });
            }
        }
        return;
    }

    if became_online {
        state.hub.broadcast_except(
            session_id,
            ServerFrame::Presence {
                member_id: member.id.clone(),
                online: true,
            },
        );
    }

    let send_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if send_ws_frame(&mut ws_tx, &frame).await.is_err() {
                break;
            }
        }
        let _ = ws_tx.close().await;
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            WsMessage::Text(text) => {
                let frame = match serde_json::from_str::<ClientFrame>(&text) {
                    Ok(f) => f,
                    Err(err) => {
                        state.hub.send_to(
                            session_id,
                            ServerFrame::Error {
                                code: "bad_frame".into(),
                                message: err.to_string(),
                            },
                        );
                        continue;
                    }
                };
                match frame {
                    ClientFrame::Auth { .. } => {}
                    ClientFrame::Ping => {
                        state.hub.send_to(session_id, ServerFrame::Pong);
                    }
                    ClientFrame::Subscribe {
                        channel_id,
                        thread_id,
                        before_seq,
                        after_seq,
                        limit,
                    } => {
                        match state.store.list_messages(
                            &channel_id,
                            thread_id.as_deref(),
                            before_seq,
                            after_seq,
                            limit.unwrap_or(50),
                        ) {
                            Ok((messages, has_more)) => {
                                let pinned_messages = state
                                    .store
                                    .list_pinned_messages(&channel_id, thread_id.as_deref())
                                    .unwrap_or_default();
                                state.hub.send_to(
                                    session_id,
                                    ServerFrame::History {
                                        channel_id,
                                        thread_id,
                                        messages,
                                        has_more,
                                        pinned_messages,
                                    },
                                );
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::MarkRead { channel_id, seq } => {
                        match state.store.mark_read(&member.id, &channel_id, seq) {
                            Ok(stored) => {
                                state.hub.send_to_member(
                                    &member.id,
                                    ServerFrame::ReadStateUpdated {
                                        channel_id,
                                        seq: stored,
                                    },
                                );
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::ListThreads { channel_id } => {
                        match state.store.list_threads(&channel_id) {
                            Ok(threads) => {
                                state.hub.send_to(
                                    session_id,
                                    ServerFrame::Threads {
                                        channel_id,
                                        threads,
                                    },
                                );
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::CreateThread {
                        channel_id,
                        title,
                        body,
                        attachment_ids,
                        thumbnail_attachment_id,
                        client_nonce,
                    } => {
                        match state.store.create_thread(
                            &channel_id,
                            &member.id,
                            &title,
                            &body,
                            &attachment_ids,
                            thumbnail_attachment_id.as_deref(),
                        ) {
                            Ok((thread, first_message)) => {
                                state.hub.broadcast(ServerFrame::ThreadCreated {
                                    thread,
                                    first_message,
                                    client_nonce,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::SendMessage {
                        channel_id,
                        thread_id,
                        reply_to,
                        body,
                        attachment_ids,
                        client_nonce,
                    } => {
                        match state.store.create_message(
                            &channel_id,
                            thread_id.as_deref(),
                            reply_to.as_deref(),
                            &member.id,
                            &body,
                            &attachment_ids,
                        ) {
                            Ok(message) => {
                                state.hub.broadcast(ServerFrame::MessageCreated {
                                    message,
                                    client_nonce,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::EditMessage { message_id, body } => {
                        match state.store.edit_message(&message_id, &member.id, &body) {
                            Ok(message) => {
                                state.hub.broadcast(ServerFrame::MessageUpdated { message });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::DeleteMessage { message_id } => {
                        match state.store.delete_message(&message_id, &member.id) {
                            Ok((channel_id, thread_id)) => {
                                state.hub.broadcast(ServerFrame::MessageDeleted {
                                    channel_id,
                                    thread_id,
                                    message_id,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::ToggleReaction { message_id, emoji } => {
                        match state.store.toggle_reaction(&message_id, &member.id, &emoji) {
                            Ok((channel_id, thread_id, reactions)) => {
                                state.hub.broadcast(ServerFrame::ReactionUpdated {
                                    channel_id,
                                    thread_id,
                                    message_id,
                                    reactions,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::Typing {
                        channel_id,
                        thread_id,
                    } => {
                        state.hub.broadcast_except(
                            session_id,
                            ServerFrame::Typing {
                                channel_id,
                                thread_id,
                                member_id: member.id.clone(),
                            },
                        );
                    }
                    ClientFrame::VoiceJoin { channel_id } => {
                        match state.store.is_voice_channel(&channel_id) {
                            Ok(true) => {
                                log::info!(
                                    "[voice] join @{} dev={} ch={channel_id}",
                                    member.handle,
                                    &device_id[..device_id.len().min(8)]
                                );
                                let participants = state.hub.voice_join(session_id, channel_id);
                                state
                                    .hub
                                    .broadcast(ServerFrame::VoiceUpdated { participants });
                            }
                            Ok(false) => {
                                state.hub.send_to(
                                    session_id,
                                    ServerFrame::Error {
                                        code: "not_a_voice_channel".into(),
                                        message: "channel is not a voice channel".into(),
                                    },
                                );
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::VoiceLeave => {
                        log::info!(
                            "[voice] leave @{} dev={}",
                            member.handle,
                            &device_id[..device_id.len().min(8)]
                        );
                        let participants = state.hub.voice_leave(session_id);
                        state
                            .hub
                            .broadcast(ServerFrame::VoiceUpdated { participants });
                    }
                    ClientFrame::VoiceState {
                        muted,
                        deafened,
                        streaming,
                    } => {
                        let participants =
                            state.hub.voice_state(session_id, muted, deafened, streaming);
                        state
                            .hub
                            .broadcast(ServerFrame::VoiceUpdated { participants });
                    }
                    ClientFrame::RtcSignal {
                        to_device_id,
                        payload,
                    } => {
                        state.hub.send_to_device(
                            &to_device_id,
                            ServerFrame::RtcSignal {
                                from_device_id: device_id.clone(),
                                from_member_id: member.id.clone(),
                                payload,
                            },
                        );
                    }
                    ClientFrame::UpdateHandle { handle } => {
                        match state.store.update_member_handle(&member.id, &handle) {
                            Ok(updated) => {
                                state.hub.broadcast(ServerFrame::MemberUpdated {
                                    member: updated,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::UpdateAvatar { attachment_id } => {
                        match state
                            .store
                            .update_member_avatar(&member.id, attachment_id.as_deref())
                        {
                            Ok(updated) => {
                                state.hub.broadcast(ServerFrame::MemberUpdated {
                                    member: updated,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::UpdateBio { bio } => {
                        match state.store.update_member_bio(&member.id, &bio) {
                            Ok(updated) => {
                                state.hub.broadcast(ServerFrame::MemberUpdated {
                                    member: updated,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::TogglePinMessage { message_id } => {
                        match state.store.toggle_pin_message(&message_id) {
                            Ok(message) => {
                                state.hub.broadcast(ServerFrame::MessageUpdated { message });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::SetThreadPinned { thread_id, pinned } => {
                        match state
                            .store
                            .set_thread_pinned(&member.id, &thread_id, pinned)
                        {
                            Ok(thread_ids) => {
                                state.hub.send_to_member(
                                    &member.id,
                                    ServerFrame::PinnedThreadsUpdated { thread_ids },
                                );
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::UpdateThreadThumbnail {
                        thread_id,
                        thumbnail_attachment_id,
                    } => {
                        match state.store.update_thread_thumbnail(
                            &thread_id,
                            &member.id,
                            thumbnail_attachment_id.as_deref(),
                        ) {
                            Ok(thread) => {
                                state.hub.broadcast(ServerFrame::ThreadUpdated { thread });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                    ClientFrame::CreateEmoji {
                        name,
                        attachment_id,
                    } => match state
                        .store
                        .create_custom_emoji(&member.id, &name, &attachment_id)
                    {
                        Ok(emoji) => {
                            state.hub.broadcast(ServerFrame::EmojiCreated { emoji });
                        }
                        Err(err) => {
                            let (code, message) = error_code_msg(err);
                            state
                                .hub
                                .send_to(session_id, ServerFrame::Error { code, message });
                        }
                    },
                    ClientFrame::UpdateEmoji {
                        emoji_id,
                        name,
                        attachment_id,
                    } => match state.store.update_custom_emoji(
                        &emoji_id,
                        &member.id,
                        &name,
                        &attachment_id,
                    ) {
                        Ok(emoji) => {
                            state.hub.broadcast(ServerFrame::EmojiUpdated { emoji });
                        }
                        Err(err) => {
                            let (code, message) = error_code_msg(err);
                            state
                                .hub
                                .send_to(session_id, ServerFrame::Error { code, message });
                        }
                    },
                    ClientFrame::DeleteEmoji { emoji_id } => {
                        match state.store.delete_custom_emoji(&emoji_id, &member.id) {
                            Ok(()) => {
                                state.hub.broadcast(ServerFrame::EmojiDeleted { emoji_id });
                            }
                            Err(err) => {
                                let (code, message) = error_code_msg(err);
                                state
                                    .hub
                                    .send_to(session_id, ServerFrame::Error { code, message });
                            }
                        }
                    }
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }

    if let Some((mid, went_offline, left_voice)) = state.hub.unregister(session_id) {
        log::info!(
            "[ws] disconnected @{} dev={} sid={session_id} left_voice={left_voice}",
            member.handle,
            &device_id[..device_id.len().min(8)]
        );
        if went_offline {
            state.hub.broadcast(ServerFrame::Presence {
                member_id: mid,
                online: false,
            });
        }
        if left_voice {
            state.hub.broadcast(ServerFrame::VoiceUpdated {
                participants: state.hub.voice_participants(),
            });
        }
    }
    send_task.abort();
}

async fn send_ws_frame(
    tx: &mut futures_util::stream::SplitSink<WebSocket, WsMessage>,
    frame: &ServerFrame,
) -> Result<(), axum::Error> {
    let text = serde_json::to_string(frame).unwrap_or_default();
    tx.send(WsMessage::Text(text.into())).await
}

fn error_code_msg(err: StoreError) -> (String, String) {
    match err {
        StoreError::BadRequest(c, m)
        | StoreError::Unauthorized(c, m)
        | StoreError::Forbidden(c, m)
        | StoreError::NotFound(c, m)
        | StoreError::Conflict(c, m)
        | StoreError::TooManyRequests(c, m) => (c.into(), m),
        StoreError::Internal(m) => ("internal_error".into(), m),
    }
}

async fn serve_index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_static_file(
        state.web_dir.join("index.html"),
        "text/html; charset=utf-8",
        "no-cache",
        &headers,
    )
    .await
}

async fn serve_app_js(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_static_file(
        state.web_dir.join("app.js"),
        "text/javascript; charset=utf-8",
        "no-cache",
        &headers,
    )
    .await
}

async fn serve_webrtc_js(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_static_file(
        state.web_dir.join("webrtc.js"),
        "text/javascript; charset=utf-8",
        "no-cache",
        &headers,
    )
    .await
}

async fn serve_favicon_svg(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_static_file(
        state.web_dir.join("favicon.svg"),
        "image/svg+xml",
        "public, max-age=3600",
        &headers,
    )
    .await
}

async fn serve_pkg_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    let Some(rel) = safe_rel_path(&file) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (mime, cache) = match rel.extension().and_then(|e| e.to_str()) {
        Some("wasm") => ("application/wasm", "public, max-age=31536000, immutable"),
        Some("json") => ("application/json", "no-cache"),
        Some("js") => ("text/javascript; charset=utf-8", "no-cache"),
        Some("css") => ("text/css; charset=utf-8", "no-cache"),
        _ => ("application/octet-stream", "public, max-age=3600"),
    };
    serve_static_file(state.web_dir.join("pkg").join(rel), mime, cache, &headers).await
}

async fn serve_font_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    let Some(rel) = safe_rel_path(&file) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    serve_static_file(
        state.fonts_dir.join(rel),
        "font/ttf",
        "public, max-age=31536000, immutable",
        &headers,
    )
    .await
}

async fn serve_invite_page(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
) -> Response {
    let base_url = state.public_url.trim_end_matches('/');
    let clean_code: String = code
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let target = format!("{base_url}/#invite={clean_code}");
    let esc_name = html_escape(&state.server_name);
    let esc_target = html_escape(&target);
    let js_target = serde_json::to_string(&target).unwrap_or_else(|_| "\"/\"".into());
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Join {esc_name} on Vibecord</title>
<meta property="og:title" content="Join {esc_name} on Vibecord">
<meta property="og:description" content="Open this invite in Vibecord to join {esc_name}.">
<meta http-equiv="refresh" content="0;url={esc_target}">
<style>
  :root {{ color-scheme: dark; }}
  body {{ margin:32px; background:#11151c; color:#d8e2f0; font:14px/1.6 system-ui,-apple-system,sans-serif; }}
  a {{ color:#67d4ff; }}
</style>
</head>
<body>
<p>Opening invite for <strong>{esc_name}</strong>…</p>
<p><a href="{esc_target}">Continue to Vibecord</a></p>
<script>location.replace({js_target});</script>
</body>
</html>"#
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from(html))
        .unwrap()
}

async fn serve_releases_index(State(state): State<Arc<AppState>>) -> Response {
    let mut files: Vec<(String, u64)> = Vec::new();
    if let Ok(mut rd) = fs::read_dir(&state.releases_dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            if let Ok(meta) = entry.metadata().await {
                if meta.is_file() {
                    if let Some(name) = entry.file_name().to_str() {
                        if !name.starts_with('.') && !name.ends_with(".gz") {
                            files.push((name.to_owned(), meta.len()));
                        }
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let version_tag = fs::read_to_string(state.releases_dir.join("latest.json"))
        .await
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("version").and_then(|s| s.as_str()).map(str::to_owned));
    let heading = match &version_tag {
        Some(v) => format!("Vibecord Releases — v{}", html_escape(v)),
        None => "Vibecord Releases".to_owned(),
    };

    let base_url = html_escape(state.public_url.trim_end_matches('/'));
    let rows = if files.is_empty() {
        "<li>none</li>".to_owned()
    } else {
        files
            .into_iter()
            .map(|(fname, size)| {
                let esc = html_escape(&fname);
                let sz = if size < 1024 {
                    format!("{size} B")
                } else if size < 1024 * 1024 {
                    format!("{:.1} KB", size as f64 / 1024.0)
                } else {
                    format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
                };
                format!("<li><a href=\"{base_url}/releases/{esc}\">{esc}</a> ({sz})</li>")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{heading}</title>
<style>
  :root {{ color-scheme: dark; }}
  body {{ margin:24px; background:#11151c; color:#d8e2f0; font:14px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace; }}
  a {{ color:#67d4ff; }}
  ul {{ padding-left:20px; }}
</style>
</head>
<body>
<h1>{heading}</h1>
<p><a href="{base_url}/">web client</a> | <a href="https://github.com/xpjb/vibecord">github</a> | server v{server_ver} | protocol v{proto}</p>
<ul>
{rows}
</ul>
</body>
</html>"#,
        server_ver = env!("CARGO_PKG_VERSION"),
        proto = PROTOCOL_VERSION,
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from(html))
        .unwrap()
}

async fn serve_release_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    let Some(rel) = safe_rel_path(&file) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if rel.components().count() != 1 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = state.releases_dir.join(&rel);
    if file == "latest.json" {
        return match fs::read(&path).await {
            Ok(bytes) => {
                let mut h: u64 = 0xcbf29ce484222325;
                for &b in &bytes {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
                let etag = format!("\"{h:016x}\"");
                let not_modified = headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| {
                        v.split(',')
                            .any(|tag| tag.trim().trim_start_matches("W/") == etag)
                    });
                if not_modified {
                    return Response::builder()
                        .status(StatusCode::NOT_MODIFIED)
                        .header(header::ETAG, &etag)
                        .header(header::CACHE_CONTROL, "no-cache")
                        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                        .body(Body::empty())
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .header(header::ETAG, &etag)
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .header("X-Content-Type-Options", "nosniff")
                    .body(Body::from(bytes))
                    .unwrap()
            }
            Err(_) => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if file == "SHA256SUMS.txt" {
        return match fs::read(&path).await {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .header("X-Content-Type-Options", "nosniff")
                .body(Body::from(bytes))
                .unwrap(),
            Err(_) => StatusCode::NOT_FOUND.into_response(),
        };
    }
    let accepts_gzip = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|enc| enc.trim().starts_with("gzip")));
    let safe_name = file.replace(['"', '\\', '\r', '\n', '/'], "_");
    if accepts_gzip && !file.ends_with(".gz") && !file.ends_with(".apk") {
        let gz_path = state.releases_dir.join(format!("{file}.gz"));
        if let Ok(bytes) = fs::read(&gz_path).await {
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(header::CONTENT_ENCODING, "gzip")
                .header(header::VARY, "Accept-Encoding")
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{safe_name}\""),
                )
                .header("X-Content-Type-Options", "nosniff")
                .body(Body::from(bytes))
                .unwrap();
        }
    }
    match fs::read(&path).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::VARY, "Accept-Encoding")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{safe_name}\""),
            )
            .header("X-Content-Type-Options", "nosniff")
            .body(Body::from(bytes))
            .unwrap(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn safe_rel_path(raw: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in std::path::Path::new(raw).components() {
        match comp {
            std::path::Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

async fn serve_static_file(
    path: PathBuf,
    content_type: &'static str,
    cache_control: &'static str,
    headers: &HeaderMap,
) -> Response {
    match fs::read(&path).await {
        Ok(bytes) => {
            let etag = format!("\"{}\"", blake3::hash(&bytes).to_hex());
            if headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == etag)
            {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(header::ETAG, etag)
                    .header(header::CACHE_CONTROL, cache_control)
                    .body(Body::empty())
                    .unwrap();
            }
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
                .header(header::ETAG, etag)
                .header(header::CACHE_CONTROL, cache_control)
                .header("X-Content-Type-Options", "nosniff")
                .body(Body::from(bytes))
                .unwrap()
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                code: "not_found".into(),
                message: format!("asset not found: {}", path.display()),
            }),
        )
            .into_response(),
    }
}
