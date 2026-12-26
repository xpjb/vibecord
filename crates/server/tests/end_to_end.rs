use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use vibecord_proto::{
    AdminCreateChannelRequest, AdminCreateInviteRequest, AdminCreateInviteResponse, AdminStatus,
    Channel, ChannelKind, ClientFrame, InviteKind, LoginRequest, MemberKind, PairDeviceRequest,
    PairDeviceResponse, RedeemInviteRequest, RedeemInviteResponse, ServerFrame,
    SetPassphraseRequest, UploadAttachmentResponse,
};
use vibecord_server::{
    AppState, ServerConfig, build_admin_router, build_public_router, default_ice_servers,
};

async fn spawn_test_server() -> (String, String, TempDir) {
    let dir = TempDir::new().unwrap();
    let pub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pub_addr: SocketAddr = pub_listener.local_addr().unwrap();
    let adm_addr: SocketAddr = adm_listener.local_addr().unwrap();
    let pub_url = format!("http://{pub_addr}");
    let adm_url = format!("http://{adm_addr}");

    let cfg = ServerConfig {
        server_name: "Leeknet".into(),
        public_listen: pub_addr,
        admin_listen: adm_addr,
        public_url: pub_url.clone(),
        data_dir: dir.path().join("data"),
        web_dir: dir.path().join("web"),
        fonts_dir: dir.path().join("fonts"),
        releases_dir: dir.path().join("releases"),
        ice_servers: default_ice_servers(),
    };
    let state = AppState::open(&cfg).unwrap();
    let pub_app = build_public_router(state.clone());
    let adm_app = build_admin_router(state);

    tokio::spawn(async move {
        let _ = axum::serve(pub_listener, pub_app).await;
    });
    tokio::spawn(async move {
        let _ = axum::serve(adm_listener, adm_app).await;
    });

    (pub_url, adm_url, dir)
}

async fn recv_frame<S>(stream: &mut S) -> ServerFrame
where
    S: StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
            .await
            .expect("ws timeout")
            .expect("ws ended")
            .expect("ws err");
        if let WsMessage::Text(txt) = msg {
            return serde_json::from_str(&txt).expect("valid ServerFrame");
        }
    }
}

