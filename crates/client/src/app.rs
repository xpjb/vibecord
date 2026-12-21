use crate::{
    net::{NetClient, NetCommand, NetEvent},
    platform::{VoiceBridge, open_url, read_clipboard_png},
    render::{FontPack, Layer, Renderer, avatar_color, color, color_alpha, contains, intersect},
    storage::{
        ClientStore, ServerProfile, copy_to_clipboard, initial_web_invite, initial_web_origin,
        read_from_clipboard,
    },
    ui::{Controls, Hit, Layout, TextInput, hit_test},
};
use chad::{
    ChadApp, Ctx, Waker, wgpu,
    winit::{
        event::{ButtonSource, ElementState, MouseButton, MouseScrollDelta, WindowEvent},
        keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
    },
};
use chrono::{Local, TimeZone, Utc};
use sanscale::{Rect, Vec2};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use vibenet_proto::{
    Attachment, Channel, ChannelKind, ClientFrame, IceServer, Member, MemberKind, Message,
    PairDeviceResponse, ServerFrame, Thread, VoiceParticipant,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct StreamKey {
    channel_id: String,
    thread_id: Option<String>,
}

enum LocalAction {
    SendRtcSignal {
        to_device_id: String,
        payload: serde_json::Value,
    },
    StreamChanged(bool),
    #[cfg(target_arch = "wasm32")]
    UploadPickedFile {
        filename: String,
        mime: String,
        bytes: Vec<u8>,
    },
}

enum Modal {
    ConnectInvite {
        url: TextInput,
        code: TextInput,
        handle: TextInput,
        focus: usize,
        error: Option<String>,
        busy: bool,
    },
    NewThread {
        channel_id: String,
        title: TextInput,
        body: TextInput,
        focus: usize,
        error: Option<String>,
    },
    PairCode {
        info: Option<PairDeviceResponse>,
        status: String,
    },
}

const QUICK_REACTIONS: [&str; 3] = ["+1", "fire", "haha"];

pub struct VibenetApp {
    renderer: Renderer,
    net: NetClient,
    waker: Waker,
    local_actions: Arc<Mutex<Vec<LocalAction>>>,
    voice: VoiceBridge,
    store: ClientStore,
    connected: bool,
    status_line: String,
    self_member: Option<Member>,
    self_device_id: Option<String>,
    ice_servers: Vec<IceServer>,
    channels: Vec<Channel>,
    members: HashMap<String, Member>,
    online_members: HashSet<String>,
    voice_participants: Vec<VoiceParticipant>,
    active_voice_channel_id: Option<String>,
    voice_muted: bool,
    voice_deafened: bool,
    voice_streaming: bool,
    active_channel_id: Option<String>,
    active_thread_id: Option<String>,
    threads: HashMap<String, Vec<Thread>>,
    messages: HashMap<StreamKey, Vec<Message>>,
    unread_counts: HashMap<String, u32>,
    mention_counts: HashMap<String, u32>,
    typing_until: HashMap<(StreamKey, String), i64>,
    last_typing_sent: i64,
    replying_to: Option<String>,
    editing_message_id: Option<String>,
    pending_attachments: Vec<Attachment>,
    requested_images: HashSet<String>,
    composer: TextInput,
    composer_focused: bool,
    scroll_y: f32,
    stick_to_bottom: bool,
    sidebar_scroll: f32,
    sidebar_open: bool,
    modal: Option<Modal>,
    controls: Controls,
    hit_rects: Vec<(Hit, Rect)>,
    cursor: Vec2,
    modifiers: ModifiersState,
    toast: Option<String>,
}

impl VibenetApp {
    pub fn new(ctx: &Ctx, fonts: FontPack) -> Result<Self, String> {
        let renderer = Renderer::new(ctx, fonts)?;
        let waker = ctx.waker();
        let net = NetClient::new(waker.clone());
        let store = ClientStore::load();

        let web_origin = initial_web_origin();
        let web_invite = initial_web_invite();

        let mut app = Self {
            renderer,
            net,
            waker,
            local_actions: Arc::new(Mutex::new(Vec::new())),
            voice: VoiceBridge::default(),
            store,
            connected: false,
            status_line: "Disconnected".into(),
            self_member: None,
            self_device_id: None,
            ice_servers: Vec::new(),
            channels: Vec::new(),
            members: HashMap::new(),
            online_members: HashSet::new(),
            voice_participants: Vec::new(),
            active_voice_channel_id: None,
            voice_muted: false,
            voice_deafened: false,
            voice_streaming: false,
            active_channel_id: None,
            active_thread_id: None,
            threads: HashMap::new(),
            messages: HashMap::new(),
            unread_counts: HashMap::new(),
            mention_counts: HashMap::new(),
            typing_until: HashMap::new(),
            last_typing_sent: 0,
            replying_to: None,
            editing_message_id: None,
            pending_attachments: Vec::new(),
            requested_images: HashSet::new(),
            composer: TextInput::multi(),
            composer_focused: true,
            scroll_y: 0.0,
            stick_to_bottom: true,
            sidebar_scroll: 0.0,
            sidebar_open: false,
            modal: None,
            controls: Controls::default(),
            hit_rects: Vec::new(),
            cursor: Vec2::default(),
            modifiers: ModifiersState::empty(),
            toast: None,
        };

        if let Some(code) = web_invite {
            app.modal = Some(Modal::ConnectInvite {
                url: TextInput::single(web_origin.unwrap_or_else(|| "http://127.0.0.1:8080".into())),
                code: TextInput::single(code),
                handle: TextInput::single(""),
                focus: 2,
                error: None,
                busy: false,
            });
        } else if app.store.active_profile().is_some() {
            app.connect_active();
        } else {
            app.modal = Some(Modal::ConnectInvite {
                url: TextInput::single(web_origin.unwrap_or_else(|| "http://127.0.0.1:8080".into())),
                code: TextInput::single(""),
                handle: TextInput::single(""),
                focus: 1,
                error: None,
                busy: false,
            });
        }

        Ok(app)
    }

    pub fn inject_demo_state(
        &mut self,
        me: Member,
        peer: Member,
        bot: Member,
        channels: Vec<Channel>,
        messages: Vec<Message>,
        threads: Vec<Thread>,
        voice_participants: Vec<VoiceParticipant>,
    ) {
        self.modal = None;
        self.connected = true;
        self.status_line = "Connected".into();
        self.self_member = Some(me.clone());
        self.self_device_id = Some("dev-self".into());
        self.online_members.insert(me.id.clone());
        self.online_members.insert(peer.id.clone());
        self.online_members.insert(bot.id.clone());
        self.members.insert(me.id.clone(), me);
        self.members.insert(peer.id.clone(), peer);
        self.members.insert(bot.id.clone(), bot);
        self.active_channel_id = channels.first().map(|c| c.id.clone());
        self.channels = channels;
        self.voice_participants = voice_participants;
        if let Some(vp) = self
            .voice_participants
            .iter()
            .find(|v| v.device_id == "dev-self")
        {
            self.active_voice_channel_id = Some(vp.channel_id.clone());
        }
        for msg in messages {
            let key = StreamKey {
                channel_id: msg.channel_id.clone(),
                thread_id: msg.thread_id.clone(),
            };
            self.messages.entry(key).or_default().push(msg);
        }
        for th in threads {
            self.threads.entry(th.channel_id.clone()).or_default().push(th);
        }
        if let Some(first_ch) = self.channels.first() {
            let key = StreamKey {
                channel_id: first_ch.id.clone(),
                thread_id: None,
            };
            self.typing_until
                .insert((key, "m2".into()), Utc::now().timestamp() + 60);
        }
        if let Some(second_ch) = self.channels.get(1) {
            self.unread_counts.insert(second_ch.id.clone(), 2);
        }
    }

    pub fn select_channel_by_index(&mut self, idx: usize) {
        if let Some(ch) = self.channels.get(idx).cloned() {
            self.active_channel_id = Some(ch.id);
            self.active_thread_id = None;
            self.scroll_y = 0.0;
            self.stick_to_bottom = true;
        }
    }

    fn connect_active(&mut self) {
        let Some(profile) = self.store.active_profile().cloned() else {
            return;
        };
        self.voice.leave();
        self.connected = false;
        self.status_line = format!("Connecting to {}...", profile.name);
        self.channels.clear();
        self.members.clear();
        self.online_members.clear();
        self.voice_participants.clear();
        self.active_voice_channel_id = None;
        self.threads.clear();
        self.messages.clear();
        self.unread_counts.clear();
        self.mention_counts.clear();
        self.typing_until.clear();
        self.replying_to = None;
        self.editing_message_id = None;
        self.active_channel_id = None;
        self.active_thread_id = None;
        self.net.send(NetCommand::Connect {
            server_url: profile.url,
            token: profile.access_token,
        });
    }

    fn active_channel(&self) -> Option<&Channel> {
        let id = self.active_channel_id.as_deref()?;
        self.channels.iter().find(|c| c.id == id)
    }

    fn active_stream_key(&self) -> Option<StreamKey> {
        let ch = self.active_channel()?;
        match ch.kind {
            ChannelKind::Text => Some(StreamKey {
                channel_id: ch.id.clone(),
                thread_id: None,
            }),
            ChannelKind::Forum => self.active_thread_id.as_ref().map(|tid| StreamKey {
                channel_id: ch.id.clone(),
                thread_id: Some(tid.clone()),
            }),
            ChannelKind::Voice => None,
        }
    }

    fn select_channel(&mut self, channel_id: String) {
        if let Some(ch) = self.channels.iter().find(|c| c.id == channel_id).cloned() {
            if ch.kind == ChannelKind::Voice {
                self.join_voice_channel(ch.id);
                return;
            }
            self.active_channel_id = Some(ch.id.clone());
            self.active_thread_id = None;
            self.replying_to = None;
            self.editing_message_id = None;
            self.unread_counts.remove(&ch.id);
            self.mention_counts.remove(&ch.id);
            self.scroll_y = 0.0;
            self.stick_to_bottom = true;
            self.sidebar_open = false;
            match ch.kind {
                ChannelKind::Text => {
                    self.net.send(NetCommand::Send(ClientFrame::Subscribe {
                        channel_id: ch.id,
                        thread_id: None,
                        before_seq: None,
                        limit: Some(80),
                    }));
                }
                ChannelKind::Forum => {
                    self.net.send(NetCommand::Send(ClientFrame::ListThreads {
                        channel_id: ch.id,
                    }));
                }
                ChannelKind::Voice => {}
            }
        }
    }

    fn join_voice_channel(&mut self, channel_id: String) {
        if self.active_voice_channel_id.as_deref() == Some(channel_id.as_str()) {
            return;
        }
        self.voice.leave();
        self.active_voice_channel_id = Some(channel_id.clone());
        self.voice_muted = false;
        self.voice_deafened = false;
        self.voice_streaming = false;
        self.net.send(NetCommand::Send(ClientFrame::VoiceJoin {
            channel_id: channel_id.clone(),
        }));
        let peer_ids = self.voice_peers_in(&channel_id);
        self.voice.join(&peer_ids);
        if !self.voice.supports_media() {
            self.toast = Some("Joined voice channel (use web client for live WebRTC audio/screen-share)".into());
        } else {
            self.toast = Some("Connected to voice channel".into());
        }
    }

    fn leave_voice_channel(&mut self) {
        if self.active_voice_channel_id.take().is_some() {
            self.voice.leave();
            self.voice_streaming = false;
            self.net.send(NetCommand::Send(ClientFrame::VoiceLeave));
        }
    }

    fn voice_peers_in(&self, channel_id: &str) -> Vec<String> {
        let self_dev = self.self_device_id.as_deref().unwrap_or("");
        self.voice_participants
            .iter()
            .filter(|p| p.channel_id == channel_id && p.device_id != self_dev)
            .map(|p| p.device_id.clone())
            .collect()
    }

    fn send_voice_state(&mut self) {
        if self.active_voice_channel_id.is_some() {
            self.net.send(NetCommand::Send(ClientFrame::VoiceState {
                muted: self.voice_muted,
                deafened: self.voice_deafened,
                streaming: self.voice_streaming,
            }));
        }
    }

    fn select_thread(&mut self, thread_id: String) {
        let Some(channel_id) = self.active_channel_id.clone() else {
            return;
        };
        self.active_thread_id = Some(thread_id.clone());
        self.replying_to = None;
        self.editing_message_id = None;
        self.scroll_y = 0.0;
        self.stick_to_bottom = true;
        self.net.send(NetCommand::Send(ClientFrame::Subscribe {
            channel_id,
            thread_id: Some(thread_id),
            before_seq: None,
            limit: Some(80),
        }));
    }

    fn maybe_send_typing(&mut self) {
        let Some(key) = self.active_stream_key() else {
            return;
        };
        let now = Utc::now().timestamp();
        if now - self.last_typing_sent >= 3 {
            self.last_typing_sent = now;
            self.net.send(NetCommand::Send(ClientFrame::Typing {
                channel_id: key.channel_id,
                thread_id: key.thread_id,
            }));
        }
    }

    fn send_composer_message(&mut self) {
        let body = self.composer.text.trim().to_owned();
        if let Some(edit_id) = self.editing_message_id.take() {
            if !body.is_empty() {
                self.composer.clear();
                self.net.send(NetCommand::Send(ClientFrame::EditMessage {
                    message_id: edit_id,
                    body,
                }));
            }
            return;
        }
        let Some(key) = self.active_stream_key() else {
            return;
        };
        if body.is_empty() && self.pending_attachments.is_empty() {
            return;
        }
        let attachment_ids: Vec<String> = self
            .pending_attachments
            .drain(..)
            .map(|a| a.id)
            .collect();
        let reply_to = self.replying_to.take();
        self.composer.clear();
        self.stick_to_bottom = true;
        self.net.send(NetCommand::Send(ClientFrame::SendMessage {
            channel_id: key.channel_id,
            thread_id: key.thread_id,
            reply_to,
            body,
            attachment_ids,
            client_nonce: None,
        }));
    }

    fn pick_and_upload_file(&mut self) {
        let Some(profile) = self.store.active_profile().cloned() else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(path) = rfd::FileDialog::new().pick_file() {
                if let Ok(bytes) = std::fs::read(&path) {
                    let filename = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file.bin")
                        .to_owned();
                    let mime = guess_mime(&filename).to_owned();
                    self.net.send(NetCommand::UploadAttachment {
                        server_url: profile.url,
                        token: profile.access_token,
                        filename,
                        mime,
                        bytes,
                    });
                    self.toast = Some("Uploading attachment...".into());
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = profile;
            let actions = self.local_actions.clone();
            let waker = self.waker.clone();
            crate::platform::pick_web_file(move |filename, mime, bytes| {
                actions.lock().unwrap().push(LocalAction::UploadPickedFile {
                    filename,
                    mime,
                    bytes,
                });
                waker.wake();
            });
        }
    }

    fn process_net_events(&mut self, ctx: &mut Ctx) {
        let local: Vec<LocalAction> = std::mem::take(&mut *self.local_actions.lock().unwrap());
        let mut changed = !local.is_empty();
        for act in local {
            match act {
                LocalAction::SendRtcSignal {
                    to_device_id,
                    payload,
                } => {
                    self.net.send(NetCommand::Send(ClientFrame::RtcSignal {
                        to_device_id,
                        payload,
                    }));
                }
                LocalAction::StreamChanged(streaming) => {
                    self.voice_streaming = streaming;
                    self.send_voice_state();
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::UploadPickedFile {
                    filename,
                    mime,
                    bytes,
                } => {
                    if let Some(profile) = self.store.active_profile().cloned() {
                        self.net.send(NetCommand::UploadAttachment {
                            server_url: profile.url,
                            token: profile.access_token,
                            filename,
                            mime,
                            bytes,
                        });
                        self.toast = Some("Uploading attachment...".into());
                    }
                }
            }
        }

        let events = self.net.drain_events();
        if !events.is_empty() {
            changed = true;
        }
        for ev in events {
            match ev {
                NetEvent::Redeemed {
                    server_url,
                    response,
                } => {
                    let name = server_url
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .trim_end_matches('/')
                        .to_owned();
                    self.store.upsert_profile(ServerProfile {
                        name,
                        url: server_url,
                        access_token: response.access_token,
                        member_id: response.member.id.clone(),
                        handle: response.member.handle.clone(),
                    });
                    self.modal = None;
                    self.toast = Some(format!("Joined as {}", response.member.handle));
                    self.connect_active();
                }
                NetEvent::Connected => {
                    self.status_line = "Authenticating...".into();
                }
                NetEvent::Disconnected(reason) => {
                    self.connected = false;
                    self.status_line = reason;
                    self.voice.leave();
                    self.active_voice_channel_id = None;
                }
                NetEvent::Paired(info) => {
                    self.modal = Some(Modal::PairCode {
                        info: Some(info),
                        status: "Single-use pair code ready (expires in 10 min)".into(),
                    });
                }
                NetEvent::AttachmentUploaded(att) => {
                    self.toast = Some(format!("Attached {}", att.filename));
                    self.pending_attachments.push(att);
                }
                NetEvent::AttachmentDownloaded { id, bytes } => {
                    self.renderer.upload_image(ctx, id, &bytes);
                }
                NetEvent::Error(msg) => {
                    if let Some(Modal::ConnectInvite { error, busy, .. }) = &mut self.modal {
                        *error = Some(msg);
                        *busy = false;
                    } else if let Some(Modal::PairCode { status, .. }) = &mut self.modal {
                        *status = msg;
                    } else {
                        self.toast = Some(msg);
                    }
                }
                NetEvent::Frame(frame) => self.handle_server_frame(frame),
            }
        }
        if changed {
            ctx.request_redraw();
        }
    }

    fn handle_server_frame(&mut self, frame: ServerFrame) {
        match frame {
            ServerFrame::Hello {
                member,
                device_id,
                channels,
                members,
                online_member_ids,
                voice_participants,
                ice_servers,
            } => {
                self.connected = true;
                self.status_line = format!("Connected as {}", member.handle);
                self.self_member = Some(member);
                self.self_device_id = Some(device_id.clone());
                self.ice_servers = ice_servers.clone();
                self.voice_participants = voice_participants;

                let actions_sig = self.local_actions.clone();
                let waker_sig = self.waker.clone();
                let actions_st = self.local_actions.clone();
                let waker_st = self.waker.clone();
                self.voice.configure(
                    &device_id,
                    &ice_servers,
                    move |to_device_id, payload| {
                        actions_sig
                            .lock()
                            .unwrap()
                            .push(LocalAction::SendRtcSignal {
                                to_device_id,
                                payload,
                            });
                        waker_sig.wake();
                    },
                    move |streaming| {
                        actions_st
                            .lock()
                            .unwrap()
                            .push(LocalAction::StreamChanged(streaming));
                        waker_st.wake();
                    },
                );

                self.channels = channels;
                self.members = members.into_iter().map(|m| (m.id.clone(), m)).collect();
                self.online_members = online_member_ids.into_iter().collect();
                if let Some(first) = self
                    .channels
                    .iter()
                    .find(|c| c.kind != ChannelKind::Voice)
                    .cloned()
                {
                    self.select_channel(first.id);
                }
            }
            ServerFrame::History {
                channel_id,
                thread_id,
                messages,
                ..
            } => {
                for m in &messages {
                    self.ensure_image_downloads(&m.attachments);
                }
                let key = StreamKey {
                    channel_id,
                    thread_id,
                };
                self.messages.insert(key, messages);
                self.stick_to_bottom = true;
            }
            ServerFrame::Threads {
                channel_id,
                threads,
            } => {
                self.threads.insert(channel_id, threads);
            }
            ServerFrame::ThreadCreated {
                thread,
                first_message,
                ..
            } => {
                self.ensure_image_downloads(&first_message.attachments);
                let list = self.threads.entry(thread.channel_id.clone()).or_default();
                list.retain(|t| t.id != thread.id);
                list.insert(0, thread.clone());
                let key = StreamKey {
                    channel_id: thread.channel_id.clone(),
                    thread_id: Some(thread.id.clone()),
                };
                self.messages.entry(key).or_default().push(first_message);
                if self.active_channel_id.as_deref() == Some(thread.channel_id.as_str())
                    && self
                        .self_member
                        .as_ref()
                        .is_some_and(|m| m.id == thread.author_id)
                {
                    self.active_thread_id = Some(thread.id);
                    self.stick_to_bottom = true;
                } else if self.active_channel_id.as_deref() != Some(thread.channel_id.as_str()) {
                    *self.unread_counts.entry(thread.channel_id).or_insert(0) += 1;
                }
            }
            ServerFrame::MessageCreated { message, .. } => {
                self.ensure_image_downloads(&message.attachments);
                let is_self = self
                    .self_member
                    .as_ref()
                    .is_some_and(|m| m.id == message.author_id);
                let viewing_same = self.active_channel_id.as_deref()
                    == Some(message.channel_id.as_str())
                    && self.active_thread_id == message.thread_id;

                if !is_self && !viewing_same {
                    *self
                        .unread_counts
                        .entry(message.channel_id.clone())
                        .or_insert(0) += 1;
                    if let Some(me) = &self.self_member {
                        let mention = format!("@{}", me.handle);
                        if message
                            .body
                            .to_ascii_lowercase()
                            .contains(&mention.to_ascii_lowercase())
                        {
                            *self
                                .mention_counts
                                .entry(message.channel_id.clone())
                                .or_insert(0) += 1;
                        }
                    }
                }
                if let Some(tid) = &message.thread_id {
                    if let Some(list) = self.threads.get_mut(&message.channel_id) {
                        if let Some(th) = list.iter_mut().find(|t| t.id == *tid) {
                            th.message_count += 1;
                            th.last_message_at = message.created_at;
                        }
                    }
                }
                let key = StreamKey {
                    channel_id: message.channel_id.clone(),
                    thread_id: message.thread_id.clone(),
                };
                self.typing_until.remove(&(key.clone(), message.author_id.clone()));
                let msgs = self.messages.entry(key).or_default();
                if !msgs.iter().any(|m| m.id == message.id) {
                    msgs.push(message);
                }
            }
            ServerFrame::MessageUpdated { message } => {
                let key = StreamKey {
                    channel_id: message.channel_id.clone(),
                    thread_id: message.thread_id.clone(),
                };
                if let Some(msgs) = self.messages.get_mut(&key) {
                    if let Some(slot) = msgs.iter_mut().find(|m| m.id == message.id) {
                        *slot = message;
                    }
                }
            }
            ServerFrame::MessageDeleted {
                channel_id,
                thread_id,
                message_id,
            } => {
                let key = StreamKey {
                    channel_id,
                    thread_id,
                };
                if let Some(msgs) = self.messages.get_mut(&key) {
                    msgs.retain(|m| m.id != message_id);
                }
            }
            ServerFrame::ReactionUpdated {
                channel_id,
                thread_id,
                message_id,
                reactions,
            } => {
                let key = StreamKey {
                    channel_id,
                    thread_id,
                };
                if let Some(msgs) = self.messages.get_mut(&key) {
                    if let Some(msg) = msgs.iter_mut().find(|m| m.id == message_id) {
                        msg.reactions = reactions;
                    }
                }
            }
            ServerFrame::ChannelCreated { channel } => {
                if !self.channels.iter().any(|c| c.id == channel.id) {
                    self.channels.push(channel);
                }
            }
            ServerFrame::ChannelDeleted { channel_id } => {
                self.channels.retain(|c| c.id != channel_id);
                if self.active_channel_id.as_deref() == Some(channel_id.as_str()) {
                    self.active_channel_id = self
                        .channels
                        .iter()
                        .find(|c| c.kind != ChannelKind::Voice)
                        .map(|c| c.id.clone());
                    self.active_thread_id = None;
                }
                if self.active_voice_channel_id.as_deref() == Some(channel_id.as_str()) {
                    self.leave_voice_channel();
                }
            }
            ServerFrame::Presence { member_id, online } => {
                if online {
                    self.online_members.insert(member_id);
                } else {
                    self.online_members.remove(&member_id);
                }
            }
            ServerFrame::Typing {
                channel_id,
                thread_id,
                member_id,
            } => {
                let key = StreamKey {
                    channel_id,
                    thread_id,
                };
                self.typing_until
                    .insert((key, member_id), Utc::now().timestamp() + 4);
            }
            ServerFrame::MemberJoined { member } => {
                self.members.insert(member.id.clone(), member);
            }
            ServerFrame::MemberRevoked { member_id } => {
                self.members.remove(&member_id);
                self.online_members.remove(&member_id);
            }
            ServerFrame::VoiceUpdated { participants } => {
                self.voice_participants = participants;
                if let Some(ch_id) = self.active_voice_channel_id.clone() {
                    let peers = self.voice_peers_in(&ch_id);
                    self.voice.sync_peers(&peers);
                }
            }
            ServerFrame::RtcSignal {
                from_device_id,
                payload,
                ..
            } => {
                self.voice.handle_signal(&from_device_id, &payload);
            }
            ServerFrame::Error { message, .. } => {
                self.toast = Some(message);
            }
            ServerFrame::Pong => {}
        }
    }

    fn ensure_image_downloads(&mut self, attachments: &[Attachment]) {
        let Some(profile) = self.store.active_profile().cloned() else {
            return;
        };
        for att in attachments {
            if att.is_image() && self.requested_images.insert(att.id.clone()) {
                self.net.send(NetCommand::DownloadAttachment {
                    server_url: profile.url.clone(),
                    token: profile.access_token.clone(),
                    attachment_id: att.id.clone(),
                });
            }
        }
    }

    fn find_message(&self, message_id: &str) -> Option<&Message> {
        let key = self.active_stream_key()?;
        self.messages
            .get(&key)?
            .iter()
            .find(|m| m.id == message_id)
    }

    fn hovered_message_id(&self) -> Option<&str> {
        match self.controls.hovered.as_ref()? {
            Hit::MessageBubble(id)
            | Hit::ReplyMessage(id)
            | Hit::EditMessage(id)
            | Hit::DeleteMessage(id)
            | Hit::CopyMessage(id)
            | Hit::ToggleReaction {
                message_id: id, ..
            } => Some(id.as_str()),
            _ => None,
        }
    }

    fn submit_modal(&mut self) {
        let Some(modal) = &mut self.modal else {
            return;
        };
        match modal {
            Modal::ConnectInvite {
                url,
                code,
                handle,
                error,
                busy,
                ..
            } => {
                if *busy {
                    return;
                }
                let server_url = url.text.trim().to_owned();
                let invite_code = code.text.trim().to_owned();
                let handle_str = handle.text.trim().to_owned();
                if server_url.is_empty() || invite_code.is_empty() {
                    *error = Some("Server URL and invite code are required".into());
                    return;
                }
                *error = None;
                *busy = true;
                let device_label = if cfg!(target_arch = "wasm32") {
                    "web-client".into()
                } else {
                    "desktop-client".into()
                };
                self.net.send(NetCommand::RedeemInvite {
                    server_url,
                    code: invite_code,
                    handle: if handle_str.is_empty() {
                        None
                    } else {
                        Some(handle_str)
                    },
                    device_label,
                });
            }
            Modal::NewThread {
                channel_id,
                title,
                body,
                error,
                ..
            } => {
                let t = title.text.trim().to_owned();
                let b = body.text.trim().to_owned();
                if t.is_empty() || b.is_empty() {
                    *error = Some("Title and opening post are required".into());
                    return;
                }
                let ch_id = channel_id.clone();
                self.modal = None;
                self.net.send(NetCommand::Send(ClientFrame::CreateThread {
                    channel_id: ch_id,
                    title: t,
                    body: b,
                    attachment_ids: Vec::new(),
                    client_nonce: None,
                }));
            }
            Modal::PairCode { .. } => {
                self.modal = None;
            }
        }
    }

    fn activate_hit(&mut self, hit: Hit, ctx: &mut Ctx) {
        match hit {
            Hit::ServerTab(idx) => {
                if idx < self.store.profiles.len() && idx != self.store.active {
                    self.store.active = idx;
                    self.store.save();
                    self.connect_active();
                }
            }
            Hit::AddServer => {
                self.modal = Some(Modal::ConnectInvite {
                    url: TextInput::single("https://"),
                    code: TextInput::single(""),
                    handle: TextInput::single(""),
                    focus: 0,
                    error: None,
                    busy: false,
                });
            }
            Hit::SidebarToggle => {
                self.sidebar_open = !self.sidebar_open;
            }
            Hit::Channel(id) => self.select_channel(id),
            Hit::VoiceChannel(id) => self.join_voice_channel(id),
            Hit::VoiceMute => {
                self.voice_muted = !self.voice_muted;
                self.voice.set_muted(self.voice_muted);
                self.send_voice_state();
            }
            Hit::VoiceDeafen => {
                self.voice_deafened = !self.voice_deafened;
                self.voice.set_deafened(self.voice_deafened);
                self.send_voice_state();
            }
            Hit::VoiceShare => {
                if self.voice.supports_media() {
                    self.voice.toggle_screen_share();
                } else {
                    self.toast = Some("Screen share runs in the WebGPU web client".into());
                }
            }
            Hit::VoiceLeave => self.leave_voice_channel(),
            Hit::Thread(id) => self.select_thread(id),
            Hit::BackToForum => {
                self.active_thread_id = None;
                self.scroll_y = 0.0;
            }
            Hit::NewThread => {
                if let Some(ch_id) = self.active_channel_id.clone() {
                    self.modal = Some(Modal::NewThread {
                        channel_id: ch_id,
                        title: TextInput::single(""),
                        body: TextInput::multi(),
                        focus: 0,
                        error: None,
                    });
                }
            }
            Hit::PairDevice => {
                if let Some(profile) = self.store.active_profile().cloned() {
                    self.modal = Some(Modal::PairCode {
                        info: None,
                        status: "Generating single-use pair code...".into(),
                    });
                    self.net.send(NetCommand::PairDevice {
                        server_url: profile.url,
                        token: profile.access_token,
                        label: format!("pair:{}", profile.handle),
                    });
                }
            }
            Hit::MessageBubble(msg_id) => {
                if let Some(url) = self.renderer.hit_markdown_link(&msg_id, self.cursor) {
                    open_url(&url);
                }
            }
            Hit::ReplyMessage(msg_id) => {
                self.editing_message_id = None;
                self.replying_to = Some(msg_id);
                self.composer_focused = true;
            }
            Hit::EditMessage(msg_id) => {
                if let Some(msg) = self.find_message(&msg_id).cloned() {
                    self.replying_to = None;
                    self.editing_message_id = Some(msg.id);
                    self.composer.set(msg.body);
                    self.composer_focused = true;
                }
            }
            Hit::DeleteMessage(msg_id) => {
                self.net
                    .send(NetCommand::Send(ClientFrame::DeleteMessage {
                        message_id: msg_id,
                    }));
            }
            Hit::CopyMessage(msg_id) => {
                if let Some(msg) = self.find_message(&msg_id) {
                    copy_to_clipboard(&msg.body);
                    self.toast = Some("Copied message text".into());
                }
            }
            Hit::ToggleReaction { message_id, emoji } => {
                self.net
                    .send(NetCommand::Send(ClientFrame::ToggleReaction {
                        message_id,
                        emoji,
                    }));
            }
            Hit::CancelReplyOrEdit => {
                if self.editing_message_id.take().is_some() {
                    self.composer.clear();
                }
                self.replying_to = None;
            }
            Hit::Composer => {
                self.composer_focused = true;
            }
            Hit::AttachFile => self.pick_and_upload_file(),
            Hit::SendMessage => self.send_composer_message(),
            Hit::RemovePendingAttachment(idx) => {
                if idx < self.pending_attachments.len() {
                    self.pending_attachments.remove(idx);
                }
            }
            Hit::ModalBackdrop | Hit::ModalCancel => {
                if self.store.active_profile().is_some() {
                    self.modal = None;
                }
            }
            Hit::ModalField(idx) => {
                if let Some(Modal::ConnectInvite { focus, .. } | Modal::NewThread { focus, .. }) =
                    &mut self.modal
                {
                    *focus = idx;
                }
            }
            Hit::ModalSubmit => self.submit_modal(),
            Hit::ModalCopyUrl => {
                if let Some(Modal::PairCode {
                    info: Some(info),
                    status,
                }) = &mut self.modal
                {
                    copy_to_clipboard(&info.invite_url);
                    *status = "Copied pair link to clipboard".into();
                }
            }
            Hit::ModalCopyCode => {
                if let Some(Modal::PairCode {
                    info: Some(info),
                    status,
                }) = &mut self.modal
                {
                    copy_to_clipboard(&info.code);
                    *status = "Copied raw pair code to clipboard".into();
                }
            }
        }
        ctx.request_redraw();
    }

    fn active_input_mut(&mut self) -> Option<&mut TextInput> {
        let has_stream = self.active_stream_key().is_some();
        if let Some(modal) = &mut self.modal {
            return match modal {
                Modal::ConnectInvite {
                    url,
                    code,
                    handle,
                    focus,
                    ..
                } => match *focus {
                    0 => Some(url),
                    1 => Some(code),
                    _ => Some(handle),
                },
                Modal::NewThread {
                    title, body, focus, ..
                } => match *focus {
                    0 => Some(title),
                    _ => Some(body),
                },
                Modal::PairCode { .. } => None,
            };
        }
        if self.composer_focused && has_stream {
            Some(&mut self.composer)
        } else {
            None
        }
    }

    fn paint_button(
        &mut self,
        layer: &mut Layer,
        hit: Hit,
        rect: Rect,
        label: &str,
        size: f32,
        primary: bool,
        clip: Rect,
    ) {
        let s = (size / 13.0).max(0.8);
        let bg = if self.controls.is_pressed(&hit) {
            if primary { 0x1a4d6e } else { 0x222c3c }
        } else if self.controls.is_hovered(&hit) {
            if primary { 0x2c7cab } else { 0x283447 }
        } else if primary {
            0x22638a
        } else {
            0x1d2533
        };
        layer.rounded(rect, [6.0 * s; 4], color(bg), clip);
        let m = self.renderer.measure_text(label, size, primary);
        let tx = rect.x + (rect.width - m.x) * 0.5;
        let ty = rect.y + (rect.height - m.y) * 0.5;
        self.renderer.label(
            layer,
            label,
            Vec2::new(tx, ty),
            size,
            color(0xeaf1fa),
            primary,
            intersect(rect, clip),
        );
        self.hit_rects.push((hit, intersect(rect, clip)));
    }

    fn paint_field(
        &mut self,
        layer: &mut Layer,
        hit: Hit,
        rect: Rect,
        value: &str,
        placeholder: &str,
        focused: bool,
        size: f32,
        clip: Rect,
    ) {
        let s = (size / 13.5).max(0.8);
        layer.rounded(
            rect,
            [6.0 * s; 4],
            color(if focused { 0x2c78a8 } else { 0x293345 }),
            clip,
        );
        let inner = Rect::new(rect.x + 1.5, rect.y + 1.5, rect.width - 3.0, rect.height - 3.0);
        layer.rounded(inner, [5.0 * s; 4], color(0x0f131a), clip);
        let pad = 10.0 * s;
        let text_clip = intersect(
            Rect::new(
                inner.x + pad,
                inner.y + 4.0,
                inner.width - pad * 2.0,
                inner.height - 8.0,
            ),
            clip,
        );
        let display = if value.is_empty() { placeholder } else { value };
        let fg = if value.is_empty() { 0x627084 } else { 0xe5edf7 };
        let text_y = inner.y
            + if inner.height > size * 2.6 {
                pad * 0.7
            } else {
                (inner.height - size * 1.2) * 0.5
            };
        if inner.height > size * 2.6 {
            self.renderer.wrapped_text(
                layer,
                display,
                Vec2::new(inner.x + pad, text_y),
                (inner.width - pad * 2.0).max(20.0),
                size,
                color(fg),
                false,
                text_clip,
            );
        } else {
            let w = self.renderer.label(
                layer,
                display,
                Vec2::new(inner.x + pad, text_y),
                size,
                color(fg),
                false,
                text_clip,
            );
            if focused {
                let cx = inner.x + pad + if value.is_empty() { 0.0 } else { w } + 1.0;
                layer.rect(
                    Rect::new(cx, text_y, 1.5 * s, size * 1.15),
                    color(0x5ec2f5),
                    text_clip,
                );
            }
        }
        self.hit_rects.push((hit, intersect(rect, clip)));
    }
}

impl ChadApp for VibenetApp {
    fn update(&mut self, ctx: &mut Ctx) {
        self.process_net_events(ctx);
    }

    fn event(&mut self, ctx: &mut Ctx, event: &WindowEvent) {
        match event {
            WindowEvent::CloseRequested => ctx.exit(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::PointerMoved { position, .. } => {
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                let hit = hit_test(&self.hit_rects, self.cursor);
                if hit != self.controls.hovered {
                    self.controls.move_pointer(hit);
                    ctx.request_redraw();
                }
            }
            WindowEvent::PointerLeft { .. } => {
                self.controls.move_pointer(None);
                ctx.request_redraw();
            }
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                position,
                button: ButtonSource::Mouse(MouseButton::Left),
                ..
            } => {
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                let hit = hit_test(&self.hit_rects, self.cursor);
                self.controls.press(hit);
                ctx.request_redraw();
            }
            WindowEvent::PointerButton {
                state: ElementState::Released,
                position,
                button: ButtonSource::Mouse(MouseButton::Left),
                ..
            } => {
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                let hit = hit_test(&self.hit_rects, self.cursor);
                if let Some(activated) = self.controls.release(hit) {
                    self.activate_hit(activated, ctx);
                } else {
                    ctx.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 48.0,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32,
                    _ => 0.0,
                };
                let scale = ctx.scale_factor() as f32;
                let show_rail = !cfg!(target_arch = "wasm32");
                let layout =
                    Layout::compute(ctx.size(), scale, show_rail, self.sidebar_open, 68.0 * scale);
                if contains(layout.sidebar, self.cursor) {
                    self.sidebar_scroll = (self.sidebar_scroll - dy).max(0.0);
                } else if contains(layout.body, self.cursor) {
                    self.scroll_y = (self.scroll_y - dy).max(0.0);
                    if dy > 0.0 {
                        self.stick_to_bottom = false;
                    }
                }
                ctx.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                let shift = self.modifiers.shift_key();
                let ctrl = self.modifiers.control_key() || self.modifiers.meta_key();

                if event.logical_key == Key::Named(NamedKey::Escape) {
                    if self.modal.is_some() && self.store.active_profile().is_some() {
                        self.modal = None;
                        ctx.request_redraw();
                    } else if self.replying_to.is_some() || self.editing_message_id.is_some() {
                        if self.editing_message_id.take().is_some() {
                            self.composer.clear();
                        }
                        self.replying_to = None;
                        ctx.request_redraw();
                    }
                    return;
                }

                if event.logical_key == Key::Named(NamedKey::Tab) {
                    if let Some(Modal::ConnectInvite { focus, .. }) = &mut self.modal {
                        *focus = (*focus + 1) % 3;
                        ctx.request_redraw();
                        return;
                    }
                    if let Some(Modal::NewThread { focus, .. }) = &mut self.modal {
                        *focus = (*focus + 1) % 2;
                        ctx.request_redraw();
                        return;
                    }
                }

                if ctrl {
                    let is_v = matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
                        || matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV));
                    let is_a = matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("a"))
                        || matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyA));
                    if is_v {
                        if self.modal.is_none() && self.active_stream_key().is_some() {
                            if let Some(png_bytes) = read_clipboard_png() {
                                if let Some(profile) = self.store.active_profile().cloned() {
                                    self.net.send(NetCommand::UploadAttachment {
                                        server_url: profile.url,
                                        token: profile.access_token,
                                        filename: "paste.png".into(),
                                        mime: "image/png".into(),
                                        bytes: png_bytes,
                                    });
                                    self.toast = Some("Uploading pasted image...".into());
                                    ctx.request_redraw();
                                    return;
                                }
                            }
                        }
                        if let Some(clip_text) = read_from_clipboard() {
                            if let Some(inp) = self.active_input_mut() {
                                inp.insert(&clip_text);
                                ctx.request_redraw();
                            }
                        }
                        return;
                    }
                    if is_a {
                        if let Some(inp) = self.active_input_mut() {
                            inp.clear();
                            ctx.request_redraw();
                        }
                        return;
                    }
                }

                match &event.logical_key {
                    Key::Named(NamedKey::Enter) => {
                        if self.modal.is_some() {
                            if let Some(Modal::NewThread { body, focus: 1, .. }) = &mut self.modal {
                                if shift {
                                    body.insert("\n");
                                    ctx.request_redraw();
                                    return;
                                }
                            }
                            self.submit_modal();
                        } else if shift {
                            if let Some(inp) = self.active_input_mut() {
                                inp.insert("\n");
                            }
                        } else {
                            self.send_composer_message();
                        }
                        ctx.request_redraw();
                    }
                    Key::Named(NamedKey::Backspace) => {
                        if let Some(inp) = self.active_input_mut() {
                            inp.backspace();
                            ctx.request_redraw();
                        }
                    }
                    Key::Named(NamedKey::Delete) => {
                        if let Some(inp) = self.active_input_mut() {
                            inp.delete();
                            ctx.request_redraw();
                        }
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        if let Some(inp) = self.active_input_mut() {
                            inp.move_left();
                            ctx.request_redraw();
                        }
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        if let Some(inp) = self.active_input_mut() {
                            inp.move_right();
                            ctx.request_redraw();
                        }
                    }
                    Key::Named(NamedKey::Home) => {
                        if let Some(inp) = self.active_input_mut() {
                            inp.move_home();
                            ctx.request_redraw();
                        }
                    }
                    Key::Named(NamedKey::End) => {
                        if let Some(inp) = self.active_input_mut() {
                            inp.move_end();
                            ctx.request_redraw();
                        }
                    }
                    _ => {
                        if !ctrl {
                            if let Some(txt) = &event.text {
                                let in_composer = self.modal.is_none() && self.composer_focused;
                                if let Some(inp) = self.active_input_mut() {
                                    inp.insert(txt);
                                    if in_composer {
                                        self.maybe_send_typing();
                                    }
                                    ctx.request_redraw();
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn frame(&mut self, ctx: &mut Ctx, view: &wgpu::TextureView) {
        self.process_net_events(ctx);
        self.hit_rects.clear();

        let now = Utc::now().timestamp();
        self.typing_until.retain(|_, exp| *exp > now);

        let scale = ctx.scale_factor() as f32;
        let show_rail = !cfg!(target_arch = "wasm32");
        let lines = self.composer.text.lines().count().max(1).min(5) as f32;
        let pending_h = if self.pending_attachments.is_empty() {
            0.0
        } else {
            28.0 * scale
        };
        let banner_h = if self.replying_to.is_some() || self.editing_message_id.is_some() {
            24.0 * scale
        } else {
            0.0
        };
        let active_typers: Vec<String> = if let Some(key) = self.active_stream_key() {
            self.typing_until
                .keys()
                .filter(|(k, _)| *k == key)
                .filter_map(|(_, mid)| self.members.get(mid).map(|m| m.handle.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let typing_h = if active_typers.is_empty() { 0.0 } else { 18.0 * scale };
        let has_stream = self.active_stream_key().is_some();
        let composer_h = if has_stream {
            (42.0 + lines * 18.0) * scale + pending_h + banner_h + typing_h
        } else {
            0.0
        };
        let layout = Layout::compute(ctx.size(), scale, show_rail, self.sidebar_open, composer_h);
        let s = layout.scale;

        let mut layer = Layer::default();

        // 1. Server rail (native multi-server)
        if layout.rail.width > 0.0 {
            layer.rect(layout.rail, color(0x0b0e14), layout.screen);
            let mut y = 12.0 * s;
            for (idx, prof) in self.store.profiles.iter().enumerate() {
                let rect = Rect::new(layout.rail.x + 8.0 * s, y, 38.0 * s, 38.0 * s);
                let active = idx == self.store.active;
                if active {
                    layer.rounded(
                        Rect::new(layout.rail.x, rect.y + 7.0 * s, 3.0 * s, 24.0 * s),
                        [2.0 * s; 4],
                        color(0x5ec2f5),
                        layout.rail,
                    );
                }
                let bg = if active {
                    0x256b96
                } else if self.controls.is_hovered(&Hit::ServerTab(idx)) {
                    0x222b3a
                } else {
                    0x171d27
                };
                layer.rounded(rect, [11.0 * s; 4], color(bg), layout.rail);
                let glyph: String = prof
                    .name
                    .chars()
                    .find(|c| c.is_ascii_alphanumeric())
                    .unwrap_or('V')
                    .to_ascii_uppercase()
                    .to_string();
                let m = self.renderer.measure_text(&glyph, 16.0 * s, true);
                self.renderer.label(
                    &mut layer,
                    &glyph,
                    Vec2::new(
                        rect.x + (rect.width - m.x) * 0.5,
                        rect.y + (rect.height - m.y) * 0.5,
                    ),
                    16.0 * s,
                    color(0xf0f5fc),
                    true,
                    layout.rail,
                );
                self.hit_rects.push((Hit::ServerTab(idx), rect));
                y += 46.0 * s;
            }
            let add_rect = Rect::new(layout.rail.x + 8.0 * s, y, 38.0 * s, 38.0 * s);
            self.paint_button(
                &mut layer,
                Hit::AddServer,
                add_rect,
                "+",
                18.0 * s,
                false,
                layout.rail,
            );
            layer.rect(
                Rect::new(
                    layout.rail.x + layout.rail.width - 1.0,
                    0.0,
                    1.0,
                    layout.rail.height,
                ),
                color(0x1f2735),
                layout.screen,
            );
        }

        // 2. Main pane background + header
        layer.rect(
            Rect::new(layout.header.x, 0.0, layout.header.width, layout.screen.height),
            color(0x161c26),
            layout.screen,
        );
        layer.rect(layout.header, color(0x121720), layout.screen);
        layer.rect(
            Rect::new(
                layout.header.x,
                layout.header.y + layout.header.height - 1.0,
                layout.header.width,
                1.0,
            ),
            color(0x232c3b),
            layout.screen,
        );

        let mut hx = layout.header.x + 14.0 * s;
        if layout.compact {
            let toggle = Rect::new(hx, layout.header.y + 8.0 * s, 32.0 * s, 32.0 * s);
            self.paint_button(
                &mut layer,
                Hit::SidebarToggle,
                toggle,
                "=",
                15.0 * s,
                false,
                layout.header,
            );
            hx += 40.0 * s;
        }

        let active_ch = self.active_channel().cloned();
        let active_th = active_ch.as_ref().and_then(|ch| {
            let tid = self.active_thread_id.as_deref()?;
            self.threads
                .get(&ch.id)?
                .iter()
                .find(|t| t.id == tid)
                .cloned()
        });

        if active_th.is_some() {
            let back = Rect::new(hx, layout.header.y + 9.0 * s, 72.0 * s, 30.0 * s);
            self.paint_button(
                &mut layer,
                Hit::BackToForum,
                back,
                "< Forum",
                12.5 * s,
                false,
                layout.header,
            );
            hx += 82.0 * s;
        }

        let header_title = match (&active_ch, &active_th) {
            (Some(ch), Some(th)) => format!("forum/{}  /  {}", ch.name, th.title),
            (Some(ch), None) if ch.kind == ChannelKind::Forum => format!("forum/{}", ch.name),
            (Some(ch), None) => format!("#{}", ch.name),
            _ => "Vibenet".into(),
        };
        let title_w = self.renderer.label(
            &mut layer,
            &header_title,
            Vec2::new(hx, layout.header.y + 14.0 * s),
            15.5 * s,
            color(0xeaf1fa),
            true,
            layout.header,
        );
        if let Some(ch) = &active_ch {
            if active_th.is_none() && !ch.topic.is_empty() {
                self.renderer.label(
                    &mut layer,
                    &ch.topic,
                    Vec2::new(hx + title_w + 14.0 * s, layout.header.y + 16.0 * s),
                    12.5 * s,
                    color(0x7c8aa0),
                    false,
                    layout.header,
                );
            }
        }

        let mut rx = layout.header.x + layout.header.width - 14.0 * s;
        let pill_color = if self.connected { 0x57c985 } else { 0xd9736c };
        let status_label = if self.connected {
            self.self_member
                .as_ref()
                .map(|m| m.handle.as_str())
                .unwrap_or("online")
        } else {
            "offline"
        };
        let sm = self.renderer.measure_text(status_label, 12.0 * s, false);
        rx -= sm.x + 22.0 * s;
        layer.rounded(
            Rect::new(rx, layout.header.y + 18.0 * s, 9.0 * s, 9.0 * s),
            [4.5 * s; 4],
            color(pill_color),
            layout.header,
        );
        self.renderer.label(
            &mut layer,
            status_label,
            Vec2::new(rx + 14.0 * s, layout.header.y + 15.5 * s),
            12.0 * s,
            color(0x9fb0c7),
            false,
            layout.header,
        );

        if active_ch
            .as_ref()
            .is_some_and(|c| c.kind == ChannelKind::Forum)
            && active_th.is_none()
        {
            let btn_w = 108.0 * s;
            rx -= btn_w + 12.0 * s;
            let btn = Rect::new(rx, layout.header.y + 9.0 * s, btn_w, 30.0 * s);
            self.paint_button(
                &mut layer,
                Hit::NewThread,
                btn,
                "+ New Thread",
                12.5 * s,
                true,
                layout.header,
            );
        }

        // 3. Body: Forum thread list OR Chat bubbles transcript
        let body = layout.body;
        let show_forum_list = active_ch
            .as_ref()
            .is_some_and(|c| c.kind == ChannelKind::Forum)
            && active_th.is_none();

        if show_forum_list {
            let ch_id = active_ch.as_ref().unwrap().id.clone();
            let threads = self.threads.get(&ch_id).cloned().unwrap_or_default();
            let pad = 16.0 * s;
            let card_w = (body.width - pad * 2.0).max(100.0);
            let card_h = 72.0 * s;
            let gap = 10.0 * s;
            let total_h = pad * 2.0 + threads.len() as f32 * (card_h + gap);
            let max_scroll = (total_h - body.height).max(0.0);
            self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);

            if threads.is_empty() {
                self.renderer.label(
                    &mut layer,
                    "No forum threads yet. Click '+ New Thread' to start one.",
                    Vec2::new(body.x + pad, body.y + pad),
                    14.0 * s,
                    color(0x7c8aa0),
                    false,
                    body,
                );
            } else {
                let mut y = body.y + pad - self.scroll_y;
                for th in &threads {
                    let rect = Rect::new(body.x + pad, y, card_w, card_h);
                    if rect.y + rect.height >= body.y && rect.y <= body.y + body.height {
                        let hit = Hit::Thread(th.id.clone());
                        let hovered = self.controls.is_hovered(&hit);
                        layer.rounded(
                            rect,
                            [10.0 * s; 4],
                            color(if hovered { 0x2c3c52 } else { 0x232d3d }),
                            body,
                        );
                        let inner = Rect::new(
                            rect.x + 1.0,
                            rect.y + 1.0,
                            rect.width - 2.0,
                            rect.height - 2.0,
                        );
                        layer.rounded(
                            inner,
                            [9.0 * s; 4],
                            color(if hovered { 0x202a39 } else { 0x1a2230 }),
                            body,
                        );
                        self.renderer.label(
                            &mut layer,
                            &th.title,
                            Vec2::new(rect.x + 16.0 * s, rect.y + 13.0 * s),
                            15.0 * s,
                            color(0xedf4fc),
                            true,
                            intersect(rect, body),
                        );
                        let author = self
                            .members
                            .get(&th.author_id)
                            .map(|m| m.handle.as_str())
                            .unwrap_or("unknown");
                        let replies = th.message_count.saturating_sub(1);
                        let meta = format!(
                            "by @{}   {} {}   {}",
                            author,
                            replies,
                            if replies == 1 { "reply" } else { "replies" },
                            fmt_ts(th.last_message_at)
                        );
                        self.renderer.label(
                            &mut layer,
                            &meta,
                            Vec2::new(rect.x + 16.0 * s, rect.y + 41.0 * s),
                            12.0 * s,
                            color(0x8899b0),
                            false,
                            intersect(rect, body),
                        );
                        self.hit_rects.push((hit, intersect(rect, body)));
                    }
                    y += card_h + gap;
                }
            }
        } else if let Some(stream_key) = self.active_stream_key() {
            let messages = self.messages.get(&stream_key).cloned().unwrap_or_default();
            let self_id = self
                .self_member
                .as_ref()
                .map(|m| m.id.clone())
                .unwrap_or_default();
            let hovered_msg = self.hovered_message_id().map(str::to_owned);
            let pad_x = 18.0 * s;
            let pad_y = 14.0 * s;
            let avatar_d = 30.0 * s;
            let avatar_gap = 10.0 * s;
            let max_bubble_w = ((body.width - pad_x * 2.0 - avatar_d - avatar_gap) * 0.78)
                .clamp(200.0 * s, 700.0 * s);
            let font_px = 14.5 * s;

            let by_id: HashMap<&str, &Message> =
                messages.iter().map(|m| (m.id.as_str(), m)).collect();

            let mut layouts: Vec<(f32, bool, bool, bool, bool)> = Vec::with_capacity(messages.len());
            let mut total_h = pad_y * 2.0;
            for (idx, msg) in messages.iter().enumerate() {
                let has_reply = msg.reply_to.is_some();
                let grouped = idx > 0
                    && !has_reply
                    && messages[idx - 1].author_id == msg.author_id
                    && (msg.created_at - messages[idx - 1].created_at) < 300;
                let is_self = msg.author_id == self_id;
                let is_bot = self
                    .members
                    .get(&msg.author_id)
                    .is_some_and(|m| m.kind == MemberKind::Bot);

                let inner_w = max_bubble_w - 28.0 * s;
                let reply_h = if has_reply { 22.0 * s } else { 0.0 };
                let head_h = if grouped { 0.0 } else { 22.0 * s };
                let md_h = if msg.body.trim().is_empty() {
                    0.0
                } else {
                    self.renderer
                        .markdown_height(&msg.id, &msg.body, inner_w, font_px, is_self)
                };
                let mut att_h = 0.0;
                for att in &msg.attachments {
                    if att.is_image() {
                        if let Some((iw, ih)) = self.renderer.image_size(&att.id) {
                            let scale_img =
                                (inner_w / iw as f32).min((240.0 * s) / ih as f32).min(1.0);
                            att_h += ih as f32 * scale_img + 8.0 * s;
                        } else {
                            att_h += 28.0 * s;
                        }
                    } else {
                        att_h += 28.0 * s;
                    }
                }
                let react_h = if msg.reactions.is_empty() {
                    0.0
                } else {
                    26.0 * s
                };
                let bubble_h = reply_h + head_h + md_h + att_h + react_h + 18.0 * s;
                let gap = if grouped { 4.0 * s } else { 11.0 * s };
                total_h += bubble_h + gap;
                layouts.push((bubble_h, grouped, is_self, is_bot, has_reply));
            }

            let max_scroll = (total_h - body.height).max(0.0);
            if self.stick_to_bottom {
                self.scroll_y = max_scroll;
            } else {
                self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
            }

            if messages.is_empty() {
                self.renderer.label(
                    &mut layer,
                    "No messages yet. Say hello below.",
                    Vec2::new(body.x + pad_x, body.y + pad_y),
                    14.0 * s,
                    color(0x7c8aa0),
                    false,
                    body,
                );
            } else {
                let mut y = body.y + pad_y - self.scroll_y;
                for (msg, (bubble_h, grouped, is_self, is_bot, has_reply)) in
                    messages.iter().zip(layouts)
                {
                    let gap = if grouped { 4.0 * s } else { 11.0 * s };
                    let bx = if is_self {
                        body.x + body.width - pad_x - avatar_d - avatar_gap - max_bubble_w
                    } else {
                        body.x + pad_x + avatar_d + avatar_gap
                    };
                    let rect = Rect::new(bx, y, max_bubble_w, bubble_h);

                    if rect.y + rect.height >= body.y && rect.y <= body.y + body.height {
                        let author_name = self
                            .members
                            .get(&msg.author_id)
                            .map(|m| m.handle.clone())
                            .unwrap_or_else(|| "member".into());

                        // Avatar monogram circle for non-grouped messages
                        if !grouped {
                            let ax = if is_self {
                                rect.x + rect.width + avatar_gap
                            } else {
                                body.x + pad_x
                            };
                            let av_rect = Rect::new(ax, rect.y + 2.0 * s, avatar_d, avatar_d);
                            let av_bg = if is_bot {
                                0x5c4bb0
                            } else {
                                avatar_color(&author_name)
                            };
                            layer.rounded(av_rect, [avatar_d * 0.5; 4], color(av_bg), body);
                            let init: String = author_name
                                .chars()
                                .find(|c| c.is_ascii_alphanumeric())
                                .unwrap_or('?')
                                .to_ascii_uppercase()
                                .to_string();
                            let im = self.renderer.measure_text(&init, 13.5 * s, true);
                            self.renderer.label(
                                &mut layer,
                                &init,
                                Vec2::new(
                                    av_rect.x + (av_rect.width - im.x) * 0.5,
                                    av_rect.y + (av_rect.height - im.y) * 0.5,
                                ),
                                13.5 * s,
                                color(0xf5f8fd),
                                true,
                                body,
                            );
                        }

                        // Subtle border + rounded bubble fill
                        let border_col = if is_self {
                            0x235470
                        } else if is_bot {
                            0x3a3261
                        } else {
                            0x283345
                        };
                        let bg = if is_self {
                            0x17394d
                        } else if is_bot {
                            0x221d38
                        } else {
                            0x1c2432
                        };
                        let corners = if is_self {
                            [14.0 * s, 14.0 * s, 4.0 * s, 14.0 * s]
                        } else {
                            [14.0 * s, 14.0 * s, 14.0 * s, 4.0 * s]
                        };
                        layer.rounded(rect, corners, color(border_col), body);
                        let inner_rect = Rect::new(
                            rect.x + 1.0,
                            rect.y + 1.0,
                            rect.width - 2.0,
                            rect.height - 2.0,
                        );
                        layer.rounded(inner_rect, corners, color(bg), body);
                        self.hit_rects
                            .push((Hit::MessageBubble(msg.id.clone()), intersect(rect, body)));

                        let ix = rect.x + 14.0 * s;
                        let iw = rect.width - 28.0 * s;
                        let mut cy = rect.y + 9.0 * s;

                        // Reply quote strip
                        if has_reply {
                            let quote_text = msg
                                .reply_to
                                .as_deref()
                                .and_then(|rid| by_id.get(rid).copied())
                                .map(|orig| {
                                    let who = self
                                        .members
                                        .get(&orig.author_id)
                                        .map(|m| m.handle.as_str())
                                        .unwrap_or("member");
                                    let flat = orig.body.replace('\n', " ");
                                    let mut chars = flat.chars();
                                    let snip: String = chars.by_ref().take(60).collect();
                                    let dots = if chars.next().is_some() { "..." } else { "" };
                                    format!("@{who}: {snip}{dots}")
                                })
                                .unwrap_or_else(|| "Replying to earlier message".into());
                            layer.rounded(
                                Rect::new(ix, cy, 3.0 * s, 16.0 * s),
                                [1.5 * s; 4],
                                color(0x5ec2f5),
                                body,
                            );
                            self.renderer.label(
                                &mut layer,
                                &quote_text,
                                Vec2::new(ix + 8.0 * s, cy + 1.0 * s),
                                11.5 * s,
                                color(0x90a8c4),
                                false,
                                intersect(Rect::new(ix, cy, iw, 18.0 * s), body),
                            );
                            cy += 22.0 * s;
                        }

                        if !grouped {
                            let name_color = if is_self {
                                0x8fd4f8
                            } else if is_bot {
                                0xc6b3ff
                            } else {
                                0xdfe9f5
                            };
                            let nw = self.renderer.label(
                                &mut layer,
                                &author_name,
                                Vec2::new(ix, cy),
                                12.5 * s,
                                color(name_color),
                                true,
                                body,
                            );
                            let mut mx = ix + nw + 8.0 * s;
                            if is_bot {
                                let pill = Rect::new(mx, cy - 1.0 * s, 32.0 * s, 16.0 * s);
                                layer.rounded(pill, [4.0 * s; 4], color(0x52429c), body);
                                self.renderer.label(
                                    &mut layer,
                                    "BOT",
                                    Vec2::new(pill.x + 5.0 * s, pill.y + 2.0 * s),
                                    10.0 * s,
                                    color(0xf0ebff),
                                    true,
                                    body,
                                );
                                mx += 38.0 * s;
                            }
                            let ts = if msg.edited_at.is_some() {
                                format!("{} (edited)", fmt_ts(msg.created_at))
                            } else {
                                fmt_ts(msg.created_at)
                            };
                            self.renderer.label(
                                &mut layer,
                                &ts,
                                Vec2::new(mx, cy + 1.0 * s),
                                11.0 * s,
                                color(0x7c8fa6),
                                false,
                                body,
                            );
                            cy += 22.0 * s;
                        }

                        if !msg.body.trim().is_empty() {
                            let md_h = self.renderer.paint_markdown(
                                &mut layer,
                                &msg.id,
                                &msg.body,
                                Vec2::new(ix, cy),
                                iw,
                                font_px,
                                is_self,
                                body,
                            );
                            cy += md_h + 4.0 * s;
                        }

                        for att in &msg.attachments {
                            if att.is_image() {
                                if let Some((imw, imh)) = self.renderer.image_size(&att.id) {
                                    let sc = (iw / imw as f32)
                                        .min((240.0 * s) / imh as f32)
                                        .min(1.0);
                                    let draw_w = imw as f32 * sc;
                                    let draw_h = imh as f32 * sc;
                                    layer.image(
                                        att.id.clone(),
                                        Rect::new(ix, cy, draw_w, draw_h),
                                        body,
                                    );
                                    cy += draw_h + 8.0 * s;
                                    continue;
                                }
                            }
                            let chip = Rect::new(ix, cy, iw.min(280.0 * s), 22.0 * s);
                            layer.rounded(chip, [5.0 * s; 4], color(0x131922), body);
                            let chip_text = format!("{} ({} B)", att.filename, att.size);
                            self.renderer.label(
                                &mut layer,
                                &chip_text,
                                Vec2::new(chip.x + 8.0 * s, chip.y + 4.0 * s),
                                11.5 * s,
                                color(0x9fc5e8),
                                false,
                                intersect(chip, body),
                            );
                            cy += 28.0 * s;
                        }

                        // Reaction pills
                        if !msg.reactions.is_empty() {
                            let mut rx_pos = ix;
                            for grp in &msg.reactions {
                                let mine = grp.member_ids.iter().any(|id| id == &self_id);
                                let text = format!("{} {}", grp.emoji, grp.member_ids.len());
                                let w = self.renderer.measure_text(&text, 11.0 * s, mine).x
                                    + 14.0 * s;
                                let pill = Rect::new(rx_pos, cy + 2.0 * s, w, 20.0 * s);
                                let hit = Hit::ToggleReaction {
                                    message_id: msg.id.clone(),
                                    emoji: grp.emoji.clone(),
                                };
                                let pill_bg = if mine {
                                    0x214f70
                                } else if self.controls.is_hovered(&hit) {
                                    0x273345
                                } else {
                                    0x141b25
                                };
                                layer.rounded(pill, [10.0 * s; 4], color(pill_bg), body);
                                self.renderer.label(
                                    &mut layer,
                                    &text,
                                    Vec2::new(pill.x + 7.0 * s, pill.y + 3.5 * s),
                                    11.0 * s,
                                    color(if mine { 0xc9e9ff } else { 0x9eb0c7 }),
                                    mine,
                                    intersect(pill, body),
                                );
                                self.hit_rects.push((hit, intersect(pill, body)));
                                rx_pos += w + 6.0 * s;
                            }
                        }

                        // Hover action toolbar (Reply / Quick React / Copy / Edit / Del)
                        if hovered_msg.as_deref() == Some(msg.id.as_str()) {
                            let mut actions: Vec<(Hit, &str)> = vec![
                                (Hit::ReplyMessage(msg.id.clone()), "Reply"),
                                (
                                    Hit::ToggleReaction {
                                        message_id: msg.id.clone(),
                                        emoji: QUICK_REACTIONS[0].into(),
                                    },
                                    "+1",
                                ),
                                (
                                    Hit::ToggleReaction {
                                        message_id: msg.id.clone(),
                                        emoji: QUICK_REACTIONS[1].into(),
                                    },
                                    "fire",
                                ),
                                (Hit::CopyMessage(msg.id.clone()), "Copy"),
                            ];
                            if is_self {
                                actions.push((Hit::EditMessage(msg.id.clone()), "Edit"));
                                actions.push((Hit::DeleteMessage(msg.id.clone()), "Del"));
                            }
                            let bar_h = 22.0 * s;
                            let mut total_w = 6.0 * s;
                            let widths: Vec<f32> = actions
                                .iter()
                                .map(|(_, lbl)| {
                                    let w =
                                        self.renderer.measure_text(lbl, 10.5 * s, false).x + 12.0 * s;
                                    total_w += w + 3.0 * s;
                                    w
                                })
                                .collect();
                            let bar = Rect::new(
                                rect.x + rect.width - total_w - 6.0 * s,
                                (rect.y + 4.0 * s).max(body.y + 2.0),
                                total_w,
                                bar_h,
                            );
                            layer.rounded(bar, [6.0 * s; 4], color(0x10151e), body);
                            let mut ax = bar.x + 3.0 * s;
                            for ((hit, lbl), w) in actions.into_iter().zip(widths) {
                                let br = Rect::new(ax, bar.y + 2.0 * s, w, bar_h - 4.0 * s);
                                let bg = if self.controls.is_hovered(&hit) {
                                    0x273549
                                } else {
                                    0x171f2b
                                };
                                layer.rounded(br, [4.0 * s; 4], color(bg), body);
                                self.renderer.label(
                                    &mut layer,
                                    lbl,
                                    Vec2::new(br.x + 6.0 * s, br.y + 2.5 * s),
                                    10.5 * s,
                                    color(0xd8e6f7),
                                    false,
                                    intersect(br, body),
                                );
                                self.hit_rects.push((hit, intersect(br, body)));
                                ax += w + 3.0 * s;
                            }
                        }
                    }

                    y += bubble_h + gap;
                }

                // Subtle vertical scrollbar thumb
                if max_scroll > 1.0 {
                    let frac = (body.height / total_h).clamp(0.08, 1.0);
                    let thumb_h = body.height * frac;
                    let thumb_y = body.y + (self.scroll_y / max_scroll) * (body.height - thumb_h);
                    layer.rounded(
                        Rect::new(body.x + body.width - 7.0 * s, thumb_y + 2.0, 4.0 * s, (thumb_h - 4.0).max(16.0)),
                        [2.0 * s; 4],
                        color(0x2f3c4f),
                        body,
                    );
                }
            }
        }

        // 4. Composer bar (typing indicator + reply/edit banner + pending attachments + input)
        layer.rect(layout.composer, color(0x121720), layout.screen);
        layer.rect(
            Rect::new(layout.composer.x, layout.composer.y, layout.composer.width, 1.0),
            color(0x232c3b),
            layout.screen,
        );
        if self.active_stream_key().is_some() {
            let mut cy = layout.composer.y + 6.0 * s;
            if !active_typers.is_empty() {
                let text = if active_typers.len() == 1 {
                    format!("{} is typing...", active_typers[0])
                } else {
                    format!("{} are typing...", active_typers.join(", "))
                };
                self.renderer.label(
                    &mut layer,
                    &text,
                    Vec2::new(layout.composer.x + 16.0 * s, cy),
                    11.0 * s,
                    color(0x7ca7cc),
                    false,
                    layout.composer,
                );
                cy += 18.0 * s;
            }
            if self.replying_to.is_some() || self.editing_message_id.is_some() {
                let banner_text = if self.editing_message_id.is_some() {
                    "Editing message (Esc to cancel)".to_owned()
                } else if let Some(rid) = self.replying_to.as_deref() {
                    let who = self
                        .find_message(rid)
                        .and_then(|m| self.members.get(&m.author_id))
                        .map(|m| m.handle.as_str())
                        .unwrap_or("message");
                    format!("Replying to @{who}")
                } else {
                    String::new()
                };
                self.renderer.label(
                    &mut layer,
                    &banner_text,
                    Vec2::new(layout.composer.x + 16.0 * s, cy + 2.0 * s),
                    11.5 * s,
                    color(0x88c8f5),
                    true,
                    layout.composer,
                );
                let cancel_r = Rect::new(
                    layout.composer.x + layout.composer.width - 74.0 * s,
                    cy,
                    60.0 * s,
                    19.0 * s,
                );
                self.paint_button(
                    &mut layer,
                    Hit::CancelReplyOrEdit,
                    cancel_r,
                    "Cancel",
                    10.5 * s,
                    false,
                    layout.composer,
                );
                cy += 24.0 * s;
            }
            if !self.pending_attachments.is_empty() {
                let mut cx = layout.composer.x + 14.0 * s;
                for (i, att) in self.pending_attachments.clone().iter().enumerate() {
                    let chip_text = format!("{} [x]", att.filename);
                    let w = self.renderer.measure_text(&chip_text, 11.5 * s, false).x + 14.0 * s;
                    let r = Rect::new(cx, cy, w, 22.0 * s);
                    layer.rounded(r, [5.0 * s; 4], color(0x203245), layout.composer);
                    self.renderer.label(
                        &mut layer,
                        &chip_text,
                        Vec2::new(r.x + 7.0 * s, r.y + 4.0 * s),
                        11.5 * s,
                        color(0xcfe4fa),
                        false,
                        layout.composer,
                    );
                    self.hit_rects.push((Hit::RemovePendingAttachment(i), r));
                    cx += w + 8.0 * s;
                }
                cy += 26.0 * s;
            }
            let row_h = (layout.composer.y + layout.composer.height - cy - 8.0 * s).max(34.0 * s);
            let attach_rect =
                Rect::new(layout.composer.x + 12.0 * s, cy, 34.0 * s, row_h.min(36.0 * s));
            self.paint_button(
                &mut layer,
                Hit::AttachFile,
                attach_rect,
                "+",
                17.0 * s,
                false,
                layout.composer,
            );

            let send_w = 68.0 * s;
            let send_rect = Rect::new(
                layout.composer.x + layout.composer.width - send_w - 12.0 * s,
                cy,
                send_w,
                row_h.min(36.0 * s),
            );
            let field_x = attach_rect.x + attach_rect.width + 8.0 * s;
            let field_w = (send_rect.x - field_x - 8.0 * s).max(60.0);
            let field_rect = Rect::new(field_x, cy, field_w, row_h);
            let text_snapshot = self.composer.text.clone();
            let send_label = if self.editing_message_id.is_some() {
                "Save"
            } else {
                "Send"
            };
            self.paint_field(
                &mut layer,
                Hit::Composer,
                field_rect,
                &text_snapshot,
                "Message (Markdown, Shift+Enter newline, Ctrl+V image)...",
                self.composer_focused && self.modal.is_none(),
                13.5 * s,
                layout.composer,
            );
            self.paint_button(
                &mut layer,
                Hit::SendMessage,
                send_rect,
                send_label,
                13.0 * s,
                true,
                layout.composer,
            );
        } else if let Some(toast) = &self.toast {
            self.renderer.label(
                &mut layer,
                toast,
                Vec2::new(layout.composer.x + 16.0 * s, layout.composer.y + 18.0 * s),
                12.5 * s,
                color(0x9fb0c7),
                false,
                layout.composer,
            );
        }

        // 5. Sidebar (Channels + Forums + Voice + Members + Voice Bar + Pair footer)
        if layout.sidebar.width > 0.0 {
            if layout.compact {
                layer.above();
            }
            let sb = layout.sidebar;
            layer.rect(sb, color(0x131821), layout.screen);
            layer.rect(
                Rect::new(sb.x + sb.width - 1.0, sb.y, 1.0, sb.height),
                color(0x232c3b),
                layout.screen,
            );

            let srv_title = self
                .store
                .active_profile()
                .map(|p| p.name.as_str())
                .unwrap_or("Vibenet");
            self.renderer.label(
                &mut layer,
                srv_title,
                Vec2::new(sb.x + 14.0 * s, sb.y + 15.0 * s),
                15.0 * s,
                color(0xeaf1fa),
                true,
                sb,
            );
            layer.rect(
                Rect::new(sb.x, sb.y + 47.0 * s, sb.width, 1.0),
                color(0x232c3b),
                sb,
            );

            let voice_bar_h = if self.active_voice_channel_id.is_some() {
                72.0 * s
            } else {
                0.0
            };
            let footer_h = 46.0 * s + voice_bar_h;
            let list_clip = Rect::new(
                sb.x,
                sb.y + 48.0 * s,
                sb.width,
                (sb.height - 48.0 * s - footer_h).max(1.0),
            );
            let mut y = list_clip.y + 10.0 * s - self.sidebar_scroll;

            // Text channels
            self.renderer.label(
                &mut layer,
                "TEXT CHANNELS",
                Vec2::new(sb.x + 14.0 * s, y),
                10.5 * s,
                color(0x6d7d94),
                true,
                list_clip,
            );
            y += 20.0 * s;

            let channels_clone = self.channels.clone();
            for ch in channels_clone.iter().filter(|c| c.kind == ChannelKind::Text) {
                let r = Rect::new(sb.x + 8.0 * s, y, sb.width - 16.0 * s, 30.0 * s);
                let active = self.active_channel_id.as_deref() == Some(ch.id.as_str());
                let unread = self.unread_counts.get(&ch.id).copied().unwrap_or(0);
                let mentions = self.mention_counts.get(&ch.id).copied().unwrap_or(0);
                let hit = Hit::Channel(ch.id.clone());
                if active || self.controls.is_hovered(&hit) {
                    layer.rounded(
                        r,
                        [6.0 * s; 4],
                        color(if active { 0x223347 } else { 0x1b2330 }),
                        list_clip,
                    );
                }
                self.renderer.label(
                    &mut layer,
                    &format!("# {}", ch.name),
                    Vec2::new(r.x + 10.0 * s, r.y + 7.0 * s),
                    13.5 * s,
                    color(if active || unread > 0 { 0xf0f6ff } else { 0x9aa9be }),
                    active || unread > 0,
                    intersect(r, list_clip),
                );
                if mentions > 0 || unread > 0 {
                    let badge = if mentions > 0 {
                        format!("@{mentions}")
                    } else {
                        unread.to_string()
                    };
                    let bw = self.renderer.measure_text(&badge, 10.5 * s, true).x + 10.0 * s;
                    let br = Rect::new(r.x + r.width - bw - 6.0 * s, r.y + 6.0 * s, bw, 18.0 * s);
                    layer.rounded(
                        br,
                        [9.0 * s; 4],
                        color(if mentions > 0 { 0xc94f5d } else { 0x2a6994 }),
                        list_clip,
                    );
                    self.renderer.label(
                        &mut layer,
                        &badge,
                        Vec2::new(br.x + 5.0 * s, br.y + 2.5 * s),
                        10.5 * s,
                        color(0xffffff),
                        true,
                        list_clip,
                    );
                }
                self.hit_rects.push((hit, intersect(r, list_clip)));
                y += 33.0 * s;
            }

            // Forum channels
            y += 10.0 * s;
            self.renderer.label(
                &mut layer,
                "FORUMS",
                Vec2::new(sb.x + 14.0 * s, y),
                10.5 * s,
                color(0x6d7d94),
                true,
                list_clip,
            );
            y += 20.0 * s;

            for ch in channels_clone.iter().filter(|c| c.kind == ChannelKind::Forum) {
                let r = Rect::new(sb.x + 8.0 * s, y, sb.width - 16.0 * s, 30.0 * s);
                let active = self.active_channel_id.as_deref() == Some(ch.id.as_str());
                let unread = self.unread_counts.get(&ch.id).copied().unwrap_or(0);
                let hit = Hit::Channel(ch.id.clone());
                if active || self.controls.is_hovered(&hit) {
                    layer.rounded(
                        r,
                        [6.0 * s; 4],
                        color(if active { 0x223347 } else { 0x1b2330 }),
                        list_clip,
                    );
                }
                self.renderer.label(
                    &mut layer,
                    &format!("F  {}", ch.name),
                    Vec2::new(r.x + 10.0 * s, r.y + 7.0 * s),
                    13.5 * s,
                    color(if active || unread > 0 { 0xf0f6ff } else { 0x9aa9be }),
                    active || unread > 0,
                    intersect(r, list_clip),
                );
                if unread > 0 {
                    let badge = unread.to_string();
                    let bw = self.renderer.measure_text(&badge, 10.5 * s, true).x + 10.0 * s;
                    let br = Rect::new(r.x + r.width - bw - 6.0 * s, r.y + 6.0 * s, bw, 18.0 * s);
                    layer.rounded(br, [9.0 * s; 4], color(0x2a6994), list_clip);
                    self.renderer.label(
                        &mut layer,
                        &badge,
                        Vec2::new(br.x + 5.0 * s, br.y + 2.5 * s),
                        10.5 * s,
                        color(0xffffff),
                        true,
                        list_clip,
                    );
                }
                self.hit_rects.push((hit, intersect(r, list_clip)));
                y += 33.0 * s;
            }

            // Voice channels + live connected participants
            y += 10.0 * s;
            self.renderer.label(
                &mut layer,
                "VOICE CHANNELS",
                Vec2::new(sb.x + 14.0 * s, y),
                10.5 * s,
                color(0x6d7d94),
                true,
                list_clip,
            );
            y += 20.0 * s;

            let voice_parts = self.voice_participants.clone();
            for ch in channels_clone.iter().filter(|c| c.kind == ChannelKind::Voice) {
                let r = Rect::new(sb.x + 8.0 * s, y, sb.width - 16.0 * s, 30.0 * s);
                let in_voice = self.active_voice_channel_id.as_deref() == Some(ch.id.as_str());
                let hit = Hit::VoiceChannel(ch.id.clone());
                if in_voice || self.controls.is_hovered(&hit) {
                    layer.rounded(
                        r,
                        [6.0 * s; 4],
                        color(if in_voice { 0x19382b } else { 0x1b2330 }),
                        list_clip,
                    );
                }
                self.renderer.label(
                    &mut layer,
                    &format!("V  {}", ch.name),
                    Vec2::new(r.x + 10.0 * s, r.y + 7.0 * s),
                    13.5 * s,
                    color(if in_voice { 0x8ef0b5 } else { 0x9aa9be }),
                    in_voice,
                    intersect(r, list_clip),
                );
                self.hit_rects.push((hit, intersect(r, list_clip)));
                y += 32.0 * s;

                for vp in voice_parts.iter().filter(|p| p.channel_id == ch.id) {
                    let name = self
                        .members
                        .get(&vp.member_id)
                        .map(|m| m.handle.as_str())
                        .unwrap_or("member");
                    layer.rounded(
                        Rect::new(sb.x + 24.0 * s, y + 6.0 * s, 7.0 * s, 7.0 * s),
                        [3.5 * s; 4],
                        color(if vp.muted { 0xc97070 } else { 0x57c985 }),
                        list_clip,
                    );
                    let mut tags = String::new();
                    if vp.streaming {
                        tags.push_str(" [LIVE]");
                    }
                    if vp.muted {
                        tags.push_str(" [MUTE]");
                    }
                    self.renderer.label(
                        &mut layer,
                        &format!("{name}{tags}"),
                        Vec2::new(sb.x + 36.0 * s, y + 2.0 * s),
                        12.0 * s,
                        color(if vp.streaming { 0xf5b378 } else { 0xb5c6db }),
                        vp.streaming,
                        list_clip,
                    );
                    y += 22.0 * s;
                }
            }

            // Members
            y += 12.0 * s;
            self.renderer.label(
                &mut layer,
                &format!("MEMBERS ({})", self.members.len()),
                Vec2::new(sb.x + 14.0 * s, y),
                10.5 * s,
                color(0x6d7d94),
                true,
                list_clip,
            );
            y += 20.0 * s;

            let mut sorted_members: Vec<Member> = self.members.values().cloned().collect();
            sorted_members.sort_by(|a, b| {
                let ao = self.online_members.contains(&a.id);
                let bo = self.online_members.contains(&b.id);
                bo.cmp(&ao).then_with(|| a.handle.cmp(&b.handle))
            });
            for m in sorted_members {
                let online = self.online_members.contains(&m.id);
                layer.rounded(
                    Rect::new(sb.x + 14.0 * s, y + 7.0 * s, 8.0 * s, 8.0 * s),
                    [4.0 * s; 4],
                    color(if online { 0x57c985 } else { 0x4d596b }),
                    list_clip,
                );
                let label = if m.kind == MemberKind::Bot {
                    format!("{} [BOT]", m.handle)
                } else {
                    m.handle
                };
                self.renderer.label(
                    &mut layer,
                    &label,
                    Vec2::new(sb.x + 28.0 * s, y + 3.0 * s),
                    13.0 * s,
                    color(if online { 0xd8e4f2 } else { 0x6f7e94 }),
                    false,
                    list_clip,
                );
                y += 24.0 * s;
            }

            // Voice Connected Dock + Pair Device footer
            let footer_top = sb.y + sb.height - footer_h;
            if let Some(vch_id) = self.active_voice_channel_id.clone() {
                let vbar = Rect::new(sb.x, footer_top, sb.width, voice_bar_h);
                layer.rect(vbar, color(0x111c19), sb);
                layer.rect(Rect::new(vbar.x, vbar.y, vbar.width, 1.0), color(0x244236), sb);
                let vname = self
                    .channels
                    .iter()
                    .find(|c| c.id == vch_id)
                    .map(|c| c.name.as_str())
                    .unwrap_or("voice");
                self.renderer.label(
                    &mut layer,
                    &format!("Voice Connected · {vname}"),
                    Vec2::new(vbar.x + 12.0 * s, vbar.y + 8.0 * s),
                    11.5 * s,
                    color(0x7be8a8),
                    true,
                    vbar,
                );
                let bw = ((vbar.width - 28.0 * s) / 4.0).max(36.0 * s);
                let by = vbar.y + 32.0 * s;
                let bh = 28.0 * s;
                let mut bx = vbar.x + 8.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::VoiceMute,
                    Rect::new(bx, by, bw, bh),
                    if self.voice_muted { "Unmute" } else { "Mute" },
                    10.5 * s,
                    self.voice_muted,
                    vbar,
                );
                bx += bw + 4.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::VoiceDeafen,
                    Rect::new(bx, by, bw, bh),
                    if self.voice_deafened { "Undeaf" } else { "Deaf" },
                    10.5 * s,
                    self.voice_deafened,
                    vbar,
                );
                bx += bw + 4.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::VoiceShare,
                    Rect::new(bx, by, bw, bh),
                    if self.voice_streaming { "Stop" } else { "Share" },
                    10.5 * s,
                    self.voice_streaming,
                    vbar,
                );
                bx += bw + 4.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::VoiceLeave,
                    Rect::new(bx, by, bw, bh),
                    "Leave",
                    10.5 * s,
                    false,
                    vbar,
                );
            }

            let footer = Rect::new(sb.x, sb.y + sb.height - 46.0 * s, sb.width, 46.0 * s);
            layer.rect(footer, color(0x10141c), sb);
            let pair_rect = Rect::new(
                footer.x + 10.0 * s,
                footer.y + 8.0 * s,
                footer.width - 20.0 * s,
                30.0 * s,
            );
            self.paint_button(
                &mut layer,
                Hit::PairDevice,
                pair_rect,
                "Pair Another Device",
                12.0 * s,
                false,
                footer,
            );
        }

        // 6. Active modal overlay
        if self.modal.is_some() {
            layer.above();
            layer.rect(layout.screen, color_alpha(0x07090d, 0.72), layout.screen);
            self.hit_rects.push((Hit::ModalBackdrop, layout.screen));

            let cw = (440.0 * s).min(layout.screen.width - 32.0 * s);
            let ch = match &self.modal {
                Some(Modal::NewThread { .. }) => 340.0 * s,
                Some(Modal::PairCode { .. }) => 240.0 * s,
                _ => 320.0 * s,
            };
            let card = Rect::new(
                (layout.screen.width - cw) * 0.5,
                (layout.screen.height - ch) * 0.5,
                cw,
                ch,
            );
            layer.rounded(card, [12.0 * s; 4], color(0x19202b), layout.screen);

            let pad = 20.0 * s;
            let fw = card.width - pad * 2.0;

            let modal_snapshot = match &self.modal {
                Some(Modal::ConnectInvite {
                    url,
                    code,
                    handle,
                    focus,
                    error,
                    busy,
                }) => Some((
                    0u8,
                    url.text.clone(),
                    code.text.clone(),
                    handle.text.clone(),
                    *focus,
                    error.clone(),
                    *busy,
                    None,
                )),
                Some(Modal::NewThread {
                    title,
                    body,
                    focus,
                    error,
                    ..
                }) => Some((
                    1u8,
                    title.text.clone(),
                    body.text.clone(),
                    String::new(),
                    *focus,
                    error.clone(),
                    false,
                    None,
                )),
                Some(Modal::PairCode { info, status }) => Some((
                    2u8,
                    status.clone(),
                    String::new(),
                    String::new(),
                    0,
                    None,
                    false,
                    info.clone(),
                )),
                None => None,
            };

            if let Some((kind, a, b, c, focus, err, busy, pair_info)) = modal_snapshot {
                match kind {
                    0 => {
                        self.renderer.label(
                            &mut layer,
                            "Join Vibenet Server",
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Server URL",
                            Vec2::new(card.x + pad, card.y + 52.0 * s),
                            12.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                        self.paint_field(
                            &mut layer,
                            Hit::ModalField(0),
                            Rect::new(card.x + pad, card.y + 70.0 * s, fw, 34.0 * s),
                            &a,
                            "https://chat.example.com",
                            focus == 0,
                            13.5 * s,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "One-time Invite Code",
                            Vec2::new(card.x + pad, card.y + 114.0 * s),
                            12.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                        self.paint_field(
                            &mut layer,
                            Hit::ModalField(1),
                            Rect::new(card.x + pad, card.y + 132.0 * s, fw, 34.0 * s),
                            &b,
                            "Paste invite code from admin",
                            focus == 1,
                            13.5 * s,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Handle (leave blank when pairing an existing account)",
                            Vec2::new(card.x + pad, card.y + 176.0 * s),
                            12.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                        self.paint_field(
                            &mut layer,
                            Hit::ModalField(2),
                            Rect::new(card.x + pad, card.y + 194.0 * s, fw, 34.0 * s),
                            &c,
                            "your_handle",
                            focus == 2,
                            13.5 * s,
                            card,
                        );
                        if let Some(err) = err {
                            self.renderer.label(
                                &mut layer,
                                &err,
                                Vec2::new(card.x + pad, card.y + 236.0 * s),
                                12.0 * s,
                                color(0xeb7882),
                                false,
                                card,
                            );
                        }
                        let submit_label = if busy {
                            "Redeeming..."
                        } else {
                            "Redeem & Join"
                        };
                        self.paint_button(
                            &mut layer,
                            Hit::ModalSubmit,
                            Rect::new(
                                card.x + card.width - pad - 130.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                130.0 * s,
                                34.0 * s,
                            ),
                            submit_label,
                            13.5 * s,
                            true,
                            card,
                        );
                        if self.store.active_profile().is_some() {
                            self.paint_button(
                                &mut layer,
                                Hit::ModalCancel,
                                Rect::new(
                                    card.x + pad,
                                    card.y + card.height - pad - 34.0 * s,
                                    88.0 * s,
                                    34.0 * s,
                                ),
                                "Cancel",
                                13.0 * s,
                                false,
                                card,
                            );
                        }
                    }
                    1 => {
                        self.renderer.label(
                            &mut layer,
                            "Create Forum Thread",
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Title",
                            Vec2::new(card.x + pad, card.y + 52.0 * s),
                            12.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                        self.paint_field(
                            &mut layer,
                            Hit::ModalField(0),
                            Rect::new(card.x + pad, card.y + 70.0 * s, fw, 34.0 * s),
                            &a,
                            "Thread title",
                            focus == 0,
                            13.5 * s,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Opening Post (Markdown)",
                            Vec2::new(card.x + pad, card.y + 114.0 * s),
                            12.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                        self.paint_field(
                            &mut layer,
                            Hit::ModalField(1),
                            Rect::new(card.x + pad, card.y + 132.0 * s, fw, 120.0 * s),
                            &b,
                            "Write your post...",
                            focus == 1,
                            13.5 * s,
                            card,
                        );
                        if let Some(err) = err {
                            self.renderer.label(
                                &mut layer,
                                &err,
                                Vec2::new(card.x + pad, card.y + 258.0 * s),
                                12.0 * s,
                                color(0xeb7882),
                                false,
                                card,
                            );
                        }
                        self.paint_button(
                            &mut layer,
                            Hit::ModalCancel,
                            Rect::new(
                                card.x + pad,
                                card.y + card.height - pad - 34.0 * s,
                                88.0 * s,
                                34.0 * s,
                            ),
                            "Cancel",
                            13.0 * s,
                            false,
                            card,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::ModalSubmit,
                            Rect::new(
                                card.x + card.width - pad - 130.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                130.0 * s,
                                34.0 * s,
                            ),
                            "Create Thread",
                            13.5 * s,
                            true,
                            card,
                        );
                    }
                    _ => {
                        self.renderer.label(
                            &mut layer,
                            "Pair Another Device",
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            &a,
                            Vec2::new(card.x + pad, card.y + 52.0 * s),
                            12.5 * s,
                            color(0x9fb0c7),
                            false,
                            card,
                        );
                        if let Some(info) = pair_info {
                            self.renderer.wrapped_text(
                                &mut layer,
                                &info.invite_url,
                                Vec2::new(card.x + pad, card.y + 80.0 * s),
                                fw,
                                12.0 * s,
                                color(0x88c8f5),
                                true,
                                card,
                            );
                            self.paint_button(
                                &mut layer,
                                Hit::ModalCopyUrl,
                                Rect::new(card.x + pad, card.y + 132.0 * s, 110.0 * s, 32.0 * s),
                                "Copy Link",
                                12.5 * s,
                                true,
                                card,
                            );
                            self.paint_button(
                                &mut layer,
                                Hit::ModalCopyCode,
                                Rect::new(
                                    card.x + pad + 120.0 * s,
                                    card.y + 132.0 * s,
                                    110.0 * s,
                                    32.0 * s,
                                ),
                                "Copy Code",
                                12.5 * s,
                                false,
                                card,
                            );
                        }
                        self.paint_button(
                            &mut layer,
                            Hit::ModalCancel,
                            Rect::new(
                                card.x + card.width - pad - 88.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                88.0 * s,
                                34.0 * s,
                            ),
                            "Close",
                            13.0 * s,
                            false,
                            card,
                        );
                    }
                }
            }
        }

        self.renderer.submit(ctx, view, color(0x11151c), &layer);
    }
}

fn fmt_ts(unix: i64) -> String {
    Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
fn guess_mime(filename: &str) -> &'static str {
    match filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "txt" | "md" | "rs" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}