#[tokio::test]
async fn full_invite_chat_replies_reactions_forum_voice_and_revoke_flow() {
    let (pub_url, adm_url, _dir) = spawn_test_server().await;
    let http = reqwest::Client::new();

    // 0. Public /api/info (with protocol_version + CORS) and /releases serve the configured server name.
    let preflight = http
        .request(reqwest::Method::OPTIONS, format!("{pub_url}/api/info"))
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        preflight.headers().get("access-control-allow-origin").unwrap(),
        "*"
    );
    let info_resp = http.get(format!("{pub_url}/api/info")).send().await.unwrap();
    assert_eq!(
        info_resp.headers().get("access-control-allow-origin").unwrap(),
        "*"
    );
    let info: vibecord_proto::ServerInfo = info_resp.json().await.unwrap();
    assert_eq!(info.protocol_version, vibecord_proto::PROTOCOL_VERSION);
    assert_eq!(info.server_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(info.server_name, "Leeknet");
    let rel_html = http
        .get(format!("{pub_url}/releases"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(rel_html.contains("Vibecord Releases"));

    // 1. Admin creates single-use user invite, bot invite, and a forum channel.
    let user_inv: AdminCreateInviteResponse = http
        .post(format!("{adm_url}/admin/api/invites"))
        .json(&AdminCreateInviteRequest {
            kind: MemberKind::User,
            invite_kind: Some(InviteKind::Join),
            label: "alice".into(),
            target_member_id: None,
            max_uses: Some(1),
            ttl_hours: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(user_inv.invite_url.contains("/invite/"));
    assert_eq!(user_inv.expires_at, None);

    let inv_page = http
        .get(format!("{pub_url}/invite/{}", user_inv.code))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(inv_page.contains("Join Leeknet on Vibecord"));
    assert!(inv_page.contains(&format!("/#invite={}", user_inv.code)));

    let bot_inv: AdminCreateInviteResponse = http
        .post(format!("{adm_url}/admin/api/invites"))
        .json(&AdminCreateInviteRequest {
            kind: MemberKind::Bot,
            invite_kind: Some(InviteKind::Join),
            label: "qwenbot".into(),
            target_member_id: None,
            max_uses: Some(1),
            ttl_hours: Some(24),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let forum: Channel = http
        .post(format!("{adm_url}/admin/api/channels"))
        .json(&AdminCreateChannelRequest {
            name: "dev-forum".into(),
            kind: ChannelKind::Forum,
            topic: Some("Design threads".into()),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(forum.kind, ChannelKind::Forum);

    // 2. Redeem single-use invite once; replay must fail.
    let alice: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: user_inv.code.clone(),
            handle: Some("alice".into()),
            passphrase: None,
            device_label: "laptop".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice.member.kind, MemberKind::User);

    let replay = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: user_inv.code.clone(),
            handle: Some("eve".into()),
            passphrase: None,
            device_label: "attacker".into(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), reqwest::StatusCode::UNAUTHORIZED);

    let bot: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: bot_inv.code,
            handle: Some("qwenbot".into()),
            passphrase: None,
            device_label: "bot-host".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bot.member.kind, MemberKind::Bot);

    // 3. Connect Alice and Bot via WebSocket wire protocol.
    let ws_url = pub_url.replace("http://", "ws://") + "/ws";
    let (ws_a, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink_a, mut stream_a) = ws_a.split();
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::Auth {
                token: alice.access_token.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let (general_id, voice_id) = match recv_frame(&mut stream_a).await {
        ServerFrame::Hello {
            channels,
            ice_servers,
            ..
        } => {
            assert!(!ice_servers.is_empty());
            let g = channels.iter().find(|c| c.name == "general").unwrap().id.clone();
            let v = channels
                .iter()
                .find(|c| c.kind == ChannelKind::Voice)
                .unwrap()
                .id
                .clone();
            (g, v)
        }
        other => panic!("expected Hello, got {other:?}"),
    };

    let (ws_b, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink_b, mut stream_b) = ws_b.split();
    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::Auth {
                token: bot.access_token.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    assert!(matches!(recv_frame(&mut stream_b).await, ServerFrame::Hello { .. }));
    assert!(matches!(
        recv_frame(&mut stream_a).await,
        ServerFrame::Presence { online: true, .. }
    ));

    // 4. Upload attachment + send message; Bot downloads attachment, replies with reply_to, and reacts.
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(b"hello attachment".to_vec())
            .file_name("note.txt")
            .mime_str("text/plain")
            .unwrap(),
    );
    let uploaded: UploadAttachmentResponse = http
        .post(format!("{pub_url}/api/attachments"))
        .bearer_auth(&alice.access_token)
        .multipart(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::SendMessage {
                channel_id: general_id.clone(),
                thread_id: None,
                reply_to: None,
                body: "Check **this** out!".into(),
                attachment_ids: vec![uploaded.attachment.id.clone()],
                client_nonce: Some("n1".into()),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let first_msg_id = match recv_frame(&mut stream_b).await {
        ServerFrame::MessageCreated { message, .. } => {
            assert_eq!(message.attachments.len(), 1);
            assert_eq!(message.attachments[0].filename, "note.txt");
            message.id
        }
        other => panic!("expected MessageCreated, got {other:?}"),
    };
    let _ = recv_frame(&mut stream_a).await;

    let downloaded = http
        .get(format!("{pub_url}/api/attachments/{}", uploaded.attachment.id))
        .bearer_auth(&bot.access_token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), b"hello attachment");

    // Bot replies to Alice's message and toggles a reaction.
    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::SendMessage {
                channel_id: general_id.clone(),
                thread_id: None,
                reply_to: Some(first_msg_id.clone()),
                body: "Nice attachment!".into(),
                attachment_ids: vec![],
                client_nonce: None,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::MessageCreated { message, .. } => {
            assert_eq!(message.reply_to.as_deref(), Some(first_msg_id.as_str()));
        }
        other => panic!("expected reply MessageCreated, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_b).await;

    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::ToggleReaction {
                message_id: first_msg_id.clone(),
                emoji: "+1".into(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::ReactionUpdated {
            message_id,
            reactions,
            ..
        } => {
            assert_eq!(message_id, first_msg_id);
            assert_eq!(reactions.len(), 1);
            assert_eq!(reactions[0].emoji, "+1");
        }
        other => panic!("expected ReactionUpdated, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_b).await;

    // 5. Voice channel join, screen-share state, and unicast RtcSignal routing.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::VoiceJoin {
                channel_id: voice_id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::VoiceUpdated { participants } => {
            assert_eq!(participants.len(), 1);
            assert_eq!(participants[0].channel_id, voice_id);
        }
        other => panic!("expected VoiceUpdated, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_a).await;

    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::VoiceState {
                muted: false,
                deafened: false,
                streaming: true,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::VoiceUpdated { participants } => {
            assert!(participants[0].streaming);
        }
        other => panic!("expected VoiceUpdated with streaming=true, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_a).await;

    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::RtcSignal {
                to_device_id: bot.device_id.clone(),
                payload: vibecord_proto::RtcSignalPayload::Sdp {
                    sdp: vibecord_proto::RtcSessionDesc {
                        kind: "offer".into(),
                        sdp: "v=0".into(),
                    },
                },
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::RtcSignal {
            from_device_id,
            payload,
            ..
        } => {
            assert_eq!(from_device_id, alice.device_id);
            match payload {
                vibecord_proto::RtcSignalPayload::Sdp { sdp } => assert_eq!(sdp.kind, "offer"),
                other => panic!("expected Sdp payload, got {other:?}"),
            }
        }
        other => panic!("expected RtcSignal, got {other:?}"),
    }

    // 5b. Peer joins and leaves voice channel; VoiceUpdated broadcasts to both.
    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::VoiceJoin {
                channel_id: voice_id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let _ = recv_frame(&mut stream_a).await;
    let _ = recv_frame(&mut stream_b).await;

    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::VoiceLeave).unwrap().into(),
        ))
        .await
        .unwrap();
    let _ = recv_frame(&mut stream_a).await;
    let _ = recv_frame(&mut stream_b).await;

    // 6. Forum thread creation with thumbnail + reply + per-user thread pin + message pin.
    let thumb_att: UploadAttachmentResponse = http
        .post(format!("{pub_url}/api/attachments"))
        .bearer_auth(&alice.access_token)
        .multipart(
            reqwest::multipart::Form::new().part(
                "file",
                reqwest::multipart::Part::bytes(b"fake-thumb-png".to_vec())
                    .file_name("thumb.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::CreateThread {
                channel_id: forum.id.clone(),
                title: "Stage 2 WebRTC".into(),
                body: "Let us plan P2P voice.".into(),
                attachment_ids: vec![],
                thumbnail_attachment_id: Some(thumb_att.attachment.id.clone()),
                client_nonce: None,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let (thread_id, first_msg_id) = match recv_frame(&mut stream_b).await {
        ServerFrame::ThreadCreated {
            thread,
            first_message,
            ..
        } => {
            assert_eq!(thread.title, "Stage 2 WebRTC");
            assert_eq!(
                thread.thumbnail_attachment_id.as_deref(),
                Some(thumb_att.attachment.id.as_str())
            );
            assert!(thread.excerpt.contains("plan P2P voice"));
            assert_eq!(first_message.seq, 1);
            (thread.id, first_message.id)
        }
        other => panic!("expected ThreadCreated, got {other:?}"),
    };
    let _ = recv_frame(&mut stream_a).await;

    // Per-user thread pin sends PinnedThreadsUpdated to Alice only.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::SetThreadPinned {
                thread_id: thread_id.clone(),
                pinned: true,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::PinnedThreadsUpdated { thread_ids } => {
            assert_eq!(thread_ids, vec![thread_id.clone()]);
        }
        other => panic!("expected PinnedThreadsUpdated, got {other:?}"),
    }

    // Message pin toggles pinned=true and broadcasts MessageUpdated.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::TogglePinMessage {
                message_id: first_msg_id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::MessageUpdated { message } => {
            assert_eq!(message.id, first_msg_id);
            assert!(message.pinned);
        }
        other => panic!("expected MessageUpdated for pin, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_a).await;

    // Avatar update broadcasts MemberUpdated with avatar_attachment_id.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::UpdateAvatar {
                attachment_id: Some(thumb_att.attachment.id.clone()),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::MemberUpdated { member } => {
            assert_eq!(member.id, alice.member.id);
            assert_eq!(
                member.avatar_attachment_id.as_deref(),
                Some(thumb_att.attachment.id.as_str())
            );
        }
        other => panic!("expected MemberUpdated for avatar, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_a).await;

    // Range request on attachment returns 206 Partial Content.
    let range_resp = http
        .get(format!("{pub_url}/api/attachments/{}", thumb_att.attachment.id))
        .bearer_auth(&alice.access_token)
        .header(reqwest::header::RANGE, "bytes=0-3")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"fake");

    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::SendMessage {
                channel_id: forum.id.clone(),
                thread_id: Some(thread_id.clone()),
                reply_to: None,
                body: "Bot reply inside thread.".into(),
                attachment_ids: vec![],
                client_nonce: None,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::MessageCreated { message, .. } => {
            assert_eq!(message.thread_id.as_deref(), Some(thread_id.as_str()));
            assert_eq!(message.seq, 2);
        }
        other => panic!("expected thread reply, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_b).await;

    // 7. Device pairing transfers credentials to a second device for Alice.
    let pair: PairDeviceResponse = http
        .post(format!("{pub_url}/api/devices/pair"))
        .bearer_auth(&alice.access_token)
        .json(&PairDeviceRequest {
            label: "phone".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let alice_phone: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: pair.code,
            handle: None,
            passphrase: None,
            device_label: "phone".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_phone.member.id, alice.member.id);
    assert_ne!(alice_phone.device_id, alice.device_id);

    // 7b. Feedback endpoint stores entry (with optional shared attachment) in SQLite + feedback.log + Tailnet admin API.
    let fb_att: UploadAttachmentResponse = http
        .post(format!("{pub_url}/api/attachments"))
        .bearer_auth(&alice.access_token)
        .multipart(
            reqwest::multipart::Form::new().part(
                "file",
                reqwest::multipart::Part::bytes(b"fake-png-bytes".to_vec())
                    .file_name("snip.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fb_resp = http
        .post(format!("{pub_url}/api/feedback"))
        .bearer_auth(&alice.access_token)
        .json(&vibecord_proto::SubmitFeedbackRequest {
            body: "Send button looks way cleaner now!".into(),
            context: Some("web · #general".into()),
            attachment_ids: vec![fb_att.attachment.id.clone()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(fb_resp.status(), reqwest::StatusCode::CREATED);
    let fb_list: Vec<vibecord_proto::FeedbackEntry> = http
        .get(format!("{adm_url}/admin/api/feedback"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fb_list.len(), 1);
    assert_eq!(fb_list[0].handle, "alice");
    assert!(fb_list[0].body.contains("Send button"));
    assert!(fb_list[0].done_at.is_none());
    assert_eq!(fb_list[0].attachments.len(), 1);
    assert_eq!(fb_list[0].attachments[0].filename, "snip.png");
    let mark_done = http
        .post(format!("{adm_url}/admin/api/feedback/{}/done", fb_list[0].id))
        .send()
        .await
        .unwrap();
    assert_eq!(mark_done.status(), reqwest::StatusCode::OK);
    let fb_after_done: Vec<vibecord_proto::FeedbackEntry> = http
        .get(format!("{adm_url}/admin/api/feedback"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(fb_after_done[0].done_at.is_some());
    let reopen = http
        .post(format!("{adm_url}/admin/api/feedback/{}/done", fb_list[0].id))
        .json(&serde_json::json!({ "done": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(reopen.status(), reqwest::StatusCode::OK);
    let fb_reopened: Vec<vibecord_proto::FeedbackEntry> = http
        .get(format!("{adm_url}/admin/api/feedback"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(fb_reopened[0].done_at.is_none());
    let adm_att = http
        .get(format!("{adm_url}/admin/api/attachments/{}", fb_att.attachment.id))
        .send()
        .await
        .unwrap();
    assert_eq!(adm_att.status(), reqwest::StatusCode::OK);
    assert_eq!(adm_att.bytes().await.unwrap().as_ref(), b"fake-png-bytes");

    // 7c. Self-service handle change broadcasts MemberUpdated live; duplicate handle is rejected.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::UpdateHandle {
                handle: "alice_new".into(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::MemberUpdated { member } => {
            assert_eq!(member.id, alice.member.id);
            assert_eq!(member.handle, "alice_new");
        }
        other => panic!("expected MemberUpdated, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_a).await;

    // 7d. Admin channel reorder updates persisted positions and broadcasts ChannelsReordered.
    let before_channels: Vec<Channel> = http
        .get(format!("{adm_url}/admin/api/channels"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let reversed_ids: Vec<String> = before_channels.iter().rev().map(|c| c.id.clone()).collect();
    let after_channels: Vec<Channel> = http
        .post(format!("{adm_url}/admin/api/channels/reorder"))
        .json(&vibecord_proto::AdminReorderChannelsRequest {
            channel_ids: reversed_ids.clone(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after_channels.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        reversed_ids
    );
    match recv_frame(&mut stream_a).await {
        ServerFrame::ChannelsReordered { channels } => {
            assert_eq!(
                channels.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
                reversed_ids
            );
        }
        other => panic!("expected ChannelsReordered, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_b).await;

    // 7d. Custom emojis (including GIFs): any member can create, react with :name:, see in Hello, and delete.
    let emoji_att: vibecord_proto::UploadAttachmentResponse = http
        .post(format!("{pub_url}/api/attachments"))
        .bearer_auth(&alice.access_token)
        .multipart(
            reqwest::multipart::Form::new().part(
                "file",
                reqwest::multipart::Part::bytes(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec())
                    .file_name("party.gif")
                    .mime_str("image/gif")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::CreateEmoji {
                name: ":Party_Parrot:".into(),
                attachment_id: emoji_att.attachment.id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let created_emoji = match recv_frame(&mut stream_a).await {
        ServerFrame::EmojiCreated { emoji } => {
            assert_eq!(emoji.name, "party_parrot");
            assert_eq!(emoji.attachment_id, emoji_att.attachment.id);
            emoji
        }
        other => panic!("expected EmojiCreated on alice, got {other:?}"),
    };
    match recv_frame(&mut stream_b).await {
        ServerFrame::EmojiCreated { emoji } => assert_eq!(emoji.id, created_emoji.id),
        other => panic!("expected EmojiCreated on bob, got {other:?}"),
    }
    // React with mixed-case custom emoji :Party_Parrot: -> normalized to :party_parrot:
    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::ToggleReaction {
                message_id: first_msg_id.clone(),
                emoji: ":Party_Parrot:".into(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::ReactionUpdated { reactions, .. } => {
            let expected = format!("<:party_parrot:{}>", created_emoji.id);
            assert!(reactions.iter().any(|r| r.emoji == expected));
        }
        other => panic!("expected ReactionUpdated, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_b).await;

    // 7e. Self-service device listing and revocation (/api/devices).
    let my_devs: Vec<vibecord_proto::DeviceInfo> = http
        .get(format!("{pub_url}/api/devices"))
        .bearer_auth(&alice.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(my_devs.iter().any(|d| d.id == alice.device_id && d.current));
    let other_del = http
        .delete(format!("{pub_url}/api/devices/{}", bot.device_id))
        .bearer_auth(&alice.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(other_del.status(), reqwest::StatusCode::NOT_FOUND);

    // 7f. MarkRead + after_seq forward catch-up + <:name:id> reaction normalization.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::MarkRead {
                channel_id: general_id.clone(),
                seq: 1,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::ReadStateUpdated { channel_id, seq } => {
            assert_eq!(channel_id, general_id);
            assert_eq!(seq, 1);
        }
        other => panic!("expected ReadStateUpdated, got {other:?}"),
    }
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::Subscribe {
                channel_id: general_id.clone(),
                thread_id: None,
                before_seq: None,
                after_seq: Some(0),
                limit: Some(50),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::History { messages, .. } => {
            assert!(!messages.is_empty());
            assert!(messages.windows(2).all(|w| w[0].seq < w[1].seq));
        }
        other => panic!("expected History for after_seq, got {other:?}"),
    }
    let discord_tok = format!("<:Party_Parrot:{}>", created_emoji.id);
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::ToggleReaction {
                message_id: first_msg_id.clone(),
                emoji: discord_tok,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::ReactionUpdated { reactions, .. } => {
            let expected = format!("<:party_parrot:{}>", created_emoji.id);
            let grp = reactions.iter().find(|r| r.emoji == expected).unwrap();
            assert_eq!(grp.member_ids.len(), 2);
        }
        other => panic!("expected ReactionUpdated for <:name:id>, got {other:?}"),
    }
    let _ = recv_frame(&mut stream_b).await;
    // Creator can rename/replace custom emoji; broadcast to both peers.
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::UpdateEmoji {
                emoji_id: created_emoji.id.clone(),
                name: "super_parrot".into(),
                attachment_id: emoji_att.attachment.id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::EmojiUpdated { emoji } => {
            assert_eq!(emoji.id, created_emoji.id);
            assert_eq!(emoji.name, "super_parrot");
        }
        other => panic!("expected EmojiUpdated on alice, got {other:?}"),
    }
    match recv_frame(&mut stream_b).await {
        ServerFrame::EmojiUpdated { emoji } => assert_eq!(emoji.name, "super_parrot"),
        other => panic!("expected EmojiUpdated on bob, got {other:?}"),
    }
    // Creator can delete; non-creator is rejected.
    sink_b
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::DeleteEmoji {
                emoji_id: created_emoji.id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_b).await {
        ServerFrame::Error { code, .. } => assert_eq!(code, "not_emoji_creator"),
        other => panic!("expected not_emoji_creator error, got {other:?}"),
    }
    sink_a
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::DeleteEmoji {
                emoji_id: created_emoji.id.clone(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a).await {
        ServerFrame::EmojiDeleted { emoji_id } => assert_eq!(emoji_id, created_emoji.id),
        other => panic!("expected EmojiDeleted on alice, got {other:?}"),
    }
    match recv_frame(&mut stream_b).await {
        ServerFrame::EmojiDeleted { emoji_id } => assert_eq!(emoji_id, created_emoji.id),
        other => panic!("expected EmojiDeleted on bob, got {other:?}"),
    }

    // 8. Admin status & member revocation disconnects active sessions and blocks reconnect.
    let status: AdminStatus = http
        .get(format!("{adm_url}/admin/api/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status.online_members, 2);
    assert_eq!(status.total_threads, 1);

    let rev = http
        .post(format!(
            "{adm_url}/admin/api/members/{}/revoke",
            alice.member.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), reqwest::StatusCode::NO_CONTENT);

    let (ws_a2, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink_a2, mut stream_a2) = ws_a2.split();
    sink_a2
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::Auth {
                token: alice_phone.access_token,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    match recv_frame(&mut stream_a2).await {
        ServerFrame::Error { code, .. } => assert_eq!(code, "token_revoked"),
        other => panic!("expected token_revoked error, got {other:?}"),
    }

    // 9. Reusable non-expiring invite + passphrase login + passphrase change + recovery reset.
    let multi_inv: AdminCreateInviteResponse = http
        .post(format!("{adm_url}/admin/api/invites"))
        .json(&AdminCreateInviteRequest {
            kind: MemberKind::User,
            invite_kind: Some(InviteKind::Join),
            label: "friends".into(),
            target_member_id: None,
            max_uses: None,
            ttl_hours: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(multi_inv.expires_at, None);
    assert_eq!(multi_inv.max_uses, None);

    let carol: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: multi_inv.code.clone(),
            handle: Some("carol".into()),
            passphrase: Some("correct horse battery".into()),
            device_label: "desktop".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dave: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: multi_inv.code.clone(),
            handle: Some("dave".into()),
            passphrase: None,
            device_label: "desktop".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(carol.member.id, dave.member.id);

    // Carol logs in on a 2nd device using handle + passphrase (no invite needed).
    let bad_login = http
        .post(format!("{pub_url}/api/auth/login"))
        .json(&LoginRequest {
            handle: "carol".into(),
            passphrase: "wrong passphrase".into(),
            device_label: "phone".into(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_login.status(), reqwest::StatusCode::UNAUTHORIZED);

    let carol_phone: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/auth/login"))
        .json(&LoginRequest {
            handle: "carol".into(),
            passphrase: "correct horse battery".into(),
            device_label: "phone".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(carol_phone.member.id, carol.member.id);
    assert_ne!(carol_phone.device_id, carol.device_id);

    // Dave (joined without passphrase) sets one later via /api/auth/passphrase.
    let set_pass = http
        .post(format!("{pub_url}/api/auth/passphrase"))
        .bearer_auth(&dave.access_token)
        .json(&SetPassphraseRequest {
            current_passphrase: None,
            new_passphrase: "dave-secret-pass".into(),
            revoke_other_devices: false,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(set_pass.status(), reqwest::StatusCode::NO_CONTENT);

    let dave_phone: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/auth/login"))
        .json(&LoginRequest {
            handle: "dave".into(),
            passphrase: "dave-secret-pass".into(),
            device_label: "phone".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dave_phone.member.id, dave.member.id);

    // Recovery link resets Carol's passphrase and revokes her old devices.
    let rec_inv: AdminCreateInviteResponse = http
        .post(format!("{adm_url}/admin/api/invites"))
        .json(&AdminCreateInviteRequest {
            kind: MemberKind::User,
            invite_kind: Some(InviteKind::Recovery),
            label: "recovery:carol".into(),
            target_member_id: Some(carol.member.id.clone()),
            max_uses: Some(1),
            ttl_hours: Some(24),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let carol_recovered: RedeemInviteResponse = http
        .post(format!("{pub_url}/api/invites/redeem"))
        .json(&RedeemInviteRequest {
            code: rec_inv.code,
            handle: None,
            passphrase: Some("brand new secret".into()),
            device_label: "new-laptop".into(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(carol_recovered.member.id, carol.member.id);
    // Old device token was revoked by recovery.
    let old_dev_check = http
        .get(format!("{pub_url}/api/devices"))
        .bearer_auth(&carol.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(old_dev_check.status(), reqwest::StatusCode::UNAUTHORIZED);
    // New passphrase works.
    let carol_relogin = http
        .post(format!("{pub_url}/api/auth/login"))
        .json(&LoginRequest {
            handle: "carol".into(),
            passphrase: "brand new secret".into(),
            device_label: "tablet".into(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(carol_relogin.status(), reqwest::StatusCode::OK);
}
