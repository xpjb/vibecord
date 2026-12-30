use crate::{
    editor::Editor,
    emoji::{
        STANDARD_EMOJIS, expand_standard_shortcodes, lookup_standard_emoji, search_standard_emojis,
    },
    icons::Icon,
    net::{NetClient, NetCommand, NetEvent},
    platform::{
        VoiceBridge, VoiceCue, extract_video_poster, open_temp_file, open_url, play_voice_cue,
        read_clipboard_png, save_file,
    },
    render::{FontPack, Layer, Renderer, avatar_color, color, color_alpha, contains, intersect},
    scroll::{
        Autoscroll, MinimapGeometry, MinimapState, ScrollMotion, WheelDecoder, minimap_strip_width,
    },
    storage::{
        ClientStore, ServerProfile, TranslateConfig, clear_web_invite_hash, copy_to_clipboard,
        initial_web_invite, initial_web_origin, read_from_clipboard,
    },
    translate::{Translator, parse_custom_headers},
    ui::{Controls, Hit, Layout, hit_test},
    updater::{UpdateState, Updater},
};
use chad::{
    ChadApp, Ctx, Waker, wgpu,
    winit::{
        cursor::{Cursor, CursorIcon},
        event::{
            ButtonSource, ElementState, Ime, MouseButton, PointerSource, WindowEvent,
        },
        keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
    },
};
#[cfg(target_os = "android")]
use chad::{
    android::{MobileViewport, PhysicalRect, TextInputConfig, TextInputOptions},
    winit::text_input::{
        TextInputApplyResult, TextInputEdit, TextInputRequest, TextInputResponse,
        TextInputSessionId, TextInputState as PlatformTextInputState, TextSelection, TextSnapshot,
    },
};
use chrono::{Local, TimeZone, Utc};
use sanscale::{Rect, Vec2};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use vibecord_proto::{
    Attachment, Channel, ChannelKind, ClientFrame, CustomEmoji, IceServer, InviteKind, Member,
    MemberKind, Message, PairDeviceResponse, RtcSignalPayload, ServerFrame, Thread,
    VoiceParticipant, normalize_emoji_name, normalize_handle, parse_custom_emoji_token,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct StreamKey {
    channel_id: String,
    thread_id: Option<String>,
}

enum LocalAction {
    SendRtcSignal {
        to_device_id: String,
        payload: RtcSignalPayload,
    },
    VoiceSpeaking {
        device_id: String,
        speaking: bool,
    },
    StreamChanged(bool),
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    VideoStreamFrame {
        device_id: String,
        frame: crate::video::YuvFrame,
    },
    #[cfg(target_arch = "wasm32")]
    ImeSync {
        text: String,
        anchor_u16: usize,
        focus_u16: usize,
        comp_start_u16: Option<usize>,
        comp_end_u16: Option<usize>,
    },
    #[cfg(target_arch = "wasm32")]
    ImeEnter(bool),
    #[cfg(target_arch = "wasm32")]
    PasteText(String),
    #[cfg(target_arch = "wasm32")]
    PasteImage {
        filename: String,
        mime: String,
        bytes: Vec<u8>,
    },
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    UploadPickedFile {
        filename: String,
        mime: String,
        bytes: Vec<u8>,
    },
    #[cfg(target_os = "android")]
    UploadError(String),
    #[cfg(target_arch = "wasm32")]
    DropFile {
        filename: String,
        mime: String,
        bytes: Vec<u8>,
    },
    #[cfg(target_arch = "wasm32")]
    DragHover(bool),
    #[cfg(target_arch = "wasm32")]
    DecodedImage {
        id: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    VideoPoster {
        id: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        duration: f32,
    },
    ClearWatchedStreams,
    #[cfg(target_arch = "wasm32")]
    WebMediaNav(i32),
    #[cfg(target_arch = "wasm32")]
    WebMediaClosed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UploadTarget {
    Composer,
    Feedback,
    Avatar,
    ForumThumbnail,
    ForumAttachment,
    CustomEmoji,
}

struct MediaViewer {
    items: Vec<Attachment>,
    index: usize,
    zoom: f32,
    pan: Vec2,
    rot_turns: u8,
    loupe: bool,
    right_loupe: bool,
    dragging: bool,
    drag_start: Vec2,
    drag_pan_start: Vec2,
    drag_moved: bool,
    touches: Vec<(u64, Vec2)>,
    pinch_active: bool,
    touch_start: Vec2,
    touch_pan_start: Vec2,
    touch_swipe_x: f32,
    touch_swipe_y: f32,
    touch_moved: bool,
    last_tap_ms: i64,
    last_tap_pos: Vec2,
    stage_rect: Rect,
    image_rect: Rect,
    web_video_active: bool,
}

impl MediaViewer {
    fn current(&self) -> Option<&Attachment> {
        self.items.get(self.index)
    }

    fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::default();
        self.rot_turns = 0;
        self.dragging = false;
        self.drag_moved = false;
        self.touches.clear();
        self.pinch_active = false;
        self.touch_swipe_x = 0.0;
        self.touch_swipe_y = 0.0;
        self.touch_moved = false;
    }
}

#[derive(Clone, Debug)]
struct OutboxEntry {
    client_nonce: String,
    channel_id: String,
    thread_id: Option<String>,
    reply_to: Option<String>,
    body: String,
    attachment_ids: Vec<String>,
    last_sent_at: f64,
    created_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ConnState {
    Live,
    Connecting,
    Reconnecting { attempt: u32, wait_secs: u32 },
    Offline(String),
}

enum TouchSelectionDrag {
    MessageLongPress,
    MessageHandle,
    EditorLongPress { hit: Hit },
    EditorHandle { hit: Hit, offset: Vec2 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TouchScrollTarget {
    Body,
    Sidebar,
}

struct TouchDrag {
    finger_id: usize,
    start: Vec2,
    last: Vec2,
    started_at: f64,
    scrolling: bool,
    in_sidebar: bool,
    long_press_fired: bool,
    selection: Option<TouchSelectionDrag>,
}

enum JoinStep {
    EnterInvite {
        mode: u8,
        focused_field: usize,
        input: Editor,
        server_url: Editor,
        handle: Editor,
        passphrase: Editor,
        web_origin: Option<String>,
        error: Option<String>,
        busy: bool,
    },
    Checking {
        server_url: String,
    },
    Pairing {
        server_name: String,
        member_handle: Option<String>,
    },
    ChooseHandle {
        server_url: String,
        server_name: String,
        code: String,
        focused_field: usize,
        handle: Editor,
        passphrase: Editor,
        error: Option<String>,
        busy: bool,
    },
    ResetPassphrase {
        server_url: String,
        server_name: String,
        code: String,
        member_handle: String,
        passphrase: Editor,
        error: Option<String>,
        busy: bool,
    },
    Rejected {
        web_origin: Option<String>,
        message: String,
    },
}

impl JoinStep {
    fn enter_invite(web_origin: Option<String>, error: Option<String>) -> Self {
        let default_url = web_origin
            .clone()
            .unwrap_or_else(|| "https://pburke.dev/vibecord".into());
        Self::EnterInvite {
            mode: 0,
            focused_field: 0,
            input: Editor::single(""),
            server_url: Editor::single(default_url),
            handle: Editor::single(""),
            passphrase: Editor::single(""),
            web_origin,
            error,
            busy: false,
        }
    }
}

enum Modal {
    ConnectInvite(JoinStep),
    SetPassphrase {
        has_existing: bool,
        prompted: bool,
        focused_field: usize,
        current: Editor,
        next: Editor,
        revoke_others: bool,
        error: Option<String>,
        busy: bool,
    },
    Settings {
        tab: u8,
        focused_field: usize,
        handle: Editor,
        handle_status: Option<String>,
        bio: Editor,
        bio_status: Option<String>,
        pair_info: Option<PairDeviceResponse>,
        pair_status: Option<String>,
        tr_base_url: Editor,
        tr_api_key: Editor,
        tr_model: Editor,
        tr_target_lang: Editor,
        tr_custom_headers: Editor,
        tr_status: Option<(bool, String)>,
    },
    MemberProfile {
        member_id: String,
    },
    Feedback {
        body: Editor,
        attachments: Vec<Attachment>,
        error: Option<String>,
        busy: bool,
        return_to_connect: Option<Box<JoinStep>>,
    },
    ConfirmUpload {
        filename: String,
        mime: String,
        bytes: Vec<u8>,
        has_preview: bool,
        caption: Editor,
        error: Option<String>,
        busy: bool,
    },
    ConfirmDelete {
        message_id: String,
        author: String,
        preview: String,
    },
    AvatarCrop {
        raw_rgba: Vec<u8>,
        img_w: u32,
        img_h: u32,
        center_x: f32,
        center_y: f32,
        zoom: f32,
        dragging: bool,
        drag_last: Vec2,
        stage_size: f32,
    },
    EmojiManager {
        tab: u8,
        reaction_msg: Option<String>,
        search: Editor,
        scroll_y: f32,
        max_scroll: f32,
        editing_id: Option<String>,
        name: Editor,
        raw_bytes: Option<Vec<u8>>,
        existing_attachment_id: Option<String>,
        dirty_image: bool,
        remove_bg: bool,
        bg_tolerance: u8,
        busy: bool,
        error: Option<String>,
    },
}

enum EmojiMatch {
    Custom {
        name: String,
        attachment_id: String,
    },
    Standard {
        name: &'static str,
        glyph: &'static str,
    },
}

#[derive(Clone, Default)]
struct ChannelDraft {
    text: String,
    replying_to: Option<String>,
    attachments: Vec<Attachment>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Focus {
    None,
    Composer,
    ForumTitle,
    ForumBody,
    ModalField,
}

const REACTION_PALETTE: [&str; 20] = [
    "👍", "👎", "❤️", "😂", "🔥",
    "🎉", "👀", "🤔", "💀", "🫡",
    "💯", "🚀", "😮", "😢", "🙏",
    "👏", "🥒", "🥪", "🚨", "🌀",
];

pub struct VibecordApp {
    renderer: Renderer,
    net: NetClient,
    waker: Waker,
    local_actions: Arc<Mutex<Vec<LocalAction>>>,
    voice: VoiceBridge,
    store: ClientStore,
    translator: Translator,
    updater: Updater,
    server_name: String,
    connected: bool,
    conn_state: ConnState,
    ping_rtt_ms: Option<u32>,
    status_line: String,
    self_member: Option<Member>,
    self_device_id: Option<String>,
    self_has_passphrase: bool,
    passphrase_prompt_dismissed: bool,
    ice_servers: Vec<IceServer>,
    channels: Vec<Channel>,
    custom_emojis: Vec<CustomEmoji>,
    members: HashMap<String, Member>,
    online_members: HashSet<String>,
    voice_participants: Vec<VoiceParticipant>,
    active_voice_channel_id: Option<String>,
    rejoin_voice_channel_id: Option<String>,
    voice_muted: bool,
    voice_deafened: bool,
    voice_streaming: bool,
    active_streams: Vec<String>,
    watching_streams: HashSet<String>,
    stream_expanded: bool,
    active_channel_id: Option<String>,
    active_thread_id: Option<String>,
    threads: HashMap<String, Vec<Thread>>,
    pinned_thread_ids: Vec<String>,
    forum_compose_open: bool,
    forum_title: Editor,
    forum_body: Editor,
    forum_thumbnail: Option<Attachment>,
    forum_attachments: Vec<Attachment>,
    forum_error: Option<String>,
    messages: HashMap<StreamKey, Vec<Message>>,
    pinned_messages: HashMap<StreamKey, Vec<Message>>,
    has_more_history: HashMap<StreamKey, bool>,
    loading_older: HashSet<StreamKey>,
    pending_prepend_anchor: Option<(StreamKey, String)>,
    pinned_drawer_open: bool,
    unread_counts: HashMap<String, u32>,
    mention_counts: HashMap<String, u32>,
    read_states: HashMap<String, i64>,
    speaking_devices: HashSet<String>,
    typing_until: HashMap<(StreamKey, String), i64>,
    last_typing_sent: i64,
    replying_to: Option<String>,
    editing_message_id: Option<String>,
    pending_attachments: Vec<Attachment>,
    upload_target: UploadTarget,
    pending_confirm_send: Option<(StreamKey, Option<String>, String)>,
    outbox: Vec<OutboxEntry>,
    pending_edits: Vec<(String, String, f64)>,
    next_nonce: u64,
    drag_hover: bool,
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    pending_drops: HashSet<(
        chad::winit::data_transfer::DataTransferId,
        chad::winit::event_loop::AsyncRequestSerial,
    )>,
    requested_attachments: HashSet<String>,
    previewable_attachments: HashSet<String>,
    attachment_meta: HashMap<String, Attachment>,
    attachment_bytes: HashMap<String, Vec<u8>>,
    video_durations: HashMap<String, f32>,
    text_previews: HashMap<String, String>,
    expanded_previews: HashSet<String>,
    media_viewer: Option<MediaViewer>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    video_player: Option<crate::video::DesktopVideoPlayer>,
    video_seek_rect: Rect,
    video_dragging_seek: bool,
    composer: Editor,
    drafts: HashMap<StreamKey, ChannelDraft>,
    focus: Focus,
    #[cfg(target_arch = "wasm32")]
    web_ime_focused: bool,
    scroll_y: f32,
    body_max_scroll: f32,
    body_scroll: ScrollMotion,
    wheel_decoder: WheelDecoder,
    touch_fling: chad::KineticScroll<TouchScrollTarget>,
    autoscroll: Option<Autoscroll>,
    minimap: MinimapState,
    last_body_rect: Rect,
    stick_to_bottom: bool,
    sidebar_scroll: f32,
    sidebar_max_scroll: f32,
    sidebar_motion: ScrollMotion,
    sidebar_open: bool,
    modal: Option<Modal>,
    feedback_draft_text: String,
    feedback_draft_attachments: Vec<Attachment>,
    reaction_picker_msg: Option<String>,
    mobile_action_msg: Option<String>,
    touch_selection_active: bool,
    last_input_touch: bool,
    last_tap_ms: i64,
    last_tap_pos: Vec2,
    tap_count: u8,
    controls: Controls,
    hit_rects: Vec<(Hit, Rect)>,
    cursor: Vec2,
    last_cursor: CursorIcon,
    dragging_editor: Option<Hit>,
    selecting_messages: bool,
    last_click_ms: i64,
    last_click_pos: Vec2,
    click_count: u8,
    pending_web_invite: Option<(String, String)>,
    touch: Option<TouchDrag>,
    modifiers: ModifiersState,
    hovered_reaction_tooltip: Option<(Rect, String)>,
    hovered_status_tooltip: Option<(Rect, String)>,
    toast: Option<(String, f64)>,
    #[cfg(target_os = "android")]
    android_input_id: u64,
    #[cfg(target_os = "android")]
    android_input_revision: u64,
    #[cfg(target_os = "android")]
    android_last_focus_key: u8,
    #[cfg(target_os = "android")]
    android_keyboard_request: bool,
    #[cfg(target_os = "android")]
    android_text_menu_request: bool,
    #[cfg(target_os = "android")]
    android_caret_rect: Rect,
}

impl VibecordApp {
    pub fn new(ctx: &Ctx, fonts: FontPack) -> Result<Self, String> {
        let renderer = Renderer::new(ctx, fonts)?;
        let waker = ctx.waker();
        let net = NetClient::new(waker.clone());
        let store = ClientStore::load();
        let translator = Translator::new(waker.clone(), &store.translate);
        let mut updater = Updater::new(waker.clone());
        updater.check_now();

        let web_origin = initial_web_origin();
        let web_invite = initial_web_invite();

        let mut app = Self {
            renderer,
            net,
            waker,
            local_actions: Arc::new(Mutex::new(Vec::new())),
            voice: VoiceBridge::default(),
            store,
            translator,
            updater,
            server_name: "Vibecord".into(),
            connected: false,
            conn_state: ConnState::Offline("Disconnected".into()),
            ping_rtt_ms: None,
            status_line: "Disconnected".into(),
            self_member: None,
            self_device_id: None,
            self_has_passphrase: false,
            passphrase_prompt_dismissed: false,
            ice_servers: Vec::new(),
            channels: Vec::new(),
            custom_emojis: Vec::new(),
            members: HashMap::new(),
            online_members: HashSet::new(),
            voice_participants: Vec::new(),
            active_voice_channel_id: None,
            rejoin_voice_channel_id: None,
            voice_muted: false,
            voice_deafened: false,
            voice_streaming: false,
            active_streams: Vec::new(),
            watching_streams: HashSet::new(),
            stream_expanded: false,
            active_channel_id: None,
            active_thread_id: None,
            threads: HashMap::new(),
            pinned_thread_ids: Vec::new(),
            forum_compose_open: false,
            forum_title: Editor::single(""),
            forum_body: Editor::multi(""),
            forum_thumbnail: None,
            forum_attachments: Vec::new(),
            forum_error: None,
            messages: HashMap::new(),
            pinned_messages: HashMap::new(),
            has_more_history: HashMap::new(),
            loading_older: HashSet::new(),
            pending_prepend_anchor: None,
            pinned_drawer_open: false,
            unread_counts: HashMap::new(),
            mention_counts: HashMap::new(),
            read_states: HashMap::new(),
            speaking_devices: HashSet::new(),
            typing_until: HashMap::new(),
            last_typing_sent: 0,
            replying_to: None,
            editing_message_id: None,
            pending_attachments: Vec::new(),
            upload_target: UploadTarget::Composer,
            pending_confirm_send: None,
            outbox: Vec::new(),
            pending_edits: Vec::new(),
            next_nonce: 1,
            drag_hover: false,
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            pending_drops: HashSet::new(),
            requested_attachments: HashSet::new(),
            previewable_attachments: HashSet::new(),
            attachment_meta: HashMap::new(),
            attachment_bytes: HashMap::new(),
            video_durations: HashMap::new(),
            text_previews: HashMap::new(),
            expanded_previews: HashSet::new(),
            media_viewer: None,
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            video_player: None,
            video_seek_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            video_dragging_seek: false,
            composer: Editor::composer(""),
            drafts: HashMap::new(),
            focus: Focus::None,
            #[cfg(target_arch = "wasm32")]
            web_ime_focused: false,
            scroll_y: 0.0,
            body_max_scroll: 0.0,
            body_scroll: ScrollMotion::default(),
            wheel_decoder: WheelDecoder::default(),
            touch_fling: chad::KineticScroll::default(),
            autoscroll: None,
            minimap: MinimapState::default(),
            last_body_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            stick_to_bottom: true,
            sidebar_scroll: 0.0,
            sidebar_max_scroll: 0.0,
            sidebar_motion: ScrollMotion::default(),
            sidebar_open: false,
            modal: None,
            reaction_picker_msg: None,
            mobile_action_msg: None,
            touch_selection_active: false,
            last_input_touch: false,
            last_tap_ms: 0,
            last_tap_pos: Vec2::default(),
            tap_count: 0,
            controls: Controls::default(),
            hit_rects: Vec::new(),
            cursor: Vec2::default(),
            last_cursor: CursorIcon::Default,
            dragging_editor: None,
            selecting_messages: false,
            last_click_ms: 0,
            last_click_pos: Vec2::default(),
            click_count: 0,
            pending_web_invite: None,
            touch: None,
            modifiers: ModifiersState::empty(),
            hovered_reaction_tooltip: None,
            hovered_status_tooltip: None,
            toast: None,
            feedback_draft_text: String::new(),
            feedback_draft_attachments: Vec::new(),
            #[cfg(target_os = "android")]
            android_input_id: 1,
            #[cfg(target_os = "android")]
            android_input_revision: 1,
            #[cfg(target_os = "android")]
            android_last_focus_key: 0,
            #[cfg(target_os = "android")]
            android_keyboard_request: false,
            #[cfg(target_os = "android")]
            android_text_menu_request: false,
            #[cfg(target_os = "android")]
            android_caret_rect: Rect::new(0.0, 0.0, 2.0, 20.0),
        };

        #[cfg(target_arch = "wasm32")]
        {
            let act_s = app.local_actions.clone();
            let wk_s = app.waker.clone();
            let act_e = app.local_actions.clone();
            let wk_e = app.waker.clone();
            let act_pt = app.local_actions.clone();
            let wk_pt = app.waker.clone();
            let act_pi = app.local_actions.clone();
            let wk_pi = app.waker.clone();
            let act_df = app.local_actions.clone();
            let wk_df = app.waker.clone();
            let act_dh = app.local_actions.clone();
            let wk_dh = app.waker.clone();
            crate::platform::configure_web_ime(
                move |text, anchor_u16, focus_u16, comp_start_u16, comp_end_u16| {
                    act_s.lock().unwrap().push(LocalAction::ImeSync {
                        text,
                        anchor_u16,
                        focus_u16,
                        comp_start_u16,
                        comp_end_u16,
                    });
                    wk_s.wake();
                },
                move |shift| {
                    act_e.lock().unwrap().push(LocalAction::ImeEnter(shift));
                    wk_e.wake();
                },
                move |text| {
                    act_pt.lock().unwrap().push(LocalAction::PasteText(text));
                    wk_pt.wake();
                },
                move |filename, mime, bytes| {
                    act_pi.lock().unwrap().push(LocalAction::PasteImage {
                        filename,
                        mime,
                        bytes,
                    });
                    wk_pi.wake();
                },
                move |filename, mime, bytes| {
                    act_df.lock().unwrap().push(LocalAction::DropFile {
                        filename,
                        mime,
                        bytes,
                    });
                    wk_df.wake();
                },
                move |over| {
                    act_dh.lock().unwrap().push(LocalAction::DragHover(over));
                    wk_dh.wake();
                },
            );
            let act_mn = app.local_actions.clone();
            let wk_mn = app.waker.clone();
            let act_mc = app.local_actions.clone();
            let wk_mc = app.waker.clone();
            crate::platform::configure_web_media(
                move |delta| {
                    act_mn.lock().unwrap().push(LocalAction::WebMediaNav(delta));
                    wk_mn.wake();
                },
                move || {
                    act_mc.lock().unwrap().push(LocalAction::WebMediaClosed);
                    wk_mc.wake();
                },
            );
        }

        if let Some(origin) = web_origin.as_deref()
            && let Some(idx) = app.store.profile_index_for_url(origin)
        {
            app.store.active = idx;
            app.store.save();
            if let Some(code) = web_invite {
                app.pending_web_invite = Some((origin.to_owned(), code));
            }
            app.connect_active();
        } else if let Some(code) = web_invite {
            let server_url = web_origin.unwrap_or_else(|| "http://127.0.0.1:8080".into());
            app.start_invite_check(server_url, code);
        } else if app.store.active_profile().is_some() {
            app.connect_active();
        } else {
            app.modal = Some(Modal::ConnectInvite(JoinStep::enter_invite(
                web_origin, None,
            )));
            app.focus = Focus::ModalField;
        }

        Ok(app)
    }

    fn start_invite_check(&mut self, server_url: String, code: String) {
        self.modal = Some(Modal::ConnectInvite(JoinStep::Checking {
            server_url: server_url.clone(),
        }));
        self.focus = Focus::None;
        self.net
            .send(NetCommand::InspectInvite { server_url, code });
    }

    #[cfg(target_os = "android")]
    pub fn init_android(ctx: &mut Ctx) -> Result<Self, String> {
        let files_dir = ctx.files_dir().to_path_buf();
        crate::storage::set_android_files_dir(files_dir.clone());
        let crash_path = files_dir.join("crash.log");
        let prev_crash = std::fs::read_to_string(&crash_path)
            .ok()
            .filter(|s| !s.trim().is_empty());
        if prev_crash.is_some() {
            let _ = std::fs::remove_file(&crash_path);
        }
        let fonts = FontPack::load_native()?;
        let mut app = Self::new(ctx, fonts)?;
        if let Some(report) = prev_crash {
            let trimmed: String = report.chars().take(3800).collect();
            let (server_url, token) = app
                .store
                .active_profile()
                .map(|p| (p.url.clone(), Some(p.access_token.clone())))
                .unwrap_or_else(|| ("https://pburke.dev/vibecord".into(), None));
            app.net.send(NetCommand::SubmitFeedback {
                server_url,
                token,
                body: trimmed,
                context: format!(
                    "android-crash-report v{}",
                    env!("CARGO_PKG_VERSION")
                ),
                attachment_ids: Vec::new(),
            });
            app.set_toast("Sent previous crash log to server".into());
        }
        Ok(app)
    }

    fn set_toast(&mut self, msg: String) {
        self.toast = Some((msg, now_secs() + 3.5));
    }

    fn check_upload_size(len: usize) -> Result<(), String> {
        if len == 0 {
            return Err("Cannot upload an empty file".into());
        }
        if len > vibecord_proto::MAX_ATTACHMENT_BYTES {
            return Err(format!(
                "File too large ({:.1} MiB) — max upload size is {} MiB",
                len as f64 / (1024.0 * 1024.0),
                vibecord_proto::MAX_ATTACHMENT_BYTES / (1024 * 1024),
            ));
        }
        Ok(())
    }

    fn effective_scale(&self, ctx: &Ctx) -> f32 {
        (ctx.scale_factor() as f32 * self.store.clamped_ui_scale()).clamp(0.5, 4.0)
    }

    fn adjust_ui_scale(&mut self, delta: i8) {
        let cur = self.store.clamped_ui_scale();
        let next = ((cur + f32::from(delta) * 0.10) * 20.0).round() / 20.0;
        self.store.ui_scale = next.clamp(0.65, 2.0);
        self.store.save();
        self.set_toast(format!("UI scale {}%", (self.store.ui_scale * 100.0).round() as i32));
    }

    fn adjust_chat_text_scale(&mut self, delta: i8) {
        let cur = self.store.clamped_chat_text_scale();
        let next = ((cur + f32::from(delta) * 0.10) * 20.0).round() / 20.0;
        self.store.chat_text_scale = next.clamp(0.65, 2.2);
        self.store.save();
        self.set_toast(format!(
            "Chat text {}%",
            (self.store.chat_text_scale * 100.0).round() as i32
        ));
    }

    fn reset_scales(&mut self) {
        self.store.ui_scale = 1.0;
        self.store.chat_text_scale = 1.0;
        self.store.save();
        self.set_toast("Reset UI & chat scales to 100%".into());
    }

    fn viewport_rect(&self, ctx: &Ctx) -> Rect {
        #[cfg(target_os = "android")]
        {
            let v = ctx.mobile_viewport().visible;
            if v.width > 1.0 && v.height > 1.0 {
                return Rect::new(v.x, v.y, v.width, v.height);
            }
        }
        let (w, h) = ctx.size();
        Rect::new(0.0, 0.0, w.max(1) as f32, h.max(1) as f32)
    }

    pub fn inject_demo_state(
        &mut self,
        server_name: &str,
        me: Member,
        peer: Member,
        bot: Member,
        channels: Vec<Channel>,
        messages: Vec<Message>,
        threads: Vec<Thread>,
        voice_participants: Vec<VoiceParticipant>,
    ) {
        self.modal = None;
        self.server_name = server_name.into();
        self.connected = true;
        self.conn_state = ConnState::Live;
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

    pub fn inject_demo_member(&mut self, member: Member, online: bool) {
        if online {
            self.online_members.insert(member.id.clone());
        }
        self.members.insert(member.id.clone(), member);
    }

    pub fn inject_demo_image(&mut self, ctx: &Ctx, id: &str, w: u32, h: u32, rgba: &[u8]) {
        self.renderer.upload_rgba(ctx, id.to_owned(), w, h, rgba);
    }

    pub fn inject_demo_speaking(&mut self, device_id: &str) {
        self.speaking_devices.insert(device_id.to_owned());
    }

    pub fn set_demo_sidebar_open(&mut self, open: bool) {
        self.sidebar_open = open;
    }

    pub fn clear_demo_typing(&mut self) {
        self.typing_until.clear();
    }

    pub fn inject_demo_custom_emoji(&mut self, emoji: CustomEmoji) {
        self.custom_emojis.push(emoji);
        self.sync_custom_emojis();
    }

    fn split_float_body(&mut self, body: &str, side_w: f32, font_px: f32, av_remain: f32) -> Option<usize> {
        if av_remain <= 0.0 || body.trim().is_empty() {
            return None;
        }
        let style = sanscale::Style {
            chain: self.renderer.ui_regular,
            wrap_em: Some((side_w / font_px).max(4.0)),
            align: sanscale::Align::Left,
            line_spacing: 1.15,
        };
        let block = self.renderer.text.shape_transient(body, &style)?;
        let lay = self.renderer.text.measure(block);
        let total_lines = lay.line_count();
        if total_lines <= 1 {
            return None;
        }
        let mut split_line = None;
        for i in 0..total_lines {
            let Some(m) = lay.line(i) else { continue };
            let bottom_px = (m.top_em + m.height_em) * font_px;
            if bottom_px >= av_remain {
                split_line = Some(i);
                break;
            }
        }
        let idx = split_line?;
        if idx + 1 >= total_lines {
            return None;
        }
        let byte_end = lay.line_range(idx)?.end;
        if byte_end == 0 || byte_end >= body.len() || !body.is_char_boundary(byte_end) {
            return None;
        }
        let prefix = &body[..byte_end];
        if prefix.matches("```").count() % 2 != 0
            || prefix.matches('`').count() % 2 != 0
            || prefix.matches("**").count() % 2 != 0
            || prefix.matches('[').count() != prefix.matches(']').count()
        {
            return None;
        }
        Some(byte_end)
    }

    pub fn select_channel_by_index(&mut self, idx: usize) {
        if let Some(ch) = self.channels.get(idx).cloned() {
            self.save_active_draft();
            self.active_channel_id = Some(ch.id);
            self.active_thread_id = None;
            self.editing_message_id = None;
            self.scroll_y = 0.0;
            self.body_scroll.stop();
            self.autoscroll = None;
            self.minimap.cancel();
            self.reaction_picker_msg = None;
            self.renderer.clear_selection();
            self.stick_to_bottom = true;
            self.restore_active_draft();
        }
    }

    fn save_active_draft(&mut self) {
        if self.editing_message_id.is_some() {
            return;
        }
        let Some(key) = self.active_stream_key() else {
            return;
        };
        if self.composer.text.is_empty()
            && self.replying_to.is_none()
            && self.pending_attachments.is_empty()
        {
            self.drafts.remove(&key);
        } else {
            self.drafts.insert(
                key,
                ChannelDraft {
                    text: self.composer.text.clone(),
                    replying_to: self.replying_to.clone(),
                    attachments: self.pending_attachments.clone(),
                },
            );
        }
    }

    fn restore_active_draft(&mut self) {
        if let Some(key) = self.active_stream_key()
            && let Some(draft) = self.drafts.get(&key).cloned()
        {
            self.composer.set(draft.text);
            self.replying_to = draft.replying_to;
            self.pending_attachments = draft.attachments;
        } else {
            self.composer.clear();
            self.replying_to = None;
            self.pending_attachments.clear();
        }
        #[cfg(target_os = "android")]
        {
            self.android_input_revision = self.android_input_revision.wrapping_add(1).max(1);
        }
        #[cfg(target_arch = "wasm32")]
        self.sync_web_ime_from_active();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn inject_demo_yuv_stream(
        &mut self,
        ctx: &Ctx,
        device_id: &str,
        w: u32,
        h: u32,
        y: &[u8],
        u: &[u8],
        v: &[u8],
    ) -> bool {
        let key = format!("stream:{device_id}");
        if self.renderer.update_yuv420_frame(ctx, &key, w, h, y, u, v) {
            if !self.active_streams.iter().any(|d| d == device_id) {
                self.active_streams.push(device_id.to_owned());
            }
            self.watching_streams.insert(device_id.to_owned());
            true
        } else {
            false
        }
    }

    fn connect_active(&mut self) {
        let Some(profile) = self.store.active_profile().cloned() else {
            return;
        };
        self.voice.leave();
        self.connected = false;
        self.conn_state = ConnState::Connecting;
        self.status_line = format!("Connecting to {}...", profile.name);
        self.channels.clear();
        self.custom_emojis.clear();
        self.renderer.set_custom_emojis(HashMap::new(), HashMap::new());
        self.read_states.clear();
        self.speaking_devices.clear();
        self.self_member = None;
        self.self_device_id = None;
        self.self_has_passphrase = false;
        self.passphrase_prompt_dismissed = false;
        self.members.clear();
        self.online_members.clear();
        self.voice_participants.clear();
        self.active_voice_channel_id = None;
        for dev in self.active_streams.drain(..) {
            self.renderer.remove_stream(&dev);
        }
        self.watching_streams.clear();
        self.rejoin_voice_channel_id = None;
        self.threads.clear();
        self.pinned_thread_ids.clear();
        self.forum_thumbnail = None;
        self.messages.clear();
        self.pinned_messages.clear();
        self.has_more_history.clear();
        self.loading_older.clear();
        self.pending_prepend_anchor = None;
        self.pinned_drawer_open = false;
        self.close_media_viewer();
        self.unread_counts.clear();
        self.mention_counts.clear();
        self.typing_until.clear();
        self.replying_to = None;
        self.editing_message_id = None;
        self.pending_attachments.clear();
        self.composer.clear();
        self.drafts.clear();
        self.pending_confirm_send = None;
        self.outbox.clear();
        self.pending_edits.clear();
        self.active_channel_id = None;
        self.active_thread_id = None;
        self.body_scroll.stop();
        self.touch_fling.cancel();
        self.autoscroll = None;
        self.minimap.cancel();
        self.reaction_picker_msg = None;
        self.mobile_action_msg = None;
        self.touch_selection_active = false;
        self.renderer.clear_selection();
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
            self.save_active_draft();
            self.active_channel_id = Some(ch.id.clone());
            self.active_thread_id = None;
            self.forum_compose_open = false;
            self.forum_thumbnail = None;
            self.forum_attachments.clear();
            self.forum_error = None;
            self.pinned_drawer_open = false;
            self.editing_message_id = None;
            self.restore_active_draft();
            self.unread_counts.remove(&ch.id);
            self.mention_counts.remove(&ch.id);
            self.scroll_y = 0.0;
            self.body_scroll.stop();
            self.touch_fling.cancel();
            self.autoscroll = None;
            self.minimap.cancel();
            self.reaction_picker_msg = None;
            self.renderer.clear_selection();
            self.stick_to_bottom = true;
            self.pending_prepend_anchor = None;
            self.sidebar_open = false;
            match ch.kind {
                ChannelKind::Text => {
                    self.focus = Focus::Composer;
                    self.loading_older.remove(&StreamKey {
                        channel_id: ch.id.clone(),
                        thread_id: None,
                    });
                    self.net.send(NetCommand::Send(ClientFrame::Subscribe {
                        channel_id: ch.id,
                        thread_id: None,
                        before_seq: None,
                        after_seq: None,
                        limit: Some(80),
                    }));
                }
                ChannelKind::Forum => {
                    self.focus = Focus::None;
                    self.net.send(NetCommand::Send(ClientFrame::ListThreads {
                        channel_id: ch.id,
                    }));
                }
                ChannelKind::Voice => {}
            }
        }
    }

    fn join_voice_channel(&mut self, channel_id: String) {
        self.rejoin_voice_channel_id = None;
        if self.active_voice_channel_id.as_deref() == Some(channel_id.as_str()) {
            return;
        }
        self.voice.leave();
        self.speaking_devices.clear();
        for dev in self.active_streams.drain(..) {
            self.renderer.remove_stream(&dev);
        }
        self.watching_streams.clear();
        self.voice.set_watched_streams(&[]);
        self.active_voice_channel_id = Some(channel_id.clone());
        self.voice_muted = false;
        self.voice_deafened = false;
        self.voice_streaming = false;
        self.net.send(NetCommand::Send(ClientFrame::VoiceJoin {
            channel_id: channel_id.clone(),
        }));
        let peer_ids = self.voice_peers_in(&channel_id);
        self.voice.join(&peer_ids);
        play_voice_cue(VoiceCue::Join);
        if self.voice.supports_media() {
            self.set_toast("Connected to voice channel".into());
        } else if self.voice.supports_screen_share() {
            self.set_toast("Joined voice channel (screen share & live viewing active)".into());
        } else {
            self.set_toast("Joined voice channel (live screen viewing active)".into());
        }
    }

    fn leave_voice_channel(&mut self) {
        self.rejoin_voice_channel_id = None;
        if self.active_voice_channel_id.take().is_some() {
            self.voice.leave();
            self.speaking_devices.clear();
            self.voice_streaming = false;
            for dev in self.active_streams.drain(..) {
                self.renderer.remove_stream(&dev);
            }
            self.watching_streams.clear();
            self.voice.set_watched_streams(&[]);
            self.net.send(NetCommand::Send(ClientFrame::VoiceLeave));
            play_voice_cue(VoiceCue::Leave);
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
        self.open_thread_in_channel(channel_id, thread_id);
    }

    fn open_thread_in_channel(&mut self, channel_id: String, thread_id: String) {
        self.save_active_draft();
        self.active_channel_id = Some(channel_id.clone());
        self.active_thread_id = Some(thread_id.clone());
        self.forum_compose_open = false;
        self.pinned_drawer_open = false;
        self.unread_counts.remove(&channel_id);
        self.mention_counts.remove(&channel_id);
        self.editing_message_id = None;
        self.restore_active_draft();
        self.scroll_y = 0.0;
        self.body_scroll.stop();
        self.touch_fling.cancel();
        self.autoscroll = None;
        self.minimap.cancel();
        self.reaction_picker_msg = None;
        self.mobile_action_msg = None;
        self.touch_selection_active = false;
        self.sidebar_open = false;
        self.renderer.clear_selection();
        self.stick_to_bottom = true;
        self.pending_prepend_anchor = None;
        self.loading_older.remove(&StreamKey {
            channel_id: channel_id.clone(),
            thread_id: Some(thread_id.clone()),
        });
        self.focus = Focus::Composer;
        self.net.send(NetCommand::Send(ClientFrame::Subscribe {
            channel_id,
            thread_id: Some(thread_id),
            before_seq: None,
            after_seq: None,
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
        let custom_names: HashSet<String> = self
            .custom_emojis
            .iter()
            .map(|e| e.name.to_ascii_lowercase())
            .collect();
        let body = expand_standard_shortcodes(self.composer.text.trim(), &custom_names);
        if let Some(edit_id) = self.editing_message_id.take() {
            if !body.is_empty() {
                self.composer.clear();
                #[cfg(target_os = "android")]
                {
                    self.android_input_revision = self.android_input_revision.wrapping_add(1).max(1);
                }
                let now = now_secs();
                self.pending_edits.retain(|(id, _, _)| id != &edit_id);
                self.pending_edits.push((edit_id.clone(), body.clone(), now));
                if self.connected {
                    self.net.send(NetCommand::Send(ClientFrame::EditMessage {
                        message_id: edit_id,
                        body,
                    }));
                } else {
                    self.conn_state = ConnState::Connecting;
                    self.set_toast("Edit queued — reconnecting...".into());
                    self.net.send(NetCommand::ReconnectNow);
                }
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
        self.drafts.remove(&key);
        #[cfg(target_os = "android")]
        {
            self.android_input_revision = self.android_input_revision.wrapping_add(1).max(1);
        }
        self.body_scroll.stop();
        self.stick_to_bottom = true;
        self.enqueue_send_message(key, reply_to, body, attachment_ids);
    }

    fn enqueue_send_message(
        &mut self,
        key: StreamKey,
        reply_to: Option<String>,
        body: String,
        attachment_ids: Vec<String>,
    ) {
        let now = now_secs();
        let created_at = Utc::now().timestamp();
        self.next_nonce = self.next_nonce.wrapping_add(1).max(1);
        let nonce = format!("v-{}-{}", Utc::now().timestamp_millis(), self.next_nonce);
        let entry = OutboxEntry {
            client_nonce: nonce.clone(),
            channel_id: key.channel_id.clone(),
            thread_id: key.thread_id.clone(),
            reply_to: reply_to.clone(),
            body: body.clone(),
            attachment_ids: attachment_ids.clone(),
            last_sent_at: now,
            created_at,
        };
        self.outbox.push(entry);
        if self.connected {
            self.net.send(NetCommand::Send(ClientFrame::SendMessage {
                channel_id: key.channel_id,
                thread_id: key.thread_id,
                reply_to,
                body,
                attachment_ids,
                client_nonce: Some(nonce),
            }));
        } else {
            self.conn_state = ConnState::Connecting;
            self.set_toast("Message queued — reconnecting...".into());
            self.net.send(NetCommand::ReconnectNow);
        }
    }

    fn flush_outbox_for_stream(&mut self, key: &StreamKey) {
        if !self.connected {
            return;
        }
        let now = now_secs();
        for entry in &mut self.outbox {
            if entry.channel_id == key.channel_id && entry.thread_id == key.thread_id {
                entry.last_sent_at = now;
                self.net.send(NetCommand::Send(ClientFrame::SendMessage {
                    channel_id: entry.channel_id.clone(),
                    thread_id: entry.thread_id.clone(),
                    reply_to: entry.reply_to.clone(),
                    body: entry.body.clone(),
                    attachment_ids: entry.attachment_ids.clone(),
                    client_nonce: Some(entry.client_nonce.clone()),
                }));
            }
        }
        for (message_id, body, sent_at) in &mut self.pending_edits {
            *sent_at = now;
            self.net.send(NetCommand::Send(ClientFrame::EditMessage {
                message_id: message_id.clone(),
                body: body.clone(),
            }));
        }
    }

    fn open_drop_confirm(&mut self, ctx: &mut Ctx, filename: String, mime: String, bytes: Vec<u8>) {
        if matches!(self.modal, Some(Modal::Settings { tab: 0, .. })) {
            self.drag_hover = false;
            self.open_avatar_crop(ctx, bytes);
            ctx.request_redraw();
            return;
        }
        if matches!(self.modal, Some(Modal::EmojiManager { .. })) {
            self.drag_hover = false;
            self.load_emoji_candidate(ctx, &filename, bytes);
            ctx.request_redraw();
            return;
        }
        if let Err(err) = Self::check_upload_size(bytes.len()) {
            self.drag_hover = false;
            self.set_toast(err);
            ctx.request_redraw();
            return;
        }
        if matches!(self.modal, Some(Modal::Feedback { .. }))
            && let Some(profile) = self.store.active_profile().cloned()
        {
            self.drag_hover = false;
            self.upload_target = UploadTarget::Feedback;
            self.net.send(NetCommand::UploadAttachment {
                server_url: profile.url,
                token: profile.access_token,
                filename,
                mime,
                bytes,
            });
            self.set_toast("Uploading feedback attachment...".into());
            ctx.request_redraw();
            return;
        }
        if self.forum_compose_open
            && self.active_thread_id.is_none()
            && self.modal.is_none()
            && let Some(profile) = self.store.active_profile().cloned()
        {
            self.drag_hover = false;
            self.upload_target = UploadTarget::ForumAttachment;
            self.net.send(NetCommand::UploadAttachment {
                server_url: profile.url,
                token: profile.access_token,
                filename,
                mime,
                bytes,
            });
            self.set_toast("Uploading attachment...".into());
            ctx.request_redraw();
            return;
        }
        if self.store.active_profile().is_none() || self.active_stream_key().is_none() {
            self.set_toast("Open a channel first to send files".into());
            return;
        }
        self.renderer.remove_image("__drop_preview__");
        let is_img = mime.to_ascii_lowercase().starts_with("image/")
            || matches!(
                filename
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp"
            );
        if is_img {
            self.renderer
                .upload_image(ctx, "__drop_preview__".into(), &bytes);
        }
        let has_preview = self.renderer.image_size("__drop_preview__").is_some();
        let initial_caption = self.composer.text.clone();
        self.modal = Some(Modal::ConfirmUpload {
            filename,
            mime,
            bytes,
            has_preview,
            caption: Editor::multi(initial_caption),
            error: None,
            busy: false,
        });
        self.focus = Focus::ModalField;
        self.drag_hover = false;
        ctx.request_redraw();
    }

    fn pick_and_upload_file(&mut self, ctx: &Ctx, target: UploadTarget) {
        let Some(profile) = self.store.active_profile().cloned() else {
            return;
        };
        self.upload_target = target;
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        {
            let images_only = matches!(
                target,
                UploadTarget::Avatar | UploadTarget::ForumThumbnail | UploadTarget::CustomEmoji
            );
            if let Some(path) = crate::platform::pick_file(images_only) {
                if let Ok(bytes) = std::fs::read(&path) {
                    let filename = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file.bin")
                        .to_owned();
                    if target == UploadTarget::CustomEmoji {
                        self.load_emoji_candidate(ctx, &filename, bytes);
                        return;
                    }
                    if target == UploadTarget::Avatar {
                        self.open_avatar_crop(ctx, bytes);
                        return;
                    }
                    if let Err(err) = Self::check_upload_size(bytes.len()) {
                        self.set_toast(err);
                        return;
                    }
                    let mime = guess_mime(&filename).to_owned();
                    self.net.send(NetCommand::UploadAttachment {
                        server_url: profile.url,
                        token: profile.access_token,
                        filename,
                        mime,
                        bytes,
                    });
                    self.set_toast(match target {
                        UploadTarget::Avatar => "Uploading profile picture...".into(),
                        UploadTarget::ForumThumbnail => "Uploading thumbnail...".into(),
                        _ => "Uploading attachment...".into(),
                    });
                }
            }
        }
        #[cfg(target_os = "android")]
        {
            let _ = (ctx, profile);
            let mime_filter = match target {
                UploadTarget::Avatar | UploadTarget::ForumThumbnail | UploadTarget::CustomEmoji => {
                    "image/*"
                }
                _ => "*/*",
            };
            let actions = self.local_actions.clone();
            let waker = self.waker.clone();
            if !crate::android::pick_file(mime_filter, move |res| {
                match res {
                    Ok((filename, mime, bytes)) => {
                        actions.lock().unwrap().push(LocalAction::UploadPickedFile {
                            filename,
                            mime,
                            bytes,
                        });
                    }
                    Err(msg) => {
                        actions.lock().unwrap().push(LocalAction::UploadError(msg));
                    }
                }
                waker.wake();
            }) {
                self.set_toast("Could not open Android file picker".into());
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (ctx, profile);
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

    fn open_media_viewer(&mut self, att_id: &str) {
        let mut items: Vec<Attachment> = Vec::new();
        if let Some(key) = self.active_stream_key()
            && let Some(msgs) = self.messages.get(&key)
        {
            for m in msgs {
                for a in &m.attachments {
                    if (a.is_image() || a.is_video()) && !items.iter().any(|x| x.id == a.id) {
                        items.push(a.clone());
                    }
                }
            }
        }
        let index = if let Some(pos) = items.iter().position(|a| a.id == att_id) {
            pos
        } else if let Some(meta) = self.attachment_meta.get(att_id).cloned() {
            items.clear();
            items.push(meta);
            0
        } else {
            items.clear();
            items.push(Attachment {
                id: att_id.to_owned(),
                filename: "image".into(),
                mime: "image/png".into(),
                size: 0,
            });
            0
        };
        let mut viewer = MediaViewer {
            items,
            index,
            zoom: 1.0,
            pan: Vec2::default(),
            rot_turns: 0,
            loupe: false,
            right_loupe: false,
            dragging: false,
            drag_start: Vec2::default(),
            drag_pan_start: Vec2::default(),
            drag_moved: false,
            touches: Vec::new(),
            pinch_active: false,
            touch_start: Vec2::default(),
            touch_pan_start: Vec2::default(),
            touch_swipe_x: 0.0,
            touch_swipe_y: 0.0,
            touch_moved: false,
            last_tap_ms: 0,
            last_tap_pos: Vec2::default(),
            stage_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            image_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            web_video_active: false,
        };
        viewer.reset_view();
        self.media_viewer = Some(viewer);
        #[cfg(target_arch = "wasm32")]
        crate::platform::set_web_rel_link_visible(false);
        self.sync_viewer_media();
    }

    fn step_media_viewer(&mut self, delta: i32) {
        if let Some(v) = &mut self.media_viewer {
            if v.items.len() <= 1 {
                return;
            }
            let n = v.items.len() as isize;
            let next = (v.index as isize + delta as isize).rem_euclid(n) as usize;
            v.index = next;
            v.reset_view();
        }
        self.sync_viewer_media();
    }

    fn close_media_viewer(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            if self.media_viewer.as_ref().is_some_and(|v| v.web_video_active) {
                crate::platform::close_web_video_viewer();
            }
            crate::platform::set_web_rel_link_visible(true);
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        {
            self.video_player = None;
            self.renderer.remove_yuv("video:player");
        }
        self.video_dragging_seek = false;
        self.media_viewer = None;
    }

    fn sync_viewer_media(&mut self) {
        let Some(att) = self
            .media_viewer
            .as_ref()
            .and_then(|v| v.current().cloned())
        else {
            return;
        };
        self.ensure_attachment_download(&att);
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        {
            self.video_player = None;
            self.renderer.remove_yuv("video:player");
            if att.is_video()
                && let Some(bytes) = self.attachment_bytes.get(&att.id)
            {
                if let Ok(player) = crate::video::DesktopVideoPlayer::open(
                    &att.id,
                    &att.filename,
                    bytes,
                    self.waker.clone(),
                ) {
                    if player.duration_secs() > 0.0 {
                        self.video_durations
                            .insert(att.id.clone(), player.duration_secs());
                    }
                    self.video_player = Some(player);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            if att.is_video() {
                if let Some(bytes) = self.attachment_bytes.get(&att.id) {
                    let (has_prev, has_next, meta) = {
                        let v = self.media_viewer.as_ref().unwrap();
                        let pos = if v.items.len() > 1 {
                            format!("{} / {}  ·  ", v.index + 1, v.items.len())
                        } else {
                            String::new()
                        };
                        (
                            v.items.len() > 1,
                            v.items.len() > 1,
                            format!("{pos}{}", fmt_size(att.size)),
                        )
                    };
                    crate::platform::open_web_video_viewer(
                        &att.id,
                        &att.filename,
                        &att.mime,
                        bytes,
                        &meta,
                        has_prev,
                        has_next,
                    );
                    if let Some(v) = &mut self.media_viewer {
                        v.web_video_active = true;
                    }
                }
            } else if self.media_viewer.as_ref().is_some_and(|v| v.web_video_active) {
                crate::platform::close_web_video_viewer();
                if let Some(v) = &mut self.media_viewer {
                    v.web_video_active = false;
                }
            }
        }
    }

    fn zoom_viewer_at(&mut self, factor: f32, anchor: Vec2) {
        let Some(v) = &mut self.media_viewer else {
            return;
        };
        let old_zoom = v.zoom;
        let new_zoom = (old_zoom * factor).clamp(0.5, 12.0);
        if (new_zoom - old_zoom).abs() < 1e-4 {
            return;
        }
        if new_zoom <= 1.01 {
            v.zoom = new_zoom;
            v.pan = Vec2::default();
            return;
        }
        let cx = v.stage_rect.x + v.stage_rect.width * 0.5;
        let cy = v.stage_rect.y + v.stage_rect.height * 0.5;
        let rel_x = anchor.x - cx - v.pan.x;
        let rel_y = anchor.y - cy - v.pan.y;
        let ratio = new_zoom / old_zoom;
        v.zoom = new_zoom;
        v.pan.x -= rel_x * (ratio - 1.0);
        v.pan.y -= rel_y * (ratio - 1.0);
    }

    fn toggle_viewer_zoom_at(&mut self, anchor: Vec2) {
        let Some(v) = &mut self.media_viewer else {
            return;
        };
        if v.zoom > 1.05 {
            v.zoom = 1.0;
            v.pan = Vec2::default();
        } else {
            let target_zoom = if let Some((iw, ih)) =
                v.current().and_then(|a| self.renderer.image_size(&a.id))
            {
                let (ew, eh) = if v.rot_turns % 2 == 1 {
                    (ih as f32, iw as f32)
                } else {
                    (iw as f32, ih as f32)
                };
                let fit = (v.stage_rect.width / ew)
                    .min(v.stage_rect.height / eh)
                    .min(1.0);
                (1.0 / fit.max(0.1)).max(2.5).min(6.0)
            } else {
                2.5
            };
            self.zoom_viewer_at(target_zoom, anchor);
        }
    }

    fn ensure_attachment_id_download(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        let Some(profile) = self.store.active_profile().cloned() else {
            return;
        };
        if self.requested_attachments.insert(id.to_owned()) {
            self.net.send(NetCommand::DownloadAttachment {
                server_url: profile.url,
                token: profile.access_token,
                attachment_id: id.to_owned(),
            });
        }
    }

    fn ensure_attachment_download(&mut self, att: &Attachment) {
        self.attachment_meta.insert(att.id.clone(), att.clone());
        let want_preview = is_text_previewable(att);
        if (att.is_image() || att.is_video() || want_preview)
            && self.requested_attachments.insert(att.id.clone())
        {
            if want_preview {
                self.previewable_attachments.insert(att.id.clone());
            }
            if let Some(profile) = self.store.active_profile().cloned() {
                self.net.send(NetCommand::DownloadAttachment {
                    server_url: profile.url,
                    token: profile.access_token,
                    attachment_id: att.id.clone(),
                });
            }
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
                LocalAction::VoiceSpeaking {
                    device_id,
                    speaking,
                } => {
                    if speaking {
                        self.speaking_devices.insert(device_id);
                    } else {
                        self.speaking_devices.remove(&device_id);
                    }
                }
                LocalAction::StreamChanged(streaming) => {
                    self.voice_streaming = streaming;
                    if let Some(self_dev) = self.self_device_id.clone() {
                        if streaming {
                            self.watching_streams.insert(self_dev);
                        } else {
                            self.watching_streams.remove(&self_dev);
                        }
                        let watched: Vec<String> = self.watching_streams.iter().cloned().collect();
                        self.voice.set_watched_streams(&watched);
                    }
                    self.send_voice_state();
                }
                LocalAction::ClearWatchedStreams => {
                    self.watching_streams.clear();
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                LocalAction::VideoStreamFrame { device_id, frame } => {
                    if self.active_voice_channel_id.is_some() {
                        let key = format!("stream:{device_id}");
                        if self.renderer.update_yuv420_frame(
                            ctx,
                            &key,
                            frame.width,
                            frame.height,
                            &frame.y,
                            &frame.u,
                            &frame.v,
                        ) && !self.active_streams.iter().any(|d| d == &device_id)
                        {
                            self.active_streams.push(device_id);
                        }
                    }
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::ImeSync {
                    text,
                    anchor_u16,
                    focus_u16,
                    comp_start_u16,
                    comp_end_u16,
                } => {
                    let in_composer = self.modal.is_none() && self.focus == Focus::Composer;
                    if let Some(inp) = self.active_input_mut() {
                        let changed = inp.sync_from_web_ime(
                            &text,
                            anchor_u16,
                            focus_u16,
                            comp_start_u16,
                            comp_end_u16,
                        );
                        if changed && in_composer {
                            self.maybe_send_typing();
                        }
                    }
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::ImeEnter(shift) => {
                    self.handle_enter_key(shift, ctx);
                    self.sync_web_ime_from_active();
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::PasteText(text) => {
                    let in_composer = self.modal.is_none() && self.focus == Focus::Composer;
                    if let Some(inp) = self.active_input_mut() {
                        inp.replace(&text);
                        if in_composer {
                            self.maybe_send_typing();
                        }
                    }
                    self.sync_web_ime_from_active();
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::PasteImage {
                    filename,
                    mime,
                    bytes,
                } => {
                    let target = if matches!(self.modal, Some(Modal::Feedback { .. })) {
                        Some(UploadTarget::Feedback)
                    } else if matches!(self.modal, Some(Modal::Settings { .. })) {
                        Some(UploadTarget::Avatar)
                    } else if matches!(self.modal, Some(Modal::EmojiManager { .. })) {
                        Some(UploadTarget::CustomEmoji)
                    } else if self.modal.is_none()
                        && self.forum_compose_open
                        && self.active_thread_id.is_none()
                    {
                        Some(UploadTarget::ForumThumbnail)
                    } else if self.modal.is_none() && self.active_stream_key().is_some() {
                        Some(UploadTarget::Composer)
                    } else {
                        None
                    };
                    if let Some(target) = target {
                        if target == UploadTarget::CustomEmoji {
                            self.load_emoji_candidate(ctx, &filename, bytes);
                        } else if target == UploadTarget::Avatar {
                            self.open_avatar_crop(ctx, bytes);
                        } else if let Err(err) = Self::check_upload_size(bytes.len()) {
                            self.set_toast(err);
                        } else if let Some(profile) = self.store.active_profile().cloned() {
                            self.upload_target = target;
                            if target == UploadTarget::Composer {
                                self.focus = Focus::Composer;
                            }
                            self.net.send(NetCommand::UploadAttachment {
                                server_url: profile.url,
                                token: profile.access_token,
                                filename,
                                mime,
                                bytes,
                            });
                            self.set_toast(match target {
                                UploadTarget::Avatar => "Uploading pasted avatar...".into(),
                                UploadTarget::ForumThumbnail => "Uploading pasted thumbnail...".into(),
                                _ => "Uploading pasted image...".into(),
                            });
                        } else if let Some(Modal::Feedback { error, .. }) = &mut self.modal {
                            *error = Some("Sign in first to attach screenshots".into());
                        }
                    }
                }
                #[cfg(any(target_arch = "wasm32", target_os = "android"))]
                LocalAction::UploadPickedFile {
                    filename,
                    mime,
                    bytes,
                } => {
                    if self.upload_target == UploadTarget::CustomEmoji
                        && matches!(self.modal, Some(Modal::EmojiManager { .. }))
                    {
                        self.load_emoji_candidate(ctx, &filename, bytes);
                    } else if self.upload_target == UploadTarget::Avatar {
                        self.open_avatar_crop(ctx, bytes);
                    } else if let Err(err) = Self::check_upload_size(bytes.len()) {
                        self.set_toast(err);
                    } else if let Some(profile) = self.store.active_profile().cloned() {
                        let mime = if mime.is_empty() || mime == "application/octet-stream" {
                            guess_mime(&filename).to_owned()
                        } else {
                            mime
                        };
                        self.net.send(NetCommand::UploadAttachment {
                            server_url: profile.url,
                            token: profile.access_token,
                            filename,
                            mime,
                            bytes,
                        });
                        self.set_toast(match self.upload_target {
                            UploadTarget::Avatar => "Uploading profile picture...".into(),
                            UploadTarget::ForumThumbnail => "Uploading thumbnail...".into(),
                            _ => "Uploading attachment...".into(),
                        });
                    }
                }
                #[cfg(target_os = "android")]
                LocalAction::UploadError(msg) => {
                    self.set_toast(msg);
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::DropFile {
                    filename,
                    mime,
                    bytes,
                } => {
                    self.open_drop_confirm(ctx, filename, mime, bytes);
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::DragHover(over) => {
                    self.drag_hover = over;
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::DecodedImage {
                    id,
                    width,
                    height,
                    rgba,
                } => {
                    self.renderer.upload_rgba(ctx, id, width, height, &rgba);
                }
                LocalAction::VideoPoster {
                    id,
                    width,
                    height,
                    rgba,
                    duration,
                } => {
                    if duration > 0.0 {
                        self.video_durations.insert(id.clone(), duration);
                    }
                    self.renderer
                        .upload_rgba(ctx, format!("poster:{id}"), width, height, &rgba);
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::WebMediaNav(delta) => {
                    self.step_media_viewer(delta);
                }
                #[cfg(target_arch = "wasm32")]
                LocalAction::WebMediaClosed => {
                    self.media_viewer = None;
                    crate::platform::set_web_rel_link_visible(true);
                }
            }
        }

        let events = self.net.drain_events();
        if !events.is_empty() {
            changed = true;
        }
        for ev in events {
            match ev {
                NetEvent::InviteInspected {
                    server_url,
                    code,
                    info,
                } => {
                    let kind = if info.kind != InviteKind::Join {
                        info.kind
                    } else if info.is_pair {
                        InviteKind::Pair
                    } else {
                        InviteKind::Join
                    };
                    match kind {
                        InviteKind::Pair => {
                            self.modal = Some(Modal::ConnectInvite(JoinStep::Pairing {
                                server_name: info.server_name,
                                member_handle: info.member_handle,
                            }));
                            self.focus = Focus::None;
                            self.net.send(NetCommand::RedeemInvite {
                                server_url,
                                code,
                                handle: None,
                                passphrase: None,
                                device_label: client_device_label().into(),
                            });
                        }
                        InviteKind::Recovery => {
                            self.modal = Some(Modal::ConnectInvite(JoinStep::ResetPassphrase {
                                server_url,
                                server_name: info.server_name,
                                code,
                                member_handle: info
                                    .member_handle
                                    .unwrap_or_else(|| "member".into()),
                                passphrase: Editor::single(""),
                                error: None,
                                busy: false,
                            }));
                            self.focus = Focus::ModalField;
                        }
                        InviteKind::Join => {
                            self.modal = Some(Modal::ConnectInvite(JoinStep::ChooseHandle {
                                server_url,
                                server_name: info.server_name,
                                code,
                                focused_field: 0,
                                handle: Editor::single(""),
                                passphrase: Editor::single(""),
                                error: None,
                                busy: false,
                            }));
                            self.focus = Focus::ModalField;
                        }
                    }
                }
                NetEvent::InviteInspectFailed { message, .. } => {
                    self.modal = Some(Modal::ConnectInvite(JoinStep::Rejected {
                        web_origin: initial_web_origin(),
                        message,
                    }));
                    self.focus = Focus::None;
                }
                NetEvent::Redeemed {
                    server_url,
                    response,
                } => {
                    clear_web_invite_hash();
                    let name = match &self.modal {
                        Some(Modal::ConnectInvite(JoinStep::ChooseHandle { server_name, .. }))
                        | Some(Modal::ConnectInvite(JoinStep::ResetPassphrase {
                            server_name,
                            ..
                        }))
                        | Some(Modal::ConnectInvite(JoinStep::Pairing { server_name, .. }))
                            if !server_name.trim().is_empty() =>
                        {
                            server_name.clone()
                        }
                        _ => server_url
                            .trim_start_matches("https://")
                            .trim_start_matches("http://")
                            .trim_end_matches('/')
                            .to_owned(),
                    };
                    self.store.upsert_profile(ServerProfile {
                        name,
                        url: server_url,
                        access_token: response.access_token,
                        member_id: response.member.id.clone(),
                        handle: response.member.handle.clone(),
                    });
                    self.modal = None;
                    self.focus = Focus::Composer;
                    self.set_toast(format!("Joined as {}", response.member.handle));
                    self.connect_active();
                }
                NetEvent::Connected => {
                    self.conn_state = ConnState::Connecting;
                    self.ping_rtt_ms = None;
                    self.status_line = "Authenticating...".into();
                }
                NetEvent::PingRtt(ms) => {
                    self.ping_rtt_ms = Some(ms);
                }
                NetEvent::Reconnecting { attempt, wait_secs } => {
                    self.connected = false;
                    self.ping_rtt_ms = None;
                    self.conn_state = ConnState::Reconnecting { attempt, wait_secs };
                    self.status_line = format!("Reconnecting in {wait_secs}s...");
                }
                NetEvent::Disconnected(reason) => {
                    self.connected = false;
                    self.ping_rtt_ms = None;
                    self.loading_older.clear();
                    self.conn_state = ConnState::Offline(reason.clone());
                    self.status_line = reason;
                    if let Some(ch_id) = self.active_voice_channel_id.take() {
                        self.rejoin_voice_channel_id = Some(ch_id);
                    }
                    self.voice.leave();
                    for dev in self.active_streams.drain(..) {
                        self.renderer.remove_stream(&dev);
                    }
                }
                NetEvent::Paired(info) => {
                    if let Some(Modal::Settings {
                        pair_info,
                        pair_status,
                        ..
                    }) = &mut self.modal
                    {
                        *pair_info = Some(info);
                        *pair_status = Some("Single-use pair link ready (expires in 10 min)".into());
                    } else {
                        self.open_settings_modal(0);
                        if let Some(Modal::Settings {
                            pair_info,
                            pair_status,
                            ..
                        }) = &mut self.modal
                        {
                            *pair_info = Some(info);
                            *pair_status =
                                Some("Single-use pair link ready (expires in 10 min)".into());
                        }
                    }
                }
                NetEvent::AttachmentUploaded(att) => {
                    if let Some((key, reply_to, caption)) = self.pending_confirm_send.take() {
                        self.renderer.remove_image("__drop_preview__");
                        if matches!(self.modal, Some(Modal::ConfirmUpload { .. })) {
                            self.modal = None;
                            self.focus = Focus::Composer;
                        }
                        self.composer.clear();
                        #[cfg(target_arch = "wasm32")]
                        self.sync_web_ime_from_active();
                        self.body_scroll.stop();
                        self.stick_to_bottom = true;
                        self.toast = None;
                        self.enqueue_send_message(key, reply_to, caption, vec![att.id]);
                    } else if self.upload_target == UploadTarget::Avatar {
                        self.upload_target = UploadTarget::Composer;
                        self.ensure_attachment_download(&att);
                        self.net
                            .send(NetCommand::Send(ClientFrame::UpdateAvatar {
                                attachment_id: Some(att.id),
                            }));
                        self.set_toast("Profile picture updated".into());
                    } else if self.upload_target == UploadTarget::ForumThumbnail
                        && self.forum_compose_open
                    {
                        self.upload_target = UploadTarget::Composer;
                        self.ensure_attachment_download(&att);
                        self.set_toast(format!("Thumbnail set: {}", att.filename));
                        self.forum_thumbnail = Some(att);
                    } else if self.upload_target == UploadTarget::ForumAttachment
                        && self.forum_compose_open
                    {
                        self.upload_target = UploadTarget::Composer;
                        self.ensure_attachment_download(&att);
                        self.set_toast(format!("Attached {}", att.filename));
                        self.forum_attachments.push(att);
                    } else if self.upload_target == UploadTarget::CustomEmoji
                        && matches!(self.modal, Some(Modal::EmojiManager { .. }))
                    {
                        self.upload_target = UploadTarget::Composer;
                        if !att.is_image() {
                            if let Some(Modal::EmojiManager { error, busy, .. }) = &mut self.modal {
                                *error = Some("Custom emoji must be an image or GIF".into());
                                *busy = false;
                            }
                        } else {
                            self.ensure_attachment_download(&att);
                            let mut send_frame = None;
                            if let Some(Modal::EmojiManager {
                                editing_id,
                                name,
                                error,
                                busy,
                                ..
                            }) = &mut self.modal
                            {
                                match normalize_emoji_name(&name.text) {
                                    Ok(normalized) => {
                                        *error = None;
                                        if let Some(emoji_id) = editing_id.clone() {
                                            send_frame = Some(ClientFrame::UpdateEmoji {
                                                emoji_id,
                                                name: normalized,
                                                attachment_id: att.id,
                                            });
                                        } else {
                                            send_frame = Some(ClientFrame::CreateEmoji {
                                                name: normalized,
                                                attachment_id: att.id,
                                            });
                                        }
                                    }
                                    Err(msg) => {
                                        *error = Some(msg.into());
                                        *busy = false;
                                    }
                                }
                            }
                            if let Some(frame) = send_frame {
                                self.net.send(NetCommand::Send(frame));
                            }
                        }
                    } else if let Some(Modal::Feedback {
                        attachments, error, ..
                    }) = &mut self.modal
                    {
                        let name = att.filename.clone();
                        *error = None;
                        let dl = att.clone();
                        attachments.push(att);
                        self.upload_target = UploadTarget::Composer;
                        self.ensure_attachment_download(&dl);
                        self.set_toast(format!("Attached {name}"));
                    } else {
                        self.upload_target = UploadTarget::Composer;
                        self.ensure_attachment_download(&att);
                        self.set_toast(format!("Attached {}", att.filename));
                        self.pending_attachments.push(att);
                    }
                }
                NetEvent::AttachmentDownloaded { id, bytes } => {
                    self.attachment_bytes.insert(id.clone(), bytes.clone());
                    let mut emoji_preview_ready = false;
                    if let Some(Modal::EmojiManager {
                        existing_attachment_id: Some(aid),
                        raw_bytes,
                        ..
                    }) = &mut self.modal
                    {
                        if aid == &id && raw_bytes.is_none() {
                            *raw_bytes = Some(bytes.clone());
                            emoji_preview_ready = true;
                        }
                    }
                    if emoji_preview_ready {
                        self.refresh_emoji_preview(ctx);
                    }
                    let meta = self.attachment_meta.get(&id).cloned();
                    if self.previewable_attachments.contains(&id) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            self.text_previews.insert(id, text);
                        }
                    } else if meta.as_ref().is_some_and(Attachment::is_video) {
                        let m = meta.unwrap();
                        let actions = self.local_actions.clone();
                        let waker = self.waker.clone();
                        extract_video_poster(
                            id.clone(),
                            m.filename,
                            m.mime,
                            bytes,
                            move |aid, w, h, rgba, duration| {
                                actions.lock().unwrap().push(LocalAction::VideoPoster {
                                    id: aid,
                                    width: w,
                                    height: h,
                                    rgba,
                                    duration,
                                });
                                waker.wake();
                            },
                        );
                        if self
                            .media_viewer
                            .as_ref()
                            .and_then(|v| v.current())
                            .is_some_and(|a| a.id == id)
                        {
                            self.sync_viewer_media();
                        }
                    } else if !self.renderer.upload_image(ctx, id.clone(), &bytes) {
                        #[cfg(target_arch = "wasm32")]
                        {
                            let mime = meta
                                .as_ref()
                                .map(|m| m.mime.clone())
                                .unwrap_or_else(|| "image/avif".into());
                            let actions = self.local_actions.clone();
                            let waker = self.waker.clone();
                            crate::platform::decode_web_image(
                                id,
                                mime,
                                bytes,
                                move |aid, w, h, rgba| {
                                    actions.lock().unwrap().push(LocalAction::DecodedImage {
                                        id: aid,
                                        width: w,
                                        height: h,
                                        rgba,
                                    });
                                    waker.wake();
                                },
                            );
                        }
                    }
                }
                NetEvent::FeedbackSent => {
                    self.feedback_draft_text.clear();
                    self.feedback_draft_attachments.clear();
                    let return_connect = match self.modal.take() {
                        Some(Modal::Feedback {
                            return_to_connect, ..
                        }) => return_to_connect,
                        other => {
                            self.modal = other;
                            None
                        }
                    };
                    if let Some(step) = return_connect {
                        self.focus = match &*step {
                            JoinStep::EnterInvite { .. }
                            | JoinStep::ChooseHandle { .. }
                            | JoinStep::ResetPassphrase { .. } => Focus::ModalField,
                            _ => Focus::None,
                        };
                        self.modal = Some(Modal::ConnectInvite(*step));
                    } else {
                        self.focus = Focus::None;
                    }
                    self.set_toast("Feedback sent — thanks!".into());
                }
                NetEvent::PassphraseUpdated => {
                    self.self_has_passphrase = true;
                    if matches!(self.modal, Some(Modal::SetPassphrase { .. })) {
                        self.modal = None;
                        self.focus = if self.active_stream_key().is_some() {
                            Focus::Composer
                        } else {
                            Focus::None
                        };
                    }
                    self.set_toast("Passphrase saved — you can now sign in on other devices".into());
                }
                NetEvent::PassphraseFailed(msg) => {
                    if let Some(Modal::SetPassphrase { error, busy, .. }) = &mut self.modal {
                        *error = Some(msg);
                        *busy = false;
                    } else {
                        self.set_toast(msg);
                    }
                }
                NetEvent::Error(msg) => {
                    if let Some(Modal::ConnectInvite(step)) = &mut self.modal {
                        match step {
                            JoinStep::ChooseHandle { error, busy, .. }
                            | JoinStep::ResetPassphrase { error, busy, .. }
                            | JoinStep::EnterInvite { error, busy, .. } => {
                                *error = Some(msg);
                                *busy = false;
                            }
                            JoinStep::Checking { .. } | JoinStep::Pairing { .. } => {
                                *step = JoinStep::Rejected {
                                    web_origin: initial_web_origin(),
                                    message: msg,
                                };
                            }
                            JoinStep::Rejected { message, .. } => {
                                *message = msg;
                            }
                        }
                    } else if let Some(Modal::Feedback { error, busy, .. }) = &mut self.modal {
                        *error = Some(msg);
                        *busy = false;
                    } else if let Some(Modal::ConfirmUpload { error, busy, .. }) = &mut self.modal {
                        self.pending_confirm_send = None;
                        *error = Some(msg);
                        *busy = false;
                    } else if let Some(Modal::SetPassphrase { error, busy, .. }) = &mut self.modal {
                        *error = Some(msg);
                        *busy = false;
                    } else if let Some(Modal::Settings { pair_status, .. }) = &mut self.modal {
                        *pair_status = Some(msg);
                    } else if let Some(Modal::EmojiManager { error, busy, .. }) = &mut self.modal {
                        *error = Some(msg);
                        *busy = false;
                    } else {
                        self.set_toast(msg);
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
                protocol_version,
                server_name,
                member,
                device_id,
                channels,
                members,
                online_member_ids,
                voice_participants,
                ice_servers,
                recent_threads,
                pinned_thread_ids,
                custom_emojis,
                read_states,
                has_passphrase,
            } => {
                self.connected = true;
                self.self_has_passphrase = has_passphrase;
                self.updater.check_now();
                if protocol_version > vibecord_proto::PROTOCOL_VERSION {
                    self.set_toast(format!(
                        "Server uses newer protocol v{protocol_version} — click Update to upgrade"
                    ));
                }
                if self.pending_web_invite.take().is_some() {
                    clear_web_invite_hash();
                }
                if !server_name.trim().is_empty() {
                    self.server_name = server_name.clone();
                    if let Some(prof) = self.store.profiles.get_mut(self.store.active) {
                        if prof.name != server_name {
                            prof.name = server_name;
                            self.store.save();
                        }
                    }
                }
                self.connected = true;
                self.conn_state = ConnState::Live;
                self.updater.check_if_stale(60);
                self.status_line = format!("Connected as {}", member.handle);
                let is_user = member.kind == MemberKind::User;
                self.self_member = Some(member);
                if is_user
                    && !has_passphrase
                    && !self.passphrase_prompt_dismissed
                    && self.modal.is_none()
                {
                    self.modal = Some(Modal::SetPassphrase {
                        has_existing: false,
                        prompted: true,
                        focused_field: 0,
                        current: Editor::single(""),
                        next: Editor::single(""),
                        revoke_others: false,
                        error: None,
                        busy: false,
                    });
                    self.focus = Focus::ModalField;
                }
                self.self_device_id = Some(device_id.clone());
                self.ice_servers = ice_servers.clone();
                self.voice_participants = voice_participants;

                let actions_sig = self.local_actions.clone();
                let waker_sig = self.waker.clone();
                let actions_st = self.local_actions.clone();
                let waker_st = self.waker.clone();
                let actions_sp = self.local_actions.clone();
                let waker_sp = self.waker.clone();
                let actions_wc = self.local_actions.clone();
                let waker_wc = self.waker.clone();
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
                    move |dev_id, speaking| {
                        actions_sp
                            .lock()
                            .unwrap()
                            .push(LocalAction::VoiceSpeaking {
                                device_id: dev_id,
                                speaking,
                            });
                        waker_sp.wake();
                    },
                    move || {
                        actions_wc
                            .lock()
                            .unwrap()
                            .push(LocalAction::ClearWatchedStreams);
                        waker_wc.wake();
                    },
                );
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                {
                    let actions_vf = self.local_actions.clone();
                    let waker_vf = self.waker.clone();
                    self.voice.set_video_frame_cb(move |device_id, frame| {
                        actions_vf
                            .lock()
                            .unwrap()
                            .push(LocalAction::VideoStreamFrame { device_id, frame });
                        waker_vf.wake();
                    });
                }

                self.channels = channels;
                self.custom_emojis = custom_emojis;
                self.read_states = read_states;
                self.sync_custom_emojis();
                if let Some(rejoin_ch) = self.rejoin_voice_channel_id.take()
                    && self
                        .channels
                        .iter()
                        .any(|c| c.id == rejoin_ch && c.kind == ChannelKind::Voice)
                {
                    self.join_voice_channel(rejoin_ch);
                }
                let avatar_ids: Vec<String> = members
                    .iter()
                    .filter_map(|m| m.avatar_attachment_id.clone())
                    .collect();
                self.members = members.into_iter().map(|m| (m.id.clone(), m)).collect();
                for aid in avatar_ids {
                    self.ensure_attachment_id_download(&aid);
                }
                self.pinned_thread_ids = pinned_thread_ids;
                self.threads.clear();
                let mut thumb_ids = Vec::new();
                for th in recent_threads {
                    if let Some(tid) = &th.thumbnail_attachment_id {
                        thumb_ids.push(tid.clone());
                    }
                    self.threads.entry(th.channel_id.clone()).or_default().push(th);
                }
                for list in self.threads.values_mut() {
                    list.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
                }
                for tid in thumb_ids {
                    self.ensure_attachment_id_download(&tid);
                }
                self.online_members = online_member_ids.into_iter().collect();
                let keep_channel = self
                    .active_channel_id
                    .as_ref()
                    .filter(|id| self.channels.iter().any(|c| &c.id == *id))
                    .cloned();
                if let Some(ch_id) = keep_channel {
                    let prev_thread = self.active_thread_id.clone();
                    self.select_channel(ch_id.clone());
                    if let Some(tid) = prev_thread {
                        self.active_thread_id = Some(tid.clone());
                        let last_seq = self
                            .messages
                            .get(&StreamKey {
                                channel_id: ch_id.clone(),
                                thread_id: Some(tid.clone()),
                            })
                            .and_then(|v| v.last())
                            .map(|m| m.seq);
                        self.net.send(NetCommand::Send(ClientFrame::Subscribe {
                            channel_id: ch_id,
                            thread_id: Some(tid),
                            before_seq: None,
                            after_seq: last_seq,
                            limit: Some(80),
                        }));
                    }
                } else if let Some(first) = self
                    .channels
                    .iter()
                    .find(|c| c.kind != ChannelKind::Voice)
                    .cloned()
                {
                    self.select_channel(first.id);
                }
            }
            ServerFrame::ReadStateUpdated { channel_id, seq } => {
                let entry = self.read_states.entry(channel_id.clone()).or_insert(0);
                if seq > *entry {
                    *entry = seq;
                }
                if let Some(msgs) = self.messages.get(&StreamKey {
                    channel_id: channel_id.clone(),
                    thread_id: None,
                }) {
                    if msgs.last().is_none_or(|m| m.seq <= *entry) {
                        self.unread_counts.remove(&channel_id);
                        self.mention_counts.remove(&channel_id);
                    }
                }
            }
            ServerFrame::History {
                channel_id,
                thread_id,
                messages,
                has_more,
                pinned_messages,
            } => {
                for m in &messages {
                    self.ensure_image_downloads(&m.attachments);
                }
                for m in &pinned_messages {
                    self.ensure_image_downloads(&m.attachments);
                }
                let self_id = self.self_member.as_ref().map(|m| m.id.as_str());
                if let Some(sid) = self_id {
                    self.outbox.retain(|e| {
                        !(e.channel_id == channel_id
                            && e.thread_id == thread_id
                            && messages.iter().any(|m| {
                                m.author_id == sid
                                    && m.body == e.body
                                    && (m.created_at - e.created_at).abs() <= 120
                            }))
                    });
                }
                let key = StreamKey {
                    channel_id: channel_id.clone(),
                    thread_id: thread_id.clone(),
                };
                let was_loading_older = self.loading_older.remove(&key);
                let is_forward_append = self
                    .messages
                    .get(&key)
                    .and_then(|v| v.last())
                    .zip(messages.first())
                    .is_some_and(|(existing_last, incoming_first)| {
                        incoming_first.seq > existing_last.seq
                    });
                let is_backward_prepend = self
                    .messages
                    .get(&key)
                    .and_then(|v| v.first())
                    .zip(messages.last())
                    .is_some_and(|(existing_first, incoming_last)| {
                        incoming_last.seq < existing_first.seq
                    });
                if is_backward_prepend {
                    let list = self.messages.entry(key.clone()).or_default();
                    let anchor_id = list.first().map(|m| m.id.clone());
                    let existing_ids: HashSet<String> = list.iter().map(|m| m.id.clone()).collect();
                    let mut combined: Vec<Message> = messages
                        .into_iter()
                        .filter(|m| !existing_ids.contains(&m.id))
                        .collect();
                    let added = combined.len();
                    combined.append(list);
                    *list = combined;
                    self.has_more_history.insert(key.clone(), has_more);
                    if added > 0
                        && self.active_stream_key().as_ref() == Some(&key)
                        && let Some(aid) = anchor_id
                    {
                        self.pending_prepend_anchor = Some((key.clone(), aid));
                    }
                } else if was_loading_older && messages.is_empty() {
                    self.has_more_history.insert(key.clone(), false);
                } else if is_forward_append {
                    let list = self.messages.entry(key.clone()).or_default();
                    for m in messages {
                        if !list.iter().any(|e| e.id == m.id) {
                            list.push(m);
                        }
                    }
                } else {
                    self.messages.insert(key.clone(), messages);
                    self.has_more_history.insert(key.clone(), has_more);
                    self.stick_to_bottom = true;
                }
                if thread_id.is_none()
                    && self.active_channel_id.as_deref() == Some(channel_id.as_str())
                    && self.active_thread_id.is_none()
                    && let Some(max_seq) = self.messages.get(&key).and_then(|v| v.last()).map(|m| m.seq)
                {
                    let prev = self.read_states.get(&channel_id).copied().unwrap_or(0);
                    if max_seq > prev {
                        self.read_states.insert(channel_id.clone(), max_seq);
                        self.net.send(NetCommand::Send(ClientFrame::MarkRead {
                            channel_id,
                            seq: max_seq,
                        }));
                    }
                }
                self.pinned_messages.insert(key.clone(), pinned_messages);
                self.flush_outbox_for_stream(&key);
            }
            ServerFrame::Threads {
                channel_id,
                threads,
            } => {
                let thumb_ids: Vec<String> = threads
                    .iter()
                    .filter_map(|t| t.thumbnail_attachment_id.clone())
                    .collect();
                for tid in thumb_ids {
                    self.ensure_attachment_id_download(&tid);
                }
                self.threads.insert(channel_id, threads);
            }
            ServerFrame::ThreadCreated {
                thread,
                first_message,
                ..
            } => {
                self.ensure_image_downloads(&first_message.attachments);
                if let Some(tid) = &thread.thumbnail_attachment_id {
                    self.ensure_attachment_id_download(tid);
                }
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
            ServerFrame::ThreadUpdated { thread } => {
                if let Some(tid) = &thread.thumbnail_attachment_id {
                    self.ensure_attachment_id_download(tid);
                }
                let list = self.threads.entry(thread.channel_id.clone()).or_default();
                if let Some(slot) = list.iter_mut().find(|t| t.id == thread.id) {
                    *slot = thread;
                } else {
                    list.push(thread);
                }
                list.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
            }
            ServerFrame::PinnedThreadsUpdated { thread_ids } => {
                self.pinned_thread_ids = thread_ids;
            }
            ServerFrame::MessageCreated {
                message,
                client_nonce,
            } => {
                self.ensure_image_downloads(&message.attachments);
                let is_self = self
                    .self_member
                    .as_ref()
                    .is_some_and(|m| m.id == message.author_id);
                if let Some(nonce) = client_nonce.as_deref() {
                    self.outbox.retain(|e| e.client_nonce != nonce);
                } else if is_self {
                    if let Some(pos) = self.outbox.iter().position(|e| {
                        e.channel_id == message.channel_id
                            && e.thread_id == message.thread_id
                            && e.body == message.body
                    }) {
                        self.outbox.remove(pos);
                    }
                }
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
                        list.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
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
                self.pending_edits
                    .retain(|(id, body, _)| !(id == &message.id && body == &message.body));
                let key = StreamKey {
                    channel_id: message.channel_id.clone(),
                    thread_id: message.thread_id.clone(),
                };
                if let Some(msgs) = self.messages.get_mut(&key) {
                    if let Some(slot) = msgs.iter_mut().find(|m| m.id == message.id) {
                        *slot = message.clone();
                    }
                }
                let pins = self.pinned_messages.entry(key).or_default();
                if message.pinned {
                    if let Some(slot) = pins.iter_mut().find(|m| m.id == message.id) {
                        *slot = message;
                    } else {
                        pins.insert(0, message);
                    }
                } else {
                    pins.retain(|m| m.id != message.id);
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
                if let Some(pins) = self.pinned_messages.get_mut(&key) {
                    pins.retain(|m| m.id != message_id);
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
            ServerFrame::ChannelsReordered { channels } => {
                self.channels = channels;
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
                if let Some(aid) = &member.avatar_attachment_id {
                    self.ensure_attachment_id_download(aid);
                }
                self.members.insert(member.id.clone(), member);
            }
            ServerFrame::MemberUpdated { member } => {
                if let Some(aid) = &member.avatar_attachment_id {
                    self.ensure_attachment_id_download(aid);
                }
                let is_self = self
                    .self_member
                    .as_ref()
                    .is_some_and(|m| m.id == member.id);
                if is_self {
                    let handle_changed = self
                        .self_member
                        .as_ref()
                        .is_some_and(|m| m.handle != member.handle);
                    let bio_changed = self
                        .self_member
                        .as_ref()
                        .is_some_and(|m| m.bio != member.bio);
                    self.self_member = Some(member.clone());
                    self.connected = true;
                    self.conn_state = ConnState::Live;
                    self.status_line = format!("Connected as {}", member.handle);
                    if let Some(prof) = self.store.profiles.get_mut(self.store.active) {
                        prof.handle = member.handle.clone();
                        self.store.save();
                    }
                    if let Some(Modal::Settings {
                        handle,
                        handle_status,
                        bio,
                        bio_status,
                        ..
                    }) = &mut self.modal
                    {
                        if handle_changed {
                            handle.set(member.handle.clone());
                            *handle_status = Some("Saved".into());
                        }
                        if bio_changed || bio_status.as_deref() == Some("Saving...") {
                            bio.set(member.bio.clone().unwrap_or_default());
                            *bio_status = Some("Saved".into());
                        }
                    } else if handle_changed {
                        self.set_toast(format!("Handle changed to @{}", member.handle));
                    }
                }
                self.members.insert(member.id.clone(), member);
            }
            ServerFrame::MemberRevoked { member_id } => {
                self.members.remove(&member_id);
                self.online_members.remove(&member_id);
            }
            ServerFrame::VoiceUpdated { participants } => {
                let self_dev = self.self_device_id.as_deref().unwrap_or("").to_owned();
                let was_in_server_voice = self.active_voice_channel_id.as_deref().is_some_and(|ch_id| {
                    !self_dev.is_empty()
                        && self
                            .voice_participants
                            .iter()
                            .any(|p| p.channel_id == ch_id && p.device_id == self_dev)
                });
                let prev_peers: HashSet<String> = self
                    .active_voice_channel_id
                    .as_deref()
                    .map(|ch_id| self.voice_peers_in(ch_id).into_iter().collect())
                    .unwrap_or_default();
                self.voice_participants = participants;
                if let Some(ch_id) = self.active_voice_channel_id.clone() {
                    let now_in_server_voice = !self_dev.is_empty()
                        && self
                            .voice_participants
                            .iter()
                            .any(|p| p.channel_id == ch_id && p.device_id == self_dev);
                    if was_in_server_voice && !now_in_server_voice {
                        self.active_voice_channel_id = None;
                        self.rejoin_voice_channel_id = None;
                        self.voice.leave();
                        self.speaking_devices.clear();
                        self.voice_streaming = false;
                        for dev in self.active_streams.drain(..) {
                            self.renderer.remove_stream(&dev);
                        }
                        self.watching_streams.clear();
                        self.voice.set_watched_streams(&[]);
                        play_voice_cue(VoiceCue::Leave);
                        self.set_toast("Voice moved to another device".into());
                        return;
                    }
                    let peers = self.voice_peers_in(&ch_id);
                    let next_peers: HashSet<String> = peers.iter().cloned().collect();
                    if next_peers.iter().any(|id| !prev_peers.contains(id)) {
                        play_voice_cue(VoiceCue::PeerJoin);
                    } else if prev_peers.iter().any(|id| !next_peers.contains(id)) {
                        play_voice_cue(VoiceCue::PeerLeave);
                    }
                    self.speaking_devices
                        .retain(|id| id == &self_dev || next_peers.contains(id));
                    self.voice.sync_peers(&peers);
                    let live_devs: HashSet<&str> = self
                        .voice_participants
                        .iter()
                        .filter(|p| p.channel_id == ch_id && p.streaming)
                        .map(|p| p.device_id.as_str())
                        .collect();
                    let stale: Vec<String> = self
                        .active_streams
                        .iter()
                        .filter(|d| !live_devs.contains(d.as_str()))
                        .cloned()
                        .collect();
                    for dev in stale {
                        self.active_streams.retain(|d| d != &dev);
                        self.renderer.remove_stream(&dev);
                    }
                    let prev_watched_len = self.watching_streams.len();
                    self.watching_streams
                        .retain(|d| live_devs.contains(d.as_str()));
                    if self.watching_streams.len() != prev_watched_len {
                        let watched: Vec<String> = self.watching_streams.iter().cloned().collect();
                        self.voice.set_watched_streams(&watched);
                    }
                }
            }
            ServerFrame::RtcSignal {
                from_device_id,
                payload,
                ..
            } => {
                self.voice.handle_signal(&from_device_id, &payload);
            }
            ServerFrame::EmojiCreated { emoji } => {
                let is_mine = self
                    .self_member
                    .as_ref()
                    .is_some_and(|m| m.id == emoji.creator_id);
                let name_label = emoji.name.clone();
                if let Some(pos) = self.custom_emojis.iter().position(|e| e.id == emoji.id) {
                    self.custom_emojis[pos] = emoji;
                } else {
                    self.custom_emojis.push(emoji);
                }
                self.sync_custom_emojis();
                if is_mine
                    && let Some(Modal::EmojiManager {
                        editing_id,
                        name,
                        raw_bytes,
                        existing_attachment_id,
                        dirty_image,
                        remove_bg,
                        busy,
                        error,
                        ..
                    }) = &mut self.modal
                {
                    *editing_id = None;
                    name.clear();
                    *raw_bytes = None;
                    *existing_attachment_id = None;
                    *dirty_image = false;
                    *remove_bg = false;
                    *busy = false;
                    *error = None;
                    self.renderer.remove_image("__emoji_preview__");
                    self.set_toast(format!("Added :{name_label}:"));
                }
            }
            ServerFrame::EmojiUpdated { emoji } => {
                let is_mine = self
                    .self_member
                    .as_ref()
                    .is_some_and(|m| m.id == emoji.creator_id);
                let name_label = emoji.name.clone();
                if let Some(pos) = self.custom_emojis.iter().position(|e| e.id == emoji.id) {
                    self.custom_emojis[pos] = emoji;
                } else {
                    self.custom_emojis.push(emoji);
                }
                self.sync_custom_emojis();
                if is_mine
                    && let Some(Modal::EmojiManager {
                        editing_id,
                        name,
                        raw_bytes,
                        existing_attachment_id,
                        dirty_image,
                        remove_bg,
                        busy,
                        error,
                        ..
                    }) = &mut self.modal
                {
                    *editing_id = None;
                    name.clear();
                    *raw_bytes = None;
                    *existing_attachment_id = None;
                    *dirty_image = false;
                    *remove_bg = false;
                    *busy = false;
                    *error = None;
                    self.renderer.remove_image("__emoji_preview__");
                    self.set_toast(format!("Updated :{name_label}:"));
                }
            }
            ServerFrame::EmojiDeleted { emoji_id } => {
                self.custom_emojis.retain(|e| e.id != emoji_id);
                self.sync_custom_emojis();
            }
            ServerFrame::Error { code, message } => {
                if !self.connected
                    && matches!(
                        code.as_str(),
                        "invalid_token" | "device_revoked" | "member_revoked"
                    )
                {
                    self.store.remove_active();
                    if let Some((server_url, code)) = self.pending_web_invite.take() {
                        self.start_invite_check(server_url, code);
                    } else if self.store.active_profile().is_some() {
                        self.connect_active();
                    } else {
                        self.modal = Some(Modal::ConnectInvite(JoinStep::enter_invite(
                            initial_web_origin(),
                            Some(message),
                        )));
                        self.focus = Focus::ModalField;
                    }
                } else if (code == "invalid_handle" || code == "handle_taken")
                    && matches!(self.modal, Some(Modal::Settings { .. }))
                {
                    if let Some(Modal::Settings { handle_status, .. }) = &mut self.modal {
                        *handle_status = Some(message);
                    }
                } else if matches!(self.modal, Some(Modal::EmojiManager { .. })) {
                    if let Some(Modal::EmojiManager { error, busy, .. }) = &mut self.modal {
                        *error = Some(message);
                        *busy = false;
                    }
                } else {
                    self.set_toast(message);
                }
            }
            ServerFrame::Pong => {}
        }
    }

    fn sync_custom_emojis(&mut self) {
        self.custom_emojis.sort_by(|a, b| a.name.cmp(&b.name));
        let ids: Vec<String> = self
            .custom_emojis
            .iter()
            .map(|e| e.attachment_id.clone())
            .collect();
        for id in ids {
            self.ensure_attachment_id_download(&id);
        }
        let by_name: HashMap<String, String> = self
            .custom_emojis
            .iter()
            .map(|e| (e.name.clone(), e.attachment_id.clone()))
            .collect();
        let by_id: HashMap<String, String> = self
            .custom_emojis
            .iter()
            .map(|e| (e.id.clone(), e.attachment_id.clone()))
            .collect();
        self.renderer.set_custom_emojis(by_name, by_id);
    }

    fn open_avatar_crop(&mut self, ctx: &Ctx, bytes: Vec<u8>) {
        if bytes.len() > 24 * 1024 * 1024 {
            self.set_toast("Image is too large (max 24 MB before cropping)".into());
            return;
        }
        match crate::img::decode_rgba(&bytes) {
            Ok(decoded) if decoded.width > 0 && decoded.height > 0 => {
                self.renderer.remove_image("__avatar_crop__");
                self.renderer.upload_rgba(
                    ctx,
                    "__avatar_crop__".into(),
                    decoded.width,
                    decoded.height,
                    &decoded.data,
                );
                self.modal = Some(Modal::AvatarCrop {
                    raw_rgba: decoded.data,
                    img_w: decoded.width,
                    img_h: decoded.height,
                    center_x: 0.5,
                    center_y: 0.5,
                    zoom: 1.0,
                    dragging: false,
                    drag_last: Vec2::default(),
                    stage_size: 244.0,
                });
                self.focus = Focus::None;
            }
            Ok(_) => self.set_toast("Empty image".into()),
            Err(err) => self.set_toast(err),
        }
    }

    fn load_emoji_candidate(&mut self, ctx: &Ctx, filename: &str, bytes: Vec<u8>) {
        if bytes.len() > 24 * 1024 * 1024 {
            if let Some(Modal::EmojiManager { error, .. }) = &mut self.modal {
                *error = Some("Source image is too large (max 24 MB before resampling)".into());
            }
            return;
        }
        let stem: String = filename
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(filename)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .take(32)
            .collect();
        if let Some(Modal::EmojiManager {
            tab,
            editing_id,
            name,
            raw_bytes,
            dirty_image,
            error,
            ..
        }) = &mut self.modal
        {
            *tab = 1;
            if editing_id.is_none() && name.text.trim().is_empty() && stem.len() >= 2 {
                name.set(stem);
            }
            *raw_bytes = Some(bytes);
            *dirty_image = true;
            *error = None;
        }
        self.refresh_emoji_preview(ctx);
    }

    fn refresh_emoji_preview(&mut self, ctx: &Ctx) {
        let params = match &self.modal {
            Some(Modal::EmojiManager {
                raw_bytes: Some(raw),
                remove_bg,
                bg_tolerance,
                ..
            }) => Some((raw.clone(), *remove_bg, *bg_tolerance)),
            _ => None,
        };
        let Some((raw, remove_bg, bg_tolerance)) = params else {
            return;
        };
        match process_emoji_image(&raw, remove_bg, bg_tolerance) {
            Ok((encoded, _, _)) => {
                self.renderer.remove_image("__emoji_preview__");
                self.renderer
                    .upload_image(ctx, "__emoji_preview__".into(), &encoded);
                if let Some(Modal::EmojiManager { error, .. }) = &mut self.modal {
                    *error = None;
                }
            }
            Err(msg) => {
                if let Some(Modal::EmojiManager { error, .. }) = &mut self.modal {
                    *error = Some(msg);
                }
            }
        }
    }

    fn composer_emoji_prefix(&self) -> Option<(usize, String)> {
        if self.modal.is_some()
            || self.focus != Focus::Composer
            || self.active_stream_key().is_none()
        {
            return None;
        }
        let caret = self.composer.caret_byte().min(self.composer.text.len());
        let before = self.composer.text.get(..caret)?;
        let colon = before.rfind(':')?;
        if colon > 0 {
            let prev = before[..colon].chars().next_back()?;
            if !prev.is_whitespace() && !matches!(prev, '(' | '[' | '{' | '*' | '_' | '~') {
                return None;
            }
        }
        let query = &before[colon + 1..];
        if query.is_empty()
            || query.len() > 32
            || !query
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'+')
        {
            return None;
        }
        Some((colon, query.to_ascii_lowercase()))
    }

    fn composer_emoji_matches(&self, query: &str) -> Vec<EmojiMatch> {
        let q = query.trim().to_ascii_lowercase();
        let mut out = Vec::with_capacity(7);
        let mut custom_prefix = Vec::new();
        let mut custom_sub = Vec::new();
        for e in &self.custom_emojis {
            let lower = e.name.to_ascii_lowercase();
            if lower.starts_with(&q) {
                custom_prefix.push(e);
            } else if lower.contains(&q) {
                custom_sub.push(e);
            }
        }
        let mut seen_custom = HashSet::new();
        for e in custom_prefix.into_iter().chain(custom_sub) {
            if out.len() >= 7 {
                return out;
            }
            seen_custom.insert(e.name.to_ascii_lowercase());
            out.push(EmojiMatch::Custom {
                name: e.name.clone(),
                attachment_id: e.attachment_id.clone(),
            });
        }
        for e in search_standard_emojis(&q, 14) {
            if out.len() >= 7 {
                break;
            }
            if !seen_custom.contains(e.name) {
                out.push(EmojiMatch::Standard {
                    name: e.name,
                    glyph: e.glyph,
                });
            }
        }
        out
    }

    fn composer_mention_prefix(&self) -> Option<(usize, String)> {
        if self.modal.is_some()
            || self.focus != Focus::Composer
            || self.members.is_empty()
            || self.active_stream_key().is_none()
        {
            return None;
        }
        let caret = self.composer.caret_byte().min(self.composer.text.len());
        let before = self.composer.text.get(..caret)?;
        let at = before.rfind('@')?;
        if at > 0 {
            let prev = before[..at].chars().next_back()?;
            if !prev.is_whitespace() && !matches!(prev, '(' | '[' | '{' | '*' | '_' | '~') {
                return None;
            }
        }
        let query = &before[at + 1..];
        if query.len() > 32
            || !query
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        Some((at, query.to_ascii_lowercase()))
    }

    fn composer_mention_matches(&self, query: &str) -> Vec<Member> {
        let self_id = self.self_member.as_ref().map(|m| m.id.as_str()).unwrap_or("");
        let mut list: Vec<Member> = self
            .members
            .values()
            .filter(|m| query.is_empty() || m.handle.to_ascii_lowercase().contains(query))
            .cloned()
            .collect();
        list.sort_by(|a, b| {
            let a_self = a.id == self_id;
            let b_self = b.id == self_id;
            let a_pref = !query.is_empty() && a.handle.to_ascii_lowercase().starts_with(query);
            let b_pref = !query.is_empty() && b.handle.to_ascii_lowercase().starts_with(query);
            let a_on = self.online_members.contains(&a.id);
            let b_on = self.online_members.contains(&b.id);
            a_self
                .cmp(&b_self)
                .then_with(|| b_pref.cmp(&a_pref))
                .then_with(|| b_on.cmp(&a_on))
                .then_with(|| a.handle.to_ascii_lowercase().cmp(&b.handle.to_ascii_lowercase()))
        });
        list.truncate(6);
        list
    }

    fn ensure_image_downloads(&mut self, attachments: &[Attachment]) {
        for att in attachments {
            self.ensure_attachment_download(att);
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
            | Hit::PinMessage(id)
            | Hit::CopyMessage(id)
            | Hit::OpenReactionPicker(id)
            | Hit::ToggleReaction {
                message_id: id, ..
            } => Some(id.as_str()),
            _ => None,
        }
    }

    fn submit_modal(&mut self) {
        let ch_ctx = self
            .active_channel()
            .map(|c| format!("#{}", c.name))
            .unwrap_or_else(|| "join".into());
        let active_stream = self.active_stream_key();
        let active_profile = self.store.active_profile().cloned();
        enum Action {
            None,
            Inspect { server_url: String, code: String },
            Redeem {
                server_url: String,
                code: String,
                handle: Option<String>,
                passphrase: Option<String>,
            },
            Login {
                server_url: String,
                handle: String,
                passphrase: String,
            },
            SetPassphrase {
                server_url: String,
                token: String,
                current_passphrase: Option<String>,
                new_passphrase: String,
                revoke_other_devices: bool,
            },
            UpdateHandle(String),
            SubmitFeedback {
                server_url: String,
                token: Option<String>,
                body: String,
                context: String,
                attachment_ids: Vec<String>,
            },
            ConfirmUpload {
                server_url: String,
                token: String,
                filename: String,
                mime: String,
                bytes: Vec<u8>,
                stream_key: StreamKey,
                caption: String,
            },
            UploadEmojiImage {
                server_url: String,
                token: String,
                filename: String,
                mime: String,
                bytes: Vec<u8>,
            },
            UpdateEmoji {
                emoji_id: String,
                name: String,
                attachment_id: String,
            },
            DeleteMessage(String),
            UploadCroppedAvatar {
                server_url: String,
                token: String,
                bytes: Vec<u8>,
            },
        }
        let mut action = Action::None;
        if let Some(modal) = &mut self.modal {
            match modal {
                Modal::ConnectInvite(step) => match step {
                    JoinStep::EnterInvite {
                        mode,
                        input,
                        server_url,
                        handle,
                        passphrase,
                        web_origin,
                        error,
                        busy,
                        ..
                    } => {
                        if *busy {
                            return;
                        }
                        if *mode == 0 {
                            match parse_invite_input(&input.text, web_origin.as_deref()) {
                                Ok((server_url, code)) => {
                                    *error = None;
                                    action = Action::Inspect { server_url, code };
                                }
                                Err(msg) => {
                                    *error = Some(msg.into());
                                }
                            }
                        } else {
                            let url = server_url.text.trim().trim_end_matches('/').to_owned();
                            let h = handle.text.trim().trim_start_matches('@').to_owned();
                            let p = passphrase.text.trim().to_owned();
                            if url.is_empty() || !url.contains("://") {
                                *error = Some("Enter a full server URL (https://...)".into());
                            } else if h.is_empty() {
                                *error = Some("Enter your handle".into());
                            } else if p.is_empty() {
                                *error = Some("Enter your passphrase".into());
                            } else {
                                *error = None;
                                *busy = true;
                                action = Action::Login {
                                    server_url: url,
                                    handle: h,
                                    passphrase: p,
                                };
                            }
                        }
                    }
                    JoinStep::ChooseHandle {
                        server_url,
                        code,
                        handle,
                        passphrase,
                        error,
                        busy,
                        ..
                    } => {
                        if *busy {
                            return;
                        }
                        let pass = passphrase.text.trim().to_owned();
                        if !pass.is_empty() && pass.chars().count() < 8 {
                            *error = Some("Passphrase must be at least 8 characters (or leave blank)".into());
                            return;
                        }
                        match normalize_handle(&handle.text) {
                            Ok(normalized) => {
                                *error = None;
                                *busy = true;
                                action = Action::Redeem {
                                    server_url: server_url.clone(),
                                    code: code.clone(),
                                    handle: Some(normalized),
                                    passphrase: (!pass.is_empty()).then_some(pass),
                                };
                            }
                            Err(msg) => {
                                *error = Some(msg.into());
                            }
                        }
                    }
                    JoinStep::ResetPassphrase {
                        server_url,
                        code,
                        passphrase,
                        error,
                        busy,
                        ..
                    } => {
                        if *busy {
                            return;
                        }
                        let pass = passphrase.text.trim().to_owned();
                        if pass.chars().count() < 8 {
                            *error = Some("New passphrase must be at least 8 characters".into());
                            return;
                        }
                        *error = None;
                        *busy = true;
                        action = Action::Redeem {
                            server_url: server_url.clone(),
                            code: code.clone(),
                            handle: None,
                            passphrase: Some(pass),
                        };
                    }
                    JoinStep::Rejected { web_origin, .. } => {
                        let origin = web_origin.clone();
                        *step = JoinStep::enter_invite(origin, None);
                        self.focus = Focus::ModalField;
                    }
                    JoinStep::Checking { .. } | JoinStep::Pairing { .. } => {}
                },
                Modal::SetPassphrase {
                    has_existing,
                    current,
                    next,
                    revoke_others,
                    error,
                    busy,
                    ..
                } => {
                    if *busy {
                        return;
                    }
                    let new_pass = next.text.trim().to_owned();
                    let cur_pass = current.text.trim().to_owned();
                    if *has_existing && cur_pass.is_empty() {
                        *error = Some("Enter your current passphrase".into());
                        return;
                    }
                    if new_pass.chars().count() < 8 {
                        *error = Some("Passphrase must be at least 8 characters".into());
                        return;
                    }
                    let Some(profile) = active_profile else {
                        *error = Some("Not connected to a server".into());
                        return;
                    };
                    *error = None;
                    *busy = true;
                    action = Action::SetPassphrase {
                        server_url: profile.url,
                        token: profile.access_token,
                        current_passphrase: (*has_existing).then_some(cur_pass),
                        new_passphrase: new_pass,
                        revoke_other_devices: *revoke_others,
                    };
                }
                Modal::Settings {
                    tab,
                    handle,
                    handle_status,
                    tr_base_url,
                    tr_api_key,
                    tr_model,
                    tr_target_lang,
                    tr_custom_headers,
                    tr_status,
                    ..
                } => {
                    if *tab == 0 {
                        match normalize_handle(&handle.text) {
                            Ok(next) => {
                                *handle_status = Some("Saving...".into());
                                action = Action::UpdateHandle(next);
                            }
                            Err(msg) => {
                                *handle_status = Some(msg.into());
                            }
                        }
                    } else if let Err(err) = parse_custom_headers(&tr_custom_headers.text) {
                        *tr_status = Some((false, err));
                    } else {
                        let next_cfg = TranslateConfig {
                            enabled: self.store.translate.enabled,
                            base_url: tr_base_url.text.trim().to_owned(),
                            api_key: tr_api_key.text.trim().to_owned(),
                            model: tr_model.text.trim().to_owned(),
                            target_lang: if tr_target_lang.text.trim().is_empty() {
                                "Simplified Chinese".into()
                            } else {
                                tr_target_lang.text.trim().to_owned()
                            },
                            custom_headers: tr_custom_headers.text.trim().to_owned(),
                        };
                        self.store.translate = next_cfg.clone();
                        self.store.save();
                        self.translator.configure(&next_cfg);
                        *tr_status = Some((true, "Saved".into()));
                    }
                }
                Modal::Feedback {
                    body,
                    attachments,
                    error,
                    busy,
                    return_to_connect,
                } => {
                    if *busy {
                        return;
                    }
                    let text = body.text.trim().to_owned();
                    if text.is_empty() && attachments.is_empty() {
                        *error = Some("Please write a note or paste a screenshot first".into());
                        return;
                    }
                    let return_url = return_to_connect.as_deref().and_then(|s| match s {
                        JoinStep::Checking { server_url }
                        | JoinStep::ChooseHandle { server_url, .. }
                        | JoinStep::ResetPassphrase { server_url, .. } => Some(server_url.clone()),
                        JoinStep::EnterInvite { web_origin, .. }
                        | JoinStep::Rejected { web_origin, .. } => web_origin.clone(),
                        JoinStep::Pairing { .. } => None,
                    });
                    let server_url = self
                        .store
                        .active_profile()
                        .map(|p| p.url.clone())
                        .or(return_url)
                        .or_else(initial_web_origin)
                        .unwrap_or_else(|| "http://127.0.0.1:8080".into());
                    let token = self
                        .store
                        .active_profile()
                        .map(|p| p.access_token.clone());
                    let target = if cfg!(target_arch = "wasm32") {
                        "web"
                    } else if cfg!(target_os = "android") {
                        "android"
                    } else if cfg!(target_os = "windows") {
                        "windows"
                    } else if cfg!(target_os = "macos") {
                        "macos"
                    } else {
                        "linux"
                    };
                    let attachment_ids = attachments.iter().map(|a| a.id.clone()).collect();
                    *error = None;
                    *busy = true;
                    action = Action::SubmitFeedback {
                        server_url,
                        token,
                        body: text,
                        context: format!("{target} v{} · {ch_ctx}", env!("CARGO_PKG_VERSION")),
                        attachment_ids,
                    };
                }
                Modal::ConfirmUpload {
                    filename,
                    mime,
                    bytes,
                    caption,
                    error,
                    busy,
                    ..
                } => {
                    if *busy {
                        return;
                    }
                    let Some(profile) = active_profile.clone() else {
                        *error = Some("Sign in first to upload files".into());
                        return;
                    };
                    let Some(stream_key) = active_stream.clone() else {
                        *error = Some("Select a channel first".into());
                        return;
                    };
                    *error = None;
                    *busy = true;
                    action = Action::ConfirmUpload {
                        server_url: profile.url,
                        token: profile.access_token,
                        filename: filename.clone(),
                        mime: mime.clone(),
                        bytes: bytes.clone(),
                        stream_key,
                        caption: caption.text.trim().to_owned(),
                    };
                }
                Modal::ConfirmDelete { message_id, .. } => {
                    action = Action::DeleteMessage(message_id.clone());
                }
                Modal::MemberProfile { .. } => {}
                Modal::AvatarCrop {
                    raw_rgba,
                    img_w,
                    img_h,
                    center_x,
                    center_y,
                    zoom,
                    ..
                } => {
                    let Some(profile) = active_profile else {
                        return;
                    };
                    match crop_avatar_png(raw_rgba, *img_w, *img_h, *center_x, *center_y, *zoom) {
                        Ok(bytes) => {
                            action = Action::UploadCroppedAvatar {
                                server_url: profile.url,
                                token: profile.access_token,
                                bytes,
                            };
                        }
                        Err(err) => {
                            self.set_toast(err);
                            return;
                        }
                    }
                }
                Modal::EmojiManager {
                    tab,
                    editing_id,
                    name,
                    raw_bytes,
                    existing_attachment_id,
                    dirty_image,
                    remove_bg,
                    bg_tolerance,
                    busy,
                    error,
                    ..
                } => {
                    if *tab != 1 || *busy {
                        return;
                    }
                    let normalized = match normalize_emoji_name(&name.text) {
                        Ok(n) => n,
                        Err(msg) => {
                            *error = Some(msg.into());
                            return;
                        }
                    };
                    if !*dirty_image && editing_id.is_some() && existing_attachment_id.is_some() {
                        *error = None;
                        *busy = true;
                        action = Action::UpdateEmoji {
                            emoji_id: editing_id.clone().unwrap(),
                            name: normalized,
                            attachment_id: existing_attachment_id.clone().unwrap(),
                        };
                    } else {
                        let Some(raw) = raw_bytes.as_deref() else {
                            *error = Some("Pick or paste an image or GIF first".into());
                            return;
                        };
                        let Some(profile) = active_profile else {
                            *error = Some("Sign in first".into());
                            return;
                        };
                        match process_emoji_image(raw, *remove_bg, *bg_tolerance) {
                            Ok((bytes, filename, mime)) => {
                                if let Err(err) = Self::check_upload_size(bytes.len()) {
                                    *error = Some(err);
                                    return;
                                }
                                *error = None;
                                *busy = true;
                                action = Action::UploadEmojiImage {
                                    server_url: profile.url,
                                    token: profile.access_token,
                                    filename: filename.into(),
                                    mime: mime.into(),
                                    bytes,
                                };
                            }
                            Err(msg) => {
                                *error = Some(msg);
                            }
                        }
                    }
                }
            }
        }
        match action {
            Action::None => {}
            Action::Inspect { server_url, code } => self.start_invite_check(server_url, code),
            Action::Redeem {
                server_url,
                code,
                handle,
                passphrase,
            } => {
                self.net.send(NetCommand::RedeemInvite {
                    server_url,
                    code,
                    handle,
                    passphrase,
                    device_label: client_device_label().into(),
                });
            }
            Action::Login {
                server_url,
                handle,
                passphrase,
            } => {
                self.net.send(NetCommand::Login {
                    server_url,
                    handle,
                    passphrase,
                    device_label: client_device_label().into(),
                });
            }
            Action::SetPassphrase {
                server_url,
                token,
                current_passphrase,
                new_passphrase,
                revoke_other_devices,
            } => {
                self.net.send(NetCommand::SetPassphrase {
                    server_url,
                    token,
                    current_passphrase,
                    new_passphrase,
                    revoke_other_devices,
                });
            }
            Action::UpdateHandle(next) => {
                self.net
                    .send(NetCommand::Send(ClientFrame::UpdateHandle { handle: next }));
            }
            Action::SubmitFeedback {
                server_url,
                token,
                body,
                context,
                attachment_ids,
            } => {
                self.net.send(NetCommand::SubmitFeedback {
                    server_url,
                    token,
                    body,
                    context,
                    attachment_ids,
                });
            }
            Action::ConfirmUpload {
                server_url,
                token,
                filename,
                mime,
                bytes,
                stream_key,
                caption,
            } => {
                if let Err(err) = Self::check_upload_size(bytes.len()) {
                    if let Some(Modal::ConfirmUpload { error, busy, .. }) = &mut self.modal {
                        *error = Some(err);
                        *busy = false;
                    } else {
                        self.set_toast(err);
                    }
                    return;
                }
                let reply_to = self.replying_to.take();
                self.pending_confirm_send = Some((stream_key, reply_to, caption));
                self.net.send(NetCommand::UploadAttachment {
                    server_url,
                    token,
                    filename,
                    mime,
                    bytes,
                });
            }
            Action::UploadEmojiImage {
                server_url,
                token,
                filename,
                mime,
                bytes,
            } => {
                self.upload_target = UploadTarget::CustomEmoji;
                self.net.send(NetCommand::UploadAttachment {
                    server_url,
                    token,
                    filename,
                    mime,
                    bytes,
                });
            }
            Action::UpdateEmoji {
                emoji_id,
                name,
                attachment_id,
            } => {
                self.net
                    .send(NetCommand::Send(ClientFrame::UpdateEmoji {
                        emoji_id,
                        name,
                        attachment_id,
                    }));
            }
            Action::DeleteMessage(message_id) => {
                self.modal = None;
                self.focus = if self.active_stream_key().is_some() {
                    Focus::Composer
                } else {
                    Focus::None
                };
                self.net
                    .send(NetCommand::Send(ClientFrame::DeleteMessage { message_id }));
            }
            Action::UploadCroppedAvatar {
                server_url,
                token,
                bytes,
            } => {
                self.renderer.remove_image("__avatar_crop__");
                self.modal = None;
                self.upload_target = UploadTarget::Avatar;
                self.net.send(NetCommand::UploadAttachment {
                    server_url,
                    token,
                    filename: "avatar.png".into(),
                    mime: "image/png".into(),
                    bytes,
                });
                self.set_toast("Uploading profile picture...".into());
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
                self.modal = Some(Modal::ConnectInvite(JoinStep::enter_invite(
                    initial_web_origin(),
                    None,
                )));
                self.focus = Focus::ModalField;
            }
            Hit::SidebarToggle => {
                self.sidebar_open = !self.sidebar_open;
            }
            Hit::Channel(id) => self.select_channel(id),
            Hit::VoiceChannel(id) => self.join_voice_channel(id),
            Hit::VoiceMute => {
                self.voice_muted = !self.voice_muted;
                if self.voice_muted
                    && let Some(dev) = &self.self_device_id
                {
                    self.speaking_devices.remove(dev);
                }
                self.voice.set_muted(self.voice_muted);
                self.send_voice_state();
                play_voice_cue(if self.voice_muted {
                    VoiceCue::Mute
                } else {
                    VoiceCue::Unmute
                });
            }
            Hit::VoiceDeafen => {
                self.voice_deafened = !self.voice_deafened;
                self.voice.set_deafened(self.voice_deafened);
                self.send_voice_state();
                play_voice_cue(if self.voice_deafened {
                    VoiceCue::Deafen
                } else {
                    VoiceCue::Undeafen
                });
            }
            Hit::VoiceShare => {
                match self.voice.toggle_screen_share() {
                    Ok(true) => {
                        if !self.voice.supports_media() {
                            self.set_toast("Sharing screen to voice channel".into());
                        }
                    }
                    Ok(false) => {
                        self.set_toast("Stopped screen share".into());
                    }
                    Err(msg) => {
                        self.set_toast(msg);
                    }
                }
            }
            Hit::VoiceLeave => self.leave_voice_channel(),
            Hit::WatchStream {
                channel_id,
                device_id,
            } => {
                if self.active_voice_channel_id.as_deref() != Some(channel_id.as_str()) {
                    self.join_voice_channel(channel_id);
                    self.watching_streams.insert(device_id);
                } else if !self.watching_streams.remove(&device_id) {
                    self.watching_streams.insert(device_id);
                }
                let watched: Vec<String> = self.watching_streams.iter().cloned().collect();
                self.voice.set_watched_streams(&watched);
            }
            Hit::ToggleStreamStage => {
                self.stream_expanded = !self.stream_expanded;
            }
            Hit::CloseStreamStage => {
                self.watching_streams.clear();
                self.voice.set_watched_streams(&[]);
            }
            Hit::Thread(id) => self.select_thread(id),
            Hit::SidebarThread {
                channel_id,
                thread_id,
            } => self.open_thread_in_channel(channel_id, thread_id),
            Hit::TogglePinThread(thread_id) => {
                let pinned = !self.pinned_thread_ids.iter().any(|id| id == &thread_id);
                self.net
                    .send(NetCommand::Send(ClientFrame::SetThreadPinned {
                        thread_id,
                        pinned,
                    }));
            }
            Hit::BackToForum => {
                self.save_active_draft();
                self.active_thread_id = None;
                self.editing_message_id = None;
                self.restore_active_draft();
                self.pinned_drawer_open = false;
                self.scroll_y = 0.0;
            }
            Hit::TogglePinnedDrawer => {
                self.pinned_drawer_open = !self.pinned_drawer_open;
            }
            Hit::JumpPinnedMessage(_msg_id) => {
                self.pinned_drawer_open = false;
            }
            Hit::ForumNewPostToggle => {
                self.forum_compose_open = !self.forum_compose_open;
                self.focus = if self.forum_compose_open {
                    Focus::ForumTitle
                } else {
                    Focus::None
                };
                if !self.forum_compose_open {
                    self.forum_thumbnail = None;
                    self.forum_attachments.clear();
                }
                self.forum_error = None;
            }
            Hit::ForumPostField(idx) => {
                self.forum_compose_open = true;
                self.focus = if idx == 0 {
                    Focus::ForumTitle
                } else {
                    Focus::ForumBody
                };
            }
            Hit::ForumPostPickThumbnail => {
                self.pick_and_upload_file(ctx, UploadTarget::ForumThumbnail);
            }
            Hit::ForumPostClearThumbnail => {
                self.forum_thumbnail = None;
            }
            Hit::ForumPostAttach => {
                self.pick_and_upload_file(ctx, UploadTarget::ForumAttachment);
            }
            Hit::ForumPostRemoveAttachment(idx) => {
                if idx < self.forum_attachments.len() {
                    self.forum_attachments.remove(idx);
                }
            }
            Hit::ForumPostCancel => {
                self.forum_compose_open = false;
                self.forum_thumbnail = None;
                self.forum_attachments.clear();
                self.forum_error = None;
                self.focus = Focus::None;
            }
            Hit::ForumPostSubmit => {
                let Some(ch_id) = self.active_channel_id.clone() else {
                    return;
                };
                let t = self.forum_title.text.trim().to_owned();
                let b = self.forum_body.text.trim().to_owned();
                let thumb_id = self.forum_thumbnail.as_ref().map(|a| a.id.clone());
                let att_ids: Vec<String> =
                    self.forum_attachments.iter().map(|a| a.id.clone()).collect();
                if t.is_empty()
                    || (b.is_empty() && thumb_id.is_none() && att_ids.is_empty())
                {
                    self.forum_error = Some("Title and post body are required".into());
                } else {
                    self.forum_title.clear();
                    self.forum_body.clear();
                    self.forum_thumbnail = None;
                    self.forum_attachments.clear();
                    self.forum_compose_open = false;
                    self.forum_error = None;
                    self.net.send(NetCommand::Send(ClientFrame::CreateThread {
                        channel_id: ch_id,
                        title: t,
                        body: b,
                        attachment_ids: att_ids,
                        thumbnail_attachment_id: thumb_id,
                        client_nonce: None,
                    }));
                }
            }
            Hit::OpenSettings => {
                if self.store.active_profile().is_none() {
                    if let Some(code) = initial_web_invite() {
                        let server_url = initial_web_origin()
                            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
                        self.start_invite_check(server_url, code);
                    } else {
                        self.modal = Some(Modal::ConnectInvite(JoinStep::enter_invite(
                            initial_web_origin(),
                            None,
                        )));
                        self.focus = Focus::ModalField;
                    }
                } else {
                    self.open_settings_modal(0);
                }
            }
            Hit::SettingsTab(next_tab) => {
                if let Some(Modal::Settings {
                    tab,
                    focused_field,
                    ..
                }) = &mut self.modal
                {
                    *tab = next_tab;
                    *focused_field = if next_tab == 0 { 0 } else { 1 };
                    self.focus = Focus::ModalField;
                }
            }
            Hit::ToggleTranslate => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if let Some(Modal::Settings {
                        tr_base_url,
                        tr_api_key,
                        tr_model,
                        tr_target_lang,
                        tr_custom_headers,
                        tr_status,
                        ..
                    }) = &mut self.modal
                    {
                        if let Err(err) = parse_custom_headers(&tr_custom_headers.text) {
                            *tr_status = Some((false, err));
                        } else {
                            self.store.translate.base_url = tr_base_url.text.trim().to_owned();
                            self.store.translate.api_key = tr_api_key.text.trim().to_owned();
                            self.store.translate.model = tr_model.text.trim().to_owned();
                            self.store.translate.target_lang = if tr_target_lang.text.trim().is_empty() {
                                "Simplified Chinese".into()
                            } else {
                                tr_target_lang.text.trim().to_owned()
                            };
                            self.store.translate.custom_headers =
                                tr_custom_headers.text.trim().to_owned();
                            if !self.store.translate.enabled && !self.store.translate.is_configured() {
                                *tr_status = Some((false, "Enter API Base URL and Model first".into()));
                            } else {
                                self.store.translate.enabled = !self.store.translate.enabled;
                                self.store.save();
                                self.translator.configure(&self.store.translate);
                                *tr_status = Some((
                                    true,
                                    if self.store.translate.enabled {
                                        "Auto-translate enabled".into()
                                    } else {
                                        "Auto-translate paused".into()
                                    },
                                ));
                            }
                        }
                    } else if self.store.translate.is_configured() {
                        self.store.translate.enabled = !self.store.translate.enabled;
                        self.store.save();
                        self.translator.configure(&self.store.translate);
                        self.set_toast(if self.store.translate.enabled {
                            format!("Translate ON ({})", self.store.translate.target_lang)
                        } else {
                            "Translate OFF".into()
                        });
                    } else {
                        self.open_settings_modal(1);
                    }
                }
            }
            Hit::SaveTranslate => {
                self.submit_modal();
            }
            Hit::TestTranslate => {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(Modal::Settings {
                    tr_base_url,
                    tr_api_key,
                    tr_model,
                    tr_target_lang,
                    tr_custom_headers,
                    tr_status,
                    ..
                }) = &mut self.modal
                {
                    if let Err(err) = parse_custom_headers(&tr_custom_headers.text) {
                        *tr_status = Some((false, err));
                    } else {
                        let cfg = TranslateConfig {
                            enabled: self.store.translate.enabled,
                            base_url: tr_base_url.text.trim().to_owned(),
                            api_key: tr_api_key.text.trim().to_owned(),
                            model: tr_model.text.trim().to_owned(),
                            target_lang: if tr_target_lang.text.trim().is_empty() {
                                "Simplified Chinese".into()
                            } else {
                                tr_target_lang.text.trim().to_owned()
                            },
                            custom_headers: tr_custom_headers.text.trim().to_owned(),
                        };
                        if !cfg.is_configured() {
                            *tr_status = Some((false, "Enter API Base URL and Model first".into()));
                        } else {
                            self.store.translate = cfg.clone();
                            self.store.save();
                            self.translator.configure(&cfg);
                            *tr_status = None;
                            self.translator.test_config(cfg);
                        }
                    }
                }
            }
            Hit::ClearTranslateCache => {
                self.translator.clear_cache();
                if let Some(Modal::Settings { tr_status, .. }) = &mut self.modal {
                    *tr_status = Some((true, "Translation cache cleared".into()));
                } else {
                    self.set_toast("Translation cache cleared".into());
                }
            }
            Hit::SaveHandle => {
                self.submit_modal();
            }
            Hit::SaveBio => {
                if let Some(Modal::Settings {
                    bio, bio_status, ..
                }) = &mut self.modal
                {
                    let trimmed = bio.text.trim().to_owned();
                    if trimmed.chars().count() > 500 {
                        *bio_status = Some("Bio must be 500 characters or fewer".into());
                    } else {
                        *bio_status = Some("Saving...".into());
                        self.net
                            .send(NetCommand::Send(ClientFrame::UpdateBio { bio: trimmed }));
                    }
                }
            }
            Hit::OpenMemberProfile(member_id) => {
                if let Some(m) = self.members.get(&member_id) {
                    if let Some(aid) = m.avatar_attachment_id.clone() {
                        self.ensure_attachment_id_download(&aid);
                    }
                    self.modal = Some(Modal::MemberProfile { member_id });
                    self.focus = Focus::None;
                }
            }
            Hit::OpenProfileAvatar(att_id) => {
                self.modal = None;
                self.open_media_viewer(&att_id);
            }
            Hit::PickAvatar => {
                self.pick_and_upload_file(ctx, UploadTarget::Avatar);
            }
            Hit::ClearAvatar => {
                self.net
                    .send(NetCommand::Send(ClientFrame::UpdateAvatar {
                        attachment_id: None,
                    }));
                self.set_toast("Profile picture removed".into());
            }
            Hit::AvatarCropStage => {}
            Hit::AvatarCropZoom(delta) => {
                if let Some(Modal::AvatarCrop {
                    img_w,
                    img_h,
                    center_x,
                    center_y,
                    zoom,
                    ..
                }) = &mut self.modal
                {
                    if delta == 0 {
                        *zoom = 1.0;
                        *center_x = 0.5;
                        *center_y = 0.5;
                    } else {
                        let factor = if delta > 0 { 1.25 } else { 1.0 / 1.25 };
                        *zoom = (*zoom * factor).clamp(1.0, 5.0);
                        let (_, _, u_span, v_span) =
                            avatar_crop_uv(*img_w, *img_h, *center_x, *center_y, *zoom);
                        *center_x = center_x.clamp(u_span * 0.5, 1.0 - u_span * 0.5);
                        *center_y = center_y.clamp(v_span * 0.5, 1.0 - v_span * 0.5);
                    }
                }
            }
            Hit::AdjustUiScale(delta) => self.adjust_ui_scale(delta),
            Hit::AdjustChatTextScale(delta) => self.adjust_chat_text_scale(delta),
            Hit::ResetScales => self.reset_scales(),
            Hit::PairDevice => {
                if let Some(profile) = self.store.active_profile().cloned() {
                    if let Some(Modal::Settings {
                        pair_info,
                        pair_status,
                        ..
                    }) = &mut self.modal
                    {
                        *pair_info = None;
                        *pair_status = Some("Generating single-use pair link...".into());
                    } else {
                        self.open_settings_modal(0);
                        if let Some(Modal::Settings { pair_status, .. }) = &mut self.modal {
                            *pair_status = Some("Generating single-use pair link...".into());
                        }
                    }
                    self.net.send(NetCommand::PairDevice {
                        server_url: profile.url,
                        token: profile.access_token,
                        label: format!("pair:{}", profile.handle),
                    });
                }
            }
            Hit::FeedbackButton => {
                let return_to_connect = match self.modal.take() {
                    Some(Modal::ConnectInvite(step)) => Some(Box::new(step)),
                    _ => None,
                };
                self.modal = Some(Modal::Feedback {
                    body: Editor::multi(self.feedback_draft_text.clone()),
                    attachments: self.feedback_draft_attachments.clone(),
                    error: None,
                    busy: false,
                    return_to_connect,
                });
                self.focus = Focus::ModalField;
            }
            Hit::DismissToast => {
                self.toast = None;
            }
            Hit::ConnStatus => {
                if !matches!(self.conn_state, ConnState::Live)
                    && self.store.active_profile().is_some()
                {
                    self.conn_state = ConnState::Connecting;
                    self.ping_rtt_ms = None;
                    self.status_line = "Reconnecting...".into();
                    self.net.send(NetCommand::ReconnectNow);
                }
            }
            Hit::Reconnect => {
                if self.store.active_profile().is_some() {
                    self.conn_state = ConnState::Connecting;
                    self.ping_rtt_ms = None;
                    self.status_line = "Reconnecting...".into();
                    self.net.send(NetCommand::ReconnectNow);
                }
            }
            Hit::CheckUpdate => {
                self.updater.check_manual();
            }
            Hit::TriggerUpdate => {
                if let Some(msg) = self.updater.trigger() {
                    self.set_toast(msg);
                }
            }
            Hit::CopySelection => {
                if let Some(selected) = self.renderer.selected_text() {
                    copy_to_clipboard(&selected);
                    self.set_toast("Copied selected text".into());
                }
                self.renderer.clear_selection();
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
            }
            Hit::MessageBubble(msg_id) => {
                if let Some(url) = self.renderer.hit_markdown_link(&msg_id, self.cursor) {
                    open_url(&url);
                }
            }
            Hit::ReplyMessage(msg_id) => {
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
                self.renderer.clear_selection();
                self.editing_message_id = None;
                self.replying_to = Some(msg_id);
                self.focus = Focus::Composer;
            }
            Hit::EditMessage(msg_id) => {
                if let Some(msg) = self.find_message(&msg_id).cloned() {
                    self.mobile_action_msg = None;
                    self.touch_selection_active = false;
                    self.renderer.clear_selection();
                    self.replying_to = None;
                    self.editing_message_id = Some(msg.id);
                    self.composer.set(msg.body);
                    self.focus = Focus::Composer;
                    #[cfg(target_arch = "wasm32")]
                    self.sync_web_ime_from_active();
                }
            }
            Hit::DeleteMessage(msg_id) => {
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
                self.renderer.clear_selection();
                if self.modifiers.shift_key() {
                    self.net
                        .send(NetCommand::Send(ClientFrame::DeleteMessage {
                            message_id: msg_id,
                        }));
                } else {
                    let (author, preview) = self
                        .find_message(&msg_id)
                        .map(|m| {
                            let who = self
                                .members
                                .get(&m.author_id)
                                .map(|mem| mem.handle.clone())
                                .unwrap_or_else(|| "member".into());
                            let trimmed = m.body.trim().replace('\n', " ");
                            let snip = if trimmed.is_empty() {
                                if m.attachments.is_empty() {
                                    "(empty message)".into()
                                } else {
                                    format!("[{} attachment(s)]", m.attachments.len())
                                }
                            } else {
                                let mut chars = trimmed.chars();
                                let mut out: String = chars.by_ref().take(120).collect();
                                if chars.next().is_some() {
                                    out.push_str("...");
                                }
                                out
                            };
                            (who, snip)
                        })
                        .unwrap_or_else(|| ("member".into(), "this message".into()));
                    self.modal = Some(Modal::ConfirmDelete {
                        message_id: msg_id,
                        author,
                        preview,
                    });
                    self.focus = Focus::None;
                }
            }
            Hit::PinMessage(msg_id) => {
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
                self.net
                    .send(NetCommand::Send(ClientFrame::TogglePinMessage {
                        message_id: msg_id,
                    }));
            }
            Hit::CopyMessage(msg_id) => {
                if let Some(msg) = self.find_message(&msg_id) {
                    copy_to_clipboard(&msg.body);
                    self.set_toast("Copied message text".into());
                }
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
                self.renderer.clear_selection();
            }
            Hit::OpenReactionPicker(msg_id) => {
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
                self.renderer.clear_selection();
                if self.reaction_picker_msg.as_deref() == Some(msg_id.as_str()) {
                    self.reaction_picker_msg = None;
                } else {
                    self.reaction_picker_msg = Some(msg_id);
                }
            }
            Hit::ToggleReaction { message_id, emoji } => {
                self.reaction_picker_msg = None;
                self.mobile_action_msg = None;
                self.net
                    .send(NetCommand::Send(ClientFrame::ToggleReaction {
                        message_id,
                        emoji,
                    }));
            }
            Hit::OpenEmojiPicker(reaction_msg) => {
                self.reaction_picker_msg = None;
                self.mobile_action_msg = None;
                self.renderer.remove_image("__emoji_preview__");
                self.modal = Some(Modal::EmojiManager {
                    tab: 0,
                    reaction_msg,
                    search: Editor::single(""),
                    scroll_y: 0.0,
                    max_scroll: 0.0,
                    editing_id: None,
                    name: Editor::single(""),
                    raw_bytes: None,
                    existing_attachment_id: None,
                    dirty_image: false,
                    remove_bg: false,
                    bg_tolerance: 18,
                    busy: false,
                    error: None,
                });
                self.focus = Focus::ModalField;
            }
            Hit::OpenEmojiManager => {
                self.reaction_picker_msg = None;
                self.mobile_action_msg = None;
                self.renderer.remove_image("__emoji_preview__");
                self.modal = Some(Modal::EmojiManager {
                    tab: 1,
                    reaction_msg: None,
                    search: Editor::single(""),
                    scroll_y: 0.0,
                    max_scroll: 0.0,
                    editing_id: None,
                    name: Editor::single(""),
                    raw_bytes: None,
                    existing_attachment_id: None,
                    dirty_image: false,
                    remove_bg: false,
                    bg_tolerance: 18,
                    busy: false,
                    error: None,
                });
                self.focus = Focus::ModalField;
            }
            Hit::EmojiModalTab(next_tab) => {
                if let Some(Modal::EmojiManager {
                    tab,
                    scroll_y,
                    error,
                    ..
                }) = &mut self.modal
                {
                    *tab = next_tab.min(1);
                    *scroll_y = 0.0;
                    *error = None;
                    self.focus = Focus::ModalField;
                }
            }
            Hit::EmojiPickImage => {
                self.pick_and_upload_file(ctx, UploadTarget::CustomEmoji);
            }
            Hit::EmojiCreateSubmit => {
                self.submit_modal();
            }
            Hit::EmojiCancelEdit => {
                self.renderer.remove_image("__emoji_preview__");
                if let Some(Modal::EmojiManager {
                    editing_id,
                    name,
                    raw_bytes,
                    existing_attachment_id,
                    dirty_image,
                    remove_bg,
                    bg_tolerance,
                    busy,
                    error,
                    ..
                }) = &mut self.modal
                {
                    *editing_id = None;
                    name.clear();
                    *raw_bytes = None;
                    *existing_attachment_id = None;
                    *dirty_image = false;
                    *remove_bg = false;
                    *bg_tolerance = 18;
                    *busy = false;
                    *error = None;
                }
            }
            Hit::EmojiToggleRemoveBg => {
                if let Some(Modal::EmojiManager {
                    remove_bg,
                    dirty_image,
                    error,
                    ..
                }) = &mut self.modal
                {
                    *remove_bg = !*remove_bg;
                    *dirty_image = true;
                    *error = None;
                }
                self.refresh_emoji_preview(ctx);
            }
            Hit::EmojiBgTolerance(delta) => {
                if let Some(Modal::EmojiManager {
                    bg_tolerance,
                    dirty_image,
                    error,
                    ..
                }) = &mut self.modal
                {
                    *bg_tolerance = (*bg_tolerance as i16 + delta as i16).clamp(2, 95) as u8;
                    *dirty_image = true;
                    *error = None;
                }
                self.refresh_emoji_preview(ctx);
            }
            Hit::EditCustomEmoji(emoji_id) => {
                if let Some(em) = self.custom_emojis.iter().find(|e| e.id == emoji_id).cloned() {
                    let existing_bytes = self.attachment_bytes.get(&em.attachment_id).cloned();
                    if existing_bytes.is_none() {
                        self.requested_attachments.remove(&em.attachment_id);
                        self.ensure_attachment_id_download(&em.attachment_id);
                    }
                    self.renderer.remove_image("__emoji_preview__");
                    self.modal = Some(Modal::EmojiManager {
                        tab: 1,
                        reaction_msg: None,
                        search: Editor::single(""),
                        scroll_y: 0.0,
                        max_scroll: 0.0,
                        editing_id: Some(em.id),
                        name: Editor::single(em.name),
                        raw_bytes: existing_bytes,
                        existing_attachment_id: Some(em.attachment_id),
                        dirty_image: false,
                        remove_bg: false,
                        bg_tolerance: 18,
                        busy: false,
                        error: None,
                    });
                    self.focus = Focus::ModalField;
                    self.refresh_emoji_preview(ctx);
                }
            }
            Hit::DeleteCustomEmoji(emoji_id) => {
                self.net
                    .send(NetCommand::Send(ClientFrame::DeleteEmoji { emoji_id }));
            }
            Hit::InsertEmojiShortcode(name) => {
                if let Some(Modal::EmojiManager {
                    reaction_msg: Some(msg_id),
                    ..
                }) = &self.modal
                {
                    let msg_id = msg_id.clone();
                    let emoji = self
                        .custom_emojis
                        .iter()
                        .find(|e| e.name.eq_ignore_ascii_case(&name))
                        .map(|e| format!("<:{}:{}>", e.name, e.id))
                        .unwrap_or_else(|| format!(":{name}:"));
                    self.modal = None;
                    self.focus = Focus::None;
                    self.net
                        .send(NetCommand::Send(ClientFrame::ToggleReaction {
                            message_id: msg_id,
                            emoji,
                        }));
                    return;
                }
                if let Some((colon, _)) = self.composer_emoji_prefix() {
                    let caret = self.composer.caret_byte().min(self.composer.text.len());
                    let mut next = String::with_capacity(self.composer.text.len() + name.len() + 3);
                    next.push_str(&self.composer.text[..colon]);
                    let insert = format!(":{name}: ");
                    next.push_str(&insert);
                    let next_caret = colon + insert.len();
                    next.push_str(&self.composer.text[caret..]);
                    self.composer.set(next);
                    self.composer.0.state.caret.byte_index = next_caret;
                    self.composer.0.state.anchor = None;
                    self.focus = Focus::Composer;
                } else {
                    if matches!(self.modal, Some(Modal::EmojiManager { .. })) {
                        self.modal = None;
                    }
                    self.focus = Focus::Composer;
                    self.composer.replace(&format!(":{name}: "));
                }
                #[cfg(target_arch = "wasm32")]
                self.sync_web_ime_from_active();
            }
            Hit::InsertUnicodeEmoji(glyph) => {
                if let Some(Modal::EmojiManager {
                    reaction_msg: Some(msg_id),
                    ..
                }) = &self.modal
                {
                    let msg_id = msg_id.clone();
                    self.modal = None;
                    self.focus = Focus::None;
                    self.net
                        .send(NetCommand::Send(ClientFrame::ToggleReaction {
                            message_id: msg_id,
                            emoji: glyph,
                        }));
                    return;
                }
                if let Some((colon, _)) = self.composer_emoji_prefix() {
                    let caret = self.composer.caret_byte().min(self.composer.text.len());
                    let mut next =
                        String::with_capacity(self.composer.text.len() + glyph.len() + 2);
                    next.push_str(&self.composer.text[..colon]);
                    let insert = format!("{glyph} ");
                    next.push_str(&insert);
                    let next_caret = colon + insert.len();
                    next.push_str(&self.composer.text[caret..]);
                    self.composer.set(next);
                    self.composer.0.state.caret.byte_index = next_caret;
                    self.composer.0.state.anchor = None;
                    self.focus = Focus::Composer;
                } else {
                    if matches!(self.modal, Some(Modal::EmojiManager { .. })) {
                        self.modal = None;
                    }
                    self.focus = Focus::Composer;
                    self.composer.replace(&glyph);
                }
                #[cfg(target_arch = "wasm32")]
                self.sync_web_ime_from_active();
            }
            Hit::InsertMention(handle) => {
                if let Some((at, _)) = self.composer_mention_prefix() {
                    let caret = self.composer.caret_byte().min(self.composer.text.len());
                    let mut next = String::with_capacity(self.composer.text.len() + handle.len() + 2);
                    next.push_str(&self.composer.text[..at]);
                    let insert = format!("@{handle} ");
                    next.push_str(&insert);
                    let next_caret = at + insert.len();
                    next.push_str(&self.composer.text[caret..]);
                    self.composer.set(next);
                    self.composer.0.state.caret.byte_index = next_caret;
                    self.composer.0.state.anchor = None;
                    self.focus = Focus::Composer;
                } else {
                    self.focus = Focus::Composer;
                    self.composer.replace(&format!("@{handle} "));
                }
                #[cfg(target_arch = "wasm32")]
                self.sync_web_ime_from_active();
            }
            Hit::OpenAttachment(att_id) => {
                self.open_media_viewer(&att_id);
            }
            Hit::DownloadAttachment(att_id) => {
                if let Some(bytes) = self.attachment_bytes.get(&att_id).cloned() {
                    let (filename, mime) = self
                        .attachment_meta
                        .get(&att_id)
                        .map(|a| (a.filename.clone(), a.mime.clone()))
                        .unwrap_or_else(|| ("attachment.bin".into(), "application/octet-stream".into()));
                    match save_file(&filename, &mime, &bytes) {
                        Ok(msg) if !msg.is_empty() => self.set_toast(msg),
                        Ok(_) => {}
                        Err(e) => self.set_toast(e),
                    }
                } else {
                    self.ensure_attachment_id_download(&att_id);
                    self.set_toast("Downloading attachment...".into());
                }
            }
            Hit::CopyFilePreview(att_id) => {
                if let Some(text) = self.text_previews.get(&att_id) {
                    copy_to_clipboard(text);
                    self.set_toast("Copied file contents".into());
                }
            }
            Hit::ToggleFilePreview(att_id) => {
                if !self.expanded_previews.remove(&att_id) {
                    self.expanded_previews.insert(att_id);
                }
            }
            Hit::CancelReplyOrEdit => {
                if self.editing_message_id.take().is_some() {
                    self.composer.clear();
                    #[cfg(target_arch = "wasm32")]
                    self.sync_web_ime_from_active();
                }
                self.replying_to = None;
            }
            Hit::Composer => {
                self.focus = Focus::Composer;
            }
            Hit::AttachFile => {
                let target = if matches!(self.modal, Some(Modal::Feedback { .. })) {
                    UploadTarget::Feedback
                } else {
                    UploadTarget::Composer
                };
                self.pick_and_upload_file(ctx, target);
            }
            Hit::SendMessage => {
                self.send_composer_message();
                self.focus = Focus::Composer;
                #[cfg(target_arch = "wasm32")]
                self.sync_web_ime_from_active();
            }
            Hit::RemovePendingAttachment(idx) => {
                if let Some(Modal::Feedback { attachments, .. }) = &mut self.modal {
                    if idx < attachments.len() {
                        attachments.remove(idx);
                    }
                } else if idx < self.pending_attachments.len() {
                    self.pending_attachments.remove(idx);
                }
            }
            Hit::ViewerBackdrop | Hit::ViewerClose => {
                self.close_media_viewer();
            }
            Hit::ViewerStage => {
                let cursor = self.cursor;
                let mut img_toggle = false;
                let mut video_att: Option<Attachment> = None;
                if let Some(v) = &mut self.media_viewer {
                    if v.drag_moved {
                        v.drag_moved = false;
                    } else if v.current().is_some_and(Attachment::is_image) {
                        img_toggle = true;
                    } else if let Some(att) = v.current().cloned() {
                        video_att = Some(att);
                    }
                }
                if img_toggle {
                    self.toggle_viewer_zoom_at(cursor);
                } else if let Some(att) = video_att {
                    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                    if let Some(player) = &mut self.video_player {
                        player.toggle_pause();
                        ctx.request_redraw();
                        return;
                    }
                    if let Some(bytes) = self.attachment_bytes.get(&att.id) {
                        let _ = open_temp_file(&att.id, &att.filename, &att.mime, bytes);
                    }
                }
            }
            Hit::ViewerPrev => self.step_media_viewer(-1),
            Hit::ViewerNext => self.step_media_viewer(1),
            Hit::ViewerZoomIn => {
                let center = self
                    .media_viewer
                    .as_ref()
                    .map(|v| {
                        Vec2::new(
                            v.stage_rect.x + v.stage_rect.width * 0.5,
                            v.stage_rect.y + v.stage_rect.height * 0.5,
                        )
                    })
                    .unwrap_or(self.cursor);
                self.zoom_viewer_at(1.35, center);
            }
            Hit::ViewerZoomOut => {
                let center = self
                    .media_viewer
                    .as_ref()
                    .map(|v| {
                        Vec2::new(
                            v.stage_rect.x + v.stage_rect.width * 0.5,
                            v.stage_rect.y + v.stage_rect.height * 0.5,
                        )
                    })
                    .unwrap_or(self.cursor);
                self.zoom_viewer_at(1.0 / 1.35, center);
            }
            Hit::ViewerZoomReset => {
                if let Some(v) = &mut self.media_viewer {
                    v.zoom = 1.0;
                    v.pan = Vec2::default();
                }
            }
            Hit::ViewerToggleLoupe => {
                if let Some(v) = &mut self.media_viewer {
                    v.loupe = !v.loupe;
                }
            }
            Hit::ViewerRotate => {
                if let Some(v) = &mut self.media_viewer {
                    v.rot_turns = (v.rot_turns + 1) & 3;
                    v.pan = Vec2::default();
                }
            }
            Hit::ViewerDownload => {
                if let Some(att) = self
                    .media_viewer
                    .as_ref()
                    .and_then(|v| v.current().cloned())
                    && let Some(bytes) = self.attachment_bytes.get(&att.id).cloned()
                {
                    match save_file(&att.filename, &att.mime, &bytes) {
                        Ok(msg) if !msg.is_empty() => self.set_toast(msg),
                        Ok(_) => {}
                        Err(e) => self.set_toast(e),
                    }
                }
            }
            Hit::ViewerOpenExternal => {
                if let Some(att) = self
                    .media_viewer
                    .as_ref()
                    .and_then(|v| v.current().cloned())
                    && let Some(bytes) = self.attachment_bytes.get(&att.id).cloned()
                {
                    if let Err(e) = open_temp_file(&att.id, &att.filename, &att.mime, &bytes) {
                        self.set_toast(e);
                    }
                }
            }
            Hit::VideoPlayPause => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    p.toggle_pause();
                }
            }
            Hit::VideoMute => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    p.toggle_mute();
                }
            }
            Hit::VideoLoop => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    p.toggle_loop();
                }
            }
            Hit::VideoSpeed => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    p.cycle_speed();
                }
            }
            Hit::VideoVolDown => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    p.adjust_volume(-0.15);
                }
            }
            Hit::VideoVolUp => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    p.adjust_volume(0.15);
                }
            }
            Hit::VideoSeek => {
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                if let Some(p) = &mut self.video_player {
                    let dur = p.duration_secs();
                    if dur > 0.0 && self.video_seek_rect.width > 1.0 {
                        let frac = ((self.cursor.x - self.video_seek_rect.x)
                            / self.video_seek_rect.width)
                            .clamp(0.0, 1.0);
                        p.seek(frac * dur);
                    }
                }
            }
            Hit::ModalCard => {}
            Hit::OpenPassphraseModal => {
                self.modal = Some(Modal::SetPassphrase {
                    has_existing: self.self_has_passphrase,
                    prompted: false,
                    focused_field: 0,
                    current: Editor::single(""),
                    next: Editor::single(""),
                    revoke_others: false,
                    error: None,
                    busy: false,
                });
                self.focus = Focus::ModalField;
            }
            Hit::ToggleRevokeOtherDevices => {
                if let Some(Modal::SetPassphrase { revoke_others, .. }) = &mut self.modal {
                    *revoke_others = !*revoke_others;
                }
            }
            Hit::ConnectMode(next_mode) => {
                if let Some(Modal::ConnectInvite(JoinStep::EnterInvite {
                    mode,
                    focused_field,
                    error,
                    ..
                })) = &mut self.modal
                {
                    *mode = next_mode;
                    *focused_field = if next_mode == 0 {
                        0
                    } else if initial_web_origin().is_some() {
                        2
                    } else {
                        1
                    };
                    *error = None;
                    self.focus = Focus::ModalField;
                }
            }
            Hit::ModalBackdrop => {
                let protect_feedback = matches!(
                    &self.modal,
                    Some(Modal::Feedback { body, attachments, .. })
                        if !body.text.trim().is_empty() || !attachments.is_empty()
                );
                if !protect_feedback {
                    self.dismiss_modal();
                }
            }
            Hit::ModalCancel => {
                self.dismiss_modal();
            }
            Hit::ModalField(idx) => {
                set_modal_focused_field(&mut self.modal, idx);
                self.focus = Focus::ModalField;
            }
            Hit::ModalSubmit => self.submit_modal(),
            Hit::ModalCopyUrl => {
                if let Some(Modal::Settings {
                    pair_info: Some(info),
                    pair_status,
                    ..
                }) = &mut self.modal
                {
                    copy_to_clipboard(&info.invite_url);
                    *pair_status = Some("Copied pair link to clipboard".into());
                }
            }
            Hit::ModalCopyCode => {
                if let Some(Modal::Settings {
                    pair_info: Some(info),
                    pair_status,
                    ..
                }) = &mut self.modal
                {
                    copy_to_clipboard(&info.code);
                    *pair_status = Some("Copied raw pair code to clipboard".into());
                }
            }
        }
        ctx.request_redraw();
    }

    fn open_settings_modal(&mut self, tab: u8) {
        let cur_handle = self
            .self_member
            .as_ref()
            .map(|m| m.handle.clone())
            .unwrap_or_default();
        let cur_bio = self
            .self_member
            .as_ref()
            .and_then(|m| m.bio.clone())
            .unwrap_or_default();
        let tr = &self.store.translate;
        self.modal = Some(Modal::Settings {
            tab,
            focused_field: if tab == 0 { 0 } else { 1 },
            handle: Editor::single(cur_handle),
            handle_status: None,
            bio: Editor::multi(cur_bio),
            bio_status: None,
            pair_info: None,
            pair_status: None,
            tr_base_url: Editor::single(tr.base_url.clone()),
            tr_api_key: Editor::single(tr.api_key.clone()),
            tr_model: Editor::single(tr.model.clone()),
            tr_target_lang: Editor::single(tr.target_lang.clone()),
            tr_custom_headers: Editor::multi(tr.custom_headers.clone()),
            tr_status: None,
        });
        self.focus = Focus::ModalField;
    }

    fn dismiss_modal(&mut self) -> bool {
        if let Some(Modal::Feedback {
            body, attachments, ..
        }) = &self.modal
        {
            self.feedback_draft_text = body.text.clone();
            self.feedback_draft_attachments = attachments.clone();
        }
        match &self.modal {
            None => false,
            Some(Modal::ConnectInvite(_)) if self.store.active_profile().is_none() => false,
            Some(Modal::Feedback {
                return_to_connect: Some(_),
                ..
            }) => {
                if let Some(Modal::Feedback {
                    return_to_connect: Some(step),
                    ..
                }) = self.modal.take()
                {
                    self.focus = match &*step {
                        JoinStep::EnterInvite { .. }
                        | JoinStep::ChooseHandle { .. }
                        | JoinStep::ResetPassphrase { .. } => Focus::ModalField,
                        _ => Focus::None,
                    };
                    self.modal = Some(Modal::ConnectInvite(*step));
                }
                true
            }
            Some(_) => {
                if matches!(self.modal, Some(Modal::SetPassphrase { prompted: true, .. })) {
                    self.passphrase_prompt_dismissed = true;
                }
                if matches!(self.modal, Some(Modal::ConfirmUpload { .. })) {
                    self.pending_confirm_send = None;
                    self.renderer.remove_image("__drop_preview__");
                }
                self.modal = None;
                self.focus = if self.active_stream_key().is_some() {
                    Focus::Composer
                } else {
                    Focus::None
                };
                true
            }
        }
    }

    fn active_input_mut(&mut self) -> Option<&mut Editor> {
        let has_stream = self.active_stream_key().is_some();
        let is_forum = self
            .active_channel()
            .is_some_and(|c| c.kind == ChannelKind::Forum);
        active_input_in(
            self.focus,
            &mut self.modal,
            self.forum_compose_open,
            self.active_thread_id.is_none(),
            is_forum,
            &mut self.forum_title,
            &mut self.forum_body,
            has_stream,
            &mut self.composer,
        )
    }

    fn update_cursor_icon(&mut self, ctx: &Ctx) {
        let scale = self.effective_scale(ctx);
        let desired = if let Some(v) = &self.media_viewer
            && !v.web_video_active
        {
            if v.dragging {
                CursorIcon::Grabbing
            } else {
                match hit_test(&self.hit_rects, self.cursor) {
                    Some(Hit::ViewerStage) if v.zoom > 1.01 => CursorIcon::Grab,
                    Some(Hit::ViewerStage | Hit::ViewerBackdrop) | None => CursorIcon::Default,
                    Some(_) => CursorIcon::Pointer,
                }
            }
        } else if matches!(self.modal, Some(Modal::AvatarCrop { dragging: true, .. })) {
            CursorIcon::Grabbing
        } else if self.dragging_editor.is_some() || self.selecting_messages {
            CursorIcon::Text
        } else {
            match hit_test(&self.hit_rects, self.cursor) {
                Some(Hit::Composer | Hit::ModalField(_) | Hit::ForumPostField(_)) => {
                    CursorIcon::Text
                }
                Some(Hit::ConnStatus) => {
                    if matches!(self.conn_state, ConnState::Live) {
                        CursorIcon::Default
                    } else {
                        CursorIcon::Pointer
                    }
                }
                Some(Hit::AvatarCropStage) => CursorIcon::Grab,
                Some(Hit::ModalCard | Hit::ModalBackdrop) => CursorIcon::Default,
                None | Some(Hit::MessageBubble(_)) => {
                    if self.modal.is_none() && contains(self.last_body_rect, self.cursor) {
                        if self.renderer.hit_any_markdown_link(self.cursor).is_some() {
                            CursorIcon::Pointer
                        } else if self
                            .renderer
                            .text_at(self.cursor, 8.0 * scale, 14.0 * scale)
                            .is_some()
                        {
                            CursorIcon::Text
                        } else {
                            CursorIcon::Default
                        }
                    } else {
                        CursorIcon::Default
                    }
                }
                Some(_) => CursorIcon::Pointer,
            }
        };
        if desired != self.last_cursor {
            self.last_cursor = desired;
            if let Some(window) = ctx.window() {
                window.set_cursor(Cursor::Icon(desired));
            }
        }
    }

    fn handle_enter_key(&mut self, shift: bool, ctx: &mut Ctx) {
        if let Some(Modal::EmojiManager { tab: 0, search, .. }) = &self.modal {
            let q = search.text.trim().to_owned();
            if !q.is_empty()
                && let Some(first) = self.composer_emoji_matches(&q).into_iter().next()
            {
                let hit = match first {
                    EmojiMatch::Custom { name, .. } => Hit::InsertEmojiShortcode(name),
                    EmojiMatch::Standard { glyph, .. } => Hit::InsertUnicodeEmoji(glyph.into()),
                };
                self.activate_hit(hit, ctx);
            }
            return;
        }
        if self.modal.is_some() {
            if let Some(
                Modal::Feedback { body, .. }
                | Modal::ConfirmUpload { caption: body, .. }
                | Modal::Settings {
                    tab: 1,
                    focused_field: 5,
                    tr_custom_headers: body,
                    ..
                },
            ) = &mut self.modal
            {
                if shift && self.focus == Focus::ModalField {
                    body.replace("\n");
                    return;
                }
            }
            self.submit_modal();
        } else if self.forum_compose_open && self.active_thread_id.is_none() {
            if self.focus == Focus::ForumTitle {
                self.focus = Focus::ForumBody;
            } else if shift && self.focus == Focus::ForumBody {
                self.forum_body.replace("\n");
            } else if self.focus == Focus::ForumBody {
                self.activate_hit(Hit::ForumPostSubmit, ctx);
            }
        } else if self.focus == Focus::Composer {
            if shift {
                self.composer.replace("\n");
            } else {
                self.send_composer_message();
            }
        }
    }

    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    fn focus_input_state(&self) -> Option<(u8, bool)> {
        let has_stream = self.active_stream_key().is_some();
        let in_forum_compose = self.forum_compose_open
            && self.active_thread_id.is_none()
            && self
                .active_channel()
                .is_some_and(|c| c.kind == ChannelKind::Forum);
        if let Some(modal) = &self.modal {
            if self.focus != Focus::ModalField {
                return None;
            }
            return match modal {
                Modal::ConnectInvite(JoinStep::EnterInvite { focused_field, .. }) => {
                    Some((10 + (*focused_field as u8).min(3), false))
                }
                Modal::ConnectInvite(JoinStep::ChooseHandle { focused_field, .. }) => {
                    Some((14 + (*focused_field as u8).min(1), false))
                }
                Modal::ConnectInvite(JoinStep::ResetPassphrase { .. }) => Some((16, false)),
                Modal::ConnectInvite(_) => None,
                Modal::SetPassphrase { focused_field, .. } => {
                    Some((17 + (*focused_field as u8).min(1), false))
                }
                Modal::Feedback { .. } => Some((20, true)),
                Modal::ConfirmUpload { .. } => Some((21, true)),
                Modal::ConfirmDelete { .. }
                | Modal::AvatarCrop { .. }
                | Modal::MemberProfile { .. } => None,
                Modal::Settings { focused_field, .. } => {
                    Some((25 + (*focused_field as u8).min(6), *focused_field == 5 || *focused_field == 6))
                }
                Modal::EmojiManager { tab, .. } => Some((if *tab == 0 { 26 } else { 27 }, false)),
            };
        }
        if in_forum_compose {
            return match self.focus {
                Focus::ForumTitle => Some((30, false)),
                Focus::ForumBody => Some((31, true)),
                _ => None,
            };
        }
        if self.focus == Focus::Composer && has_stream {
            Some((1, true))
        } else {
            None
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn sync_web_ime_from_active(&mut self) {
        if !self.web_ime_focused {
            return;
        }
        if let Some(ed) = self.active_input_mut() {
            let (a, f) = ed.utf16_offsets();
            let text = ed.text.clone();
            crate::platform::sync_web_ime(&text, a, f, true);
        }
    }

    fn request_soft_keyboard(&mut self, hit: &Hit) {
        let is_text_hit = matches!(
            hit,
            Hit::Composer
                | Hit::SendMessage
                | Hit::ModalField(_)
                | Hit::ForumPostField(_)
                | Hit::ReplyMessage(_)
                | Hit::EditMessage(_)
        );
        #[cfg(target_arch = "wasm32")]
        {
            if is_text_hit {
                let multiline = self.focus_input_state().is_some_and(|(_, m)| m);
                let (text, a, f) = self
                    .active_input_mut()
                    .map(|ed| {
                        let (a, f) = ed.utf16_offsets();
                        (ed.text.clone(), a, f)
                    })
                    .unwrap_or_default();
                self.web_ime_focused = true;
                crate::platform::focus_web_ime(multiline, &text, a, f);
            } else {
                self.web_ime_focused = false;
                crate::platform::blur_web_ime();
            }
        }
        #[cfg(target_os = "android")]
        {
            if is_text_hit {
                let already_composer = matches!(hit, Hit::SendMessage) && self.android_last_focus_key == 1;
                if !already_composer {
                    self.android_keyboard_request = true;
                }
            }
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        let _ = is_text_hit;
    }

    fn paint_icon_button(
        &mut self,
        layer: &mut Layer,
        hit: Hit,
        rect: Rect,
        icon: Icon,
        icon_size: f32,
        enabled: bool,
        primary: bool,
        danger: bool,
        round: bool,
        clip: Rect,
    ) {
        let radius = if round {
            rect.width.min(rect.height) * 0.5
        } else {
            7.0 * (rect.height / 34.0).clamp(0.7, 1.4)
        };
        let (bg, ink) = if !enabled {
            (0x1b2330, 0x5c6b80)
        } else if danger {
            let b = if self.controls.is_pressed(&hit) {
                0x6e2830
            } else if self.controls.is_hovered(&hit) {
                0x8c333d
            } else {
                0x522127
            };
            (b, 0xffd0d5)
        } else if primary {
            let b = if self.controls.is_pressed(&hit) {
                0x4bbce8
            } else if self.controls.is_hovered(&hit) {
                0x80ddff
            } else {
                0x67d4ff
            };
            (b, 0x042636)
        } else {
            let b = if self.controls.is_pressed(&hit) {
                0x161e2a
            } else if self.controls.is_hovered(&hit) {
                0x263448
            } else {
                0x1c2534
            };
            (b, 0xd8e5f5)
        };
        layer.rounded(rect, [radius; 4], color(bg), clip);
        let ir = Rect::new(
            rect.x + (rect.width - icon_size) * 0.5,
            rect.y + (rect.height - icon_size) * 0.5,
            icon_size,
            icon_size,
        );
        layer.icon(icon, ink, ir, intersect(rect, clip));
        if enabled {
            self.hit_rects.push((hit, intersect(rect, clip)));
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
        self.paint_button_styled(layer, hit, rect, label, size, true, primary, clip);
    }

    fn paint_button_styled(
        &mut self,
        layer: &mut Layer,
        hit: Hit,
        rect: Rect,
        label: &str,
        size: f32,
        enabled: bool,
        primary: bool,
        clip: Rect,
    ) {
        let s = (size / 13.0).max(0.8);
        let (bg, ink) = if !enabled {
            (0x1b2330, 0x5c6b80)
        } else if primary {
            let b = if self.controls.is_pressed(&hit) {
                0x4bbce8
            } else if self.controls.is_hovered(&hit) {
                0x80ddff
            } else {
                0x67d4ff
            };
            (b, 0x042636)
        } else {
            let b = if self.controls.is_pressed(&hit) {
                0x171f2b
            } else if self.controls.is_hovered(&hit) {
                0x263347
            } else {
                0x1d2635
            };
            (b, 0xe5effa)
        };
        layer.rounded(rect, [7.0 * s; 4], color(bg), clip);
        self.renderer.centered_label(
            layer,
            label,
            rect,
            size,
            color(ink),
            primary,
            true,
            intersect(rect, clip),
        );
        if enabled {
            self.hit_rects.push((hit, intersect(rect, clip)));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_avatar(
        &mut self,
        layer: &mut Layer,
        rect: Rect,
        handle: &str,
        avatar_id: Option<&str>,
        is_bot: bool,
        font_px: f32,
        clip: Rect,
    ) {
        let radius = rect.width.min(rect.height) * 0.5;
        if let Some(aid) = avatar_id
            && let Some(sz) = self.renderer.image_size(aid)
        {
            layer.image_cover(aid.to_owned(), rect, sz, [radius; 4], clip);
            return;
        }
        let av_bg = if is_bot {
            0x5c4bb0
        } else {
            avatar_color(handle)
        };
        layer.rounded(rect, [radius; 4], color(av_bg), clip);
        let init: String = handle
            .chars()
            .find(|c| c.is_ascii_alphanumeric())
            .unwrap_or('?')
            .to_ascii_uppercase()
            .to_string();
        self.renderer.centered_label(
            layer,
            &init,
            rect,
            font_px,
            color(0xf5f8fd),
            true,
            true,
            clip,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_message_row(
        &mut self,
        layer: &mut Layer,
        msg: &Message,
        by_id: &HashMap<&str, &Message>,
        row_rect: Rect,
        clip: Rect,
        s: f32,
        gutter_w: f32,
        avatar_d: f32,
        font_px: f32,
        grouped: bool,
        av_top_rel: Option<f32>,
        is_self: bool,
        is_bot: bool,
        has_reply: bool,
        self_id: &str,
        is_hovered: bool,
        offscreen: bool,
    ) {
        let full_x = row_rect.x + 16.0 * s;
        let full_w = (row_rect.width - 34.0 * s).max(80.0);
        let beside_av = !grouped || av_top_rel.is_some();
        let content_x = if beside_av { row_rect.x + gutter_w } else { full_x };
        let content_w = if beside_av {
            (row_rect.width - gutter_w - 18.0 * s).max(80.0)
        } else {
            full_w
        };

        if !offscreen {
            if is_hovered {
                layer.rect(row_rect, color(0x1b222e), clip);
            }
            self.hit_rects
                .push((Hit::MessageBubble(msg.id.clone()), intersect(row_rect, clip)));
        }

        let author_member = self.members.get(&msg.author_id).cloned();
        let author_name = author_member
            .as_ref()
            .map(|m| m.handle.clone())
            .unwrap_or_else(|| "member".into());
        let author_avatar = author_member
            .as_ref()
            .and_then(|m| m.avatar_attachment_id.clone());
        let chat_scale = self.store.clamped_chat_text_scale();

        let mut cy = row_rect.y + if grouped { 2.0 * s } else { 4.0 * s };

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
                    let snip: String = chars.by_ref().take(72).collect();
                    let dots = if chars.next().is_some() { "..." } else { "" };
                    format!("@{who}: {snip}{dots}")
                })
                .unwrap_or_else(|| "Replying to earlier message".into());
            let qrow = Rect::new(content_x, cy, content_w, 18.0 * s);
            let conn_x = row_rect.x + 16.0 * s + avatar_d * 0.5;
            let conn_w = (content_x - conn_x - 8.0 * s).max(16.0 * s);
            layer.rounded(
                Rect::new(conn_x, cy + 8.0 * s, conn_w, 2.0 * s),
                [1.0; 4],
                color(0x3a4a63),
                clip,
            );
            layer.rounded(
                Rect::new(conn_x, cy + 8.0 * s, 2.0 * s, 14.0 * s),
                [1.0; 4],
                color(0x3a4a63),
                clip,
            );
            self.renderer.centered_label(
                layer,
                &quote_text,
                qrow,
                11.5 * s * chat_scale,
                color(0x8ea3bd),
                false,
                false,
                intersect(qrow, clip),
            );
            cy += 22.0 * s;
        }

        let av_bottom = av_top_rel
            .map(|top| row_rect.y + top + avatar_d)
            .unwrap_or(cy);
        if let Some(top_rel) = av_top_rel
            && (!grouped || offscreen || is_hovered)
        {
            let av_rect = Rect::new(row_rect.x + 16.0 * s, row_rect.y + top_rel, avatar_d, avatar_d);
            self.paint_avatar(
                layer,
                av_rect,
                &author_name,
                author_avatar.as_deref(),
                is_bot,
                (avatar_d * 0.42).max(15.0 * s),
                clip,
            );
            if !offscreen && !grouped {
                self.hit_rects.push((
                    Hit::OpenMemberProfile(msg.author_id.clone()),
                    intersect(av_rect, clip),
                ));
            }
        }

        if !grouped {
            let head_px = 13.5 * s * chat_scale;
            let hrow = Rect::new(content_x, cy, content_w, 19.0 * s * chat_scale);
            let name_color = if is_self {
                0x8fd4f8
            } else if is_bot {
                0xc6b3ff
            } else {
                0xedf4fc
            };
            let nw = self.renderer.centered_label(
                layer,
                &author_name,
                hrow,
                head_px,
                color(name_color),
                true,
                false,
                clip,
            );
            if !offscreen {
                let name_hit_rect = Rect::new(content_x, hrow.y, nw.min(content_w), hrow.height);
                self.hit_rects.push((
                    Hit::OpenMemberProfile(msg.author_id.clone()),
                    intersect(name_hit_rect, clip),
                ));
            }
            let handle_baseline_y = hrow.y + hrow.height * 0.5 + 0.36 * head_px;
            let mut mx = content_x + nw + 8.0 * s;
            if is_bot {
                let pill_h = 16.0 * s * chat_scale;
                let pill = Rect::new(
                    mx,
                    hrow.y + (hrow.height - pill_h) * 0.5,
                    32.0 * s * chat_scale,
                    pill_h,
                );
                layer.rounded(pill, [4.0 * s; 4], color(0x52429c), clip);
                self.renderer.centered_label(
                    layer,
                    "BOT",
                    pill,
                    9.5 * s * chat_scale,
                    color(0xf0ebff),
                    true,
                    true,
                    clip,
                );
                mx += 38.0 * s * chat_scale;
            }
            if msg.pinned {
                let pill_h = 16.0 * s * chat_scale;
                let pill = Rect::new(
                    mx,
                    hrow.y + (hrow.height - pill_h) * 0.5,
                    44.0 * s * chat_scale,
                    pill_h,
                );
                layer.rounded(pill, [4.0 * s; 4], color(0x284359), clip);
                self.renderer.centered_label(
                    layer,
                    "PIN",
                    pill,
                    9.0 * s * chat_scale,
                    color(0x9ee0ff),
                    true,
                    true,
                    clip,
                );
                mx += 50.0 * s * chat_scale;
            }
            let is_pending = msg.id.starts_with("__outbox:");
            let (ts, ts_col) = if is_pending {
                (
                    if self.connected {
                        "Sending...".into()
                    } else {
                        "Queued · Reconnecting...".into()
                    },
                    0xe5a93b,
                )
            } else if msg.edited_at.is_some() {
                (format!("{} (edited)", fmt_ts(msg.created_at)), 0x74859c)
            } else {
                (fmt_ts(msg.created_at), 0x74859c)
            };
            self.renderer.baseline_label(
                layer,
                &ts,
                mx,
                (content_w - (mx - content_x)).max(20.0),
                handle_baseline_y,
                11.0 * s * chat_scale,
                color(ts_col),
                is_pending,
                false,
                clip,
            );
            cy += 20.0 * s * chat_scale;
        }

        let mut first_baseline_y: Option<f32> = None;
        let mut wrapped_full = !beside_av;
        if !msg.body.trim().is_empty() {
            let body_px = if is_emoji_only_message(&msg.body, &self.custom_emojis) {
                font_px * 1.9
            } else {
                font_px
            };
            let split_at = if beside_av && body_px == font_px {
                self.split_float_body(&msg.body, content_w, body_px, (av_bottom - cy).max(0.0))
            } else {
                None
            };
            if let Some(split_byte) = split_at {
                let top_part = msg.body[..split_byte].trim_end();
                let bot_part = msg.body[split_byte..].trim_start();
                let k_top = format!("{}#ftop", msg.id);
                let k_bot = format!("{}#fbot", msg.id);
                let (h1, md_baseline) = self.renderer.paint_markdown(
                    layer,
                    &k_top,
                    top_part,
                    Vec2::new(content_x, cy),
                    content_w,
                    body_px,
                    false,
                    clip,
                    offscreen,
                );
                first_baseline_y = md_baseline;
                cy = (cy + h1).max(av_bottom + 2.0 * s);
                let (h2, _) = self.renderer.paint_markdown(
                    layer,
                    &k_bot,
                    bot_part,
                    Vec2::new(full_x, cy),
                    full_w,
                    body_px,
                    false,
                    clip,
                    offscreen,
                );
                cy += h2;
                wrapped_full = true;
            } else {
                let (md_h, md_baseline) = self.renderer.paint_markdown(
                    layer,
                    &msg.id,
                    &msg.body,
                    Vec2::new(content_x, cy),
                    content_w,
                    body_px,
                    false,
                    clip,
                    offscreen,
                );
                first_baseline_y = md_baseline;
                cy += md_h;
            }
            if self.store.translate.enabled
                && let Some(translated) = self
                    .translator
                    .get(&msg.id, msg.edited_at)
                    .map(str::to_owned)
            {
                let tr_px = font_px * 0.94;
                let tr_indent = 10.0 * s;
                let tr_w = (content_w - tr_indent).max(40.0);
                let tr_y = cy + 2.0 * s;
                let tr_h = self.renderer.wrapped_text(
                    layer,
                    &translated,
                    Vec2::new(content_x + tr_indent, tr_y),
                    tr_w,
                    tr_px,
                    color(0x9cb7d4),
                    false,
                    clip,
                );
                layer.rounded(
                    Rect::new(
                        content_x + 2.0 * s,
                        tr_y + 1.0 * s,
                        (2.0 * s).max(1.5),
                        (tr_h - 2.0 * s).max(8.0 * s),
                    ),
                    [1.0 * s; 4],
                    color(0x3c7aa3),
                    clip,
                );
                cy = tr_y + tr_h + 4.0 * s;
            }
        }
        let _ = first_baseline_y;
        let (content_x, content_w) = if wrapped_full || cy >= av_bottom {
            (full_x, full_w)
        } else {
            (content_x, content_w)
        };
        for att in &msg.attachments {
            if att.is_image() {
                if let Some((imw, imh)) = self.renderer.image_size(&att.id) {
                    let max_w = content_w.min(480.0 * s);
                    let sc = (max_w / imw as f32)
                        .min((320.0 * s) / imh as f32)
                        .min(1.0);
                    let draw_w = (imw as f32 * sc).max(24.0 * s);
                    let draw_h = (imh as f32 * sc).max(24.0 * s);
                    let img_r = Rect::new(content_x, cy, draw_w, draw_h);
                    let hit = Hit::OpenAttachment(att.id.clone());
                    let hov = !offscreen && self.controls.is_hovered(&hit);
                    if hov {
                        layer.rounded(
                            Rect::new(img_r.x - 1.5, img_r.y - 1.5, img_r.width + 3.0, img_r.height + 3.0),
                            [9.0 * s; 4],
                            color(0x5bbce8),
                            clip,
                        );
                    }
                    layer.image_rounded(att.id.clone(), img_r, [8.0 * s; 4], clip);
                    if !offscreen {
                        self.hit_rects.push((hit, intersect(img_r, clip)));
                    }
                    cy += draw_h + 8.0 * s;
                    continue;
                }
            } else if att.is_video() {
                let card_w = content_w.min(420.0 * s);
                let card_h = (card_w * 9.0 / 16.0).clamp(140.0 * s, 240.0 * s);
                let card = Rect::new(content_x, cy, card_w, card_h);
                let hit = Hit::OpenAttachment(att.id.clone());
                let hov = !offscreen && self.controls.is_hovered(&hit);
                layer.rounded(
                    card,
                    [10.0 * s; 4],
                    color(if hov { 0x4ca9db } else { 0x2a374b }),
                    clip,
                );
                let inner = Rect::new(card.x + 1.0, card.y + 1.0, card.width - 2.0, card.height - 2.0);
                let poster_key = format!("poster:{}", att.id);
                if let Some(psz) = self.renderer.image_size(&poster_key) {
                    layer.image_cover(poster_key, inner, psz, [9.0 * s; 4], clip);
                } else {
                    layer.rounded(inner, [9.0 * s; 4], color(0x0d121a), clip);
                }
                let foot_h = 30.0 * s;
                let foot = Rect::new(inner.x, inner.y + inner.height - foot_h, inner.width, foot_h);
                layer.rounded(
                    foot,
                    [0.0, 0.0, 9.0 * s, 9.0 * s],
                    color_alpha(0x0a0e15, 0.82),
                    clip,
                );
                let play_d = 46.0 * s;
                let play_r = Rect::new(
                    inner.x + (inner.width - play_d) * 0.5,
                    inner.y + (inner.height - foot_h - play_d) * 0.5,
                    play_d,
                    play_d,
                );
                layer.rounded(
                    play_r,
                    [play_d * 0.5; 4],
                    color_alpha(if hov { 0x1c6591 } else { 0x0b1018 }, 0.86),
                    clip,
                );
                let isz = 22.0 * s;
                layer.icon(
                    Icon::Play,
                    0xf2f8ff,
                    Rect::new(
                        play_r.x + (play_r.width - isz) * 0.5 + 1.5 * s,
                        play_r.y + (play_r.height - isz) * 0.5,
                        isz,
                        isz,
                    ),
                    intersect(play_r, clip),
                );
                let dur_str = self
                    .video_durations
                    .get(&att.id)
                    .copied()
                    .filter(|d| *d > 0.0)
                    .map(fmt_duration);
                let meta_str = match dur_str {
                    Some(d) => format!("{}  ·  {}  ·  {}", att.filename, d, fmt_size(att.size)),
                    None => format!("{}  ·  {}", att.filename, fmt_size(att.size)),
                };
                self.renderer.centered_label(
                    layer,
                    &meta_str,
                    Rect::new(foot.x + 10.0 * s, foot.y, (foot.width - 20.0 * s).max(20.0), foot.height),
                    11.5 * s,
                    color(0xd8e7f8),
                    false,
                    false,
                    intersect(foot, clip),
                );
                if !offscreen {
                    self.hit_rects.push((hit, intersect(card, clip)));
                }
                cy += card_h + 8.0 * s;
                continue;
            } else if let Some(text) = self.text_previews.get(&att.id).cloned() {
                let expanded = self.expanded_previews.contains(&att.id);
                let (excerpt, extra_lines) = preview_excerpt(&text, if expanded { 80 } else { 16 });
                let code_px = 12.0 * s * chat_scale;
                let code_h = self.renderer.mono_preview_height(&excerpt, code_px);
                let more_h = if extra_lines > 0 { 16.0 * s } else { 0.0 };
                let foot_h = 30.0 * s;
                let card_w = content_w.min(620.0 * s);
                let card_h = code_h + more_h + 16.0 * s + foot_h;
                let card = Rect::new(content_x, cy, card_w, card_h);
                layer.rounded(card, [8.0 * s; 4], color(0x263244), clip);
                let inner_card = Rect::new(
                    card.x + 1.0,
                    card.y + 1.0,
                    card.width - 2.0,
                    card.height - 2.0,
                );
                layer.rounded(inner_card, [7.0 * s; 4], color(0x10151d), clip);
                let code_clip = intersect(
                    Rect::new(
                        inner_card.x + 10.0 * s,
                        inner_card.y + 8.0 * s,
                        (inner_card.width - 20.0 * s).max(16.0),
                        code_h + more_h,
                    ),
                    clip,
                );
                self.renderer.mono_preview(
                    layer,
                    &excerpt,
                    Vec2::new(inner_card.x + 10.0 * s, inner_card.y + 8.0 * s),
                    code_px,
                    color(0xd6e2f0),
                    code_clip,
                );
                if extra_lines > 0 {
                    self.renderer.label(
                        layer,
                        &format!("... {extra_lines} more lines"),
                        Vec2::new(
                            inner_card.x + 10.0 * s,
                            inner_card.y + 8.0 * s + code_h + 2.0 * s,
                        ),
                        11.0 * s,
                        color(0x74859c),
                        false,
                        clip,
                    );
                }
                let foot = Rect::new(
                    inner_card.x,
                    inner_card.y + inner_card.height - foot_h,
                    inner_card.width,
                    foot_h,
                );
                layer.rect(foot, color(0x161d29), clip);
                layer.rect(
                    Rect::new(foot.x, foot.y, foot.width, 1.0),
                    color(0x263244),
                    clip,
                );
                let isz = 14.0 * s;
                layer.icon(
                    Icon::FileText,
                    0x88b8e0,
                    Rect::new(
                        foot.x + 10.0 * s,
                        foot.y + (foot.height - isz) * 0.5,
                        isz,
                        isz,
                    ),
                    intersect(foot, clip),
                );
                let copy_w = 54.0 * s;
                let copy_r = Rect::new(
                    foot.x + foot.width - copy_w - 6.0 * s,
                    foot.y + 4.0 * s,
                    copy_w,
                    foot.height - 8.0 * s,
                );
                let has_more = text.lines().count() > 16;
                let exp_w = if has_more { 68.0 * s } else { 0.0 };
                let meta_w = (copy_r.x - exp_w - (foot.x + 30.0 * s) - 10.0 * s).max(40.0);
                let meta = format!("{}  ·  {}", att.filename, fmt_size(att.size));
                self.renderer.centered_label(
                    layer,
                    &meta,
                    Rect::new(foot.x + 30.0 * s, foot.y, meta_w, foot.height),
                    11.5 * s,
                    color(0xa9bdd6),
                    false,
                    false,
                    intersect(foot, clip),
                );
                if !offscreen {
                    if has_more {
                        let exp_r = Rect::new(
                            copy_r.x - exp_w - 6.0 * s,
                            copy_r.y,
                            exp_w,
                            copy_r.height,
                        );
                        self.paint_button(
                            layer,
                            Hit::ToggleFilePreview(att.id.clone()),
                            exp_r,
                            if expanded { "Collapse" } else { "Expand" },
                            10.5 * s,
                            false,
                            intersect(foot, clip),
                        );
                    }
                    self.paint_button(
                        layer,
                        Hit::CopyFilePreview(att.id.clone()),
                        copy_r,
                        "Copy",
                        10.5 * s,
                        false,
                        intersect(foot, clip),
                    );
                }
                cy += card_h + 8.0 * s;
                continue;
            }
            let chip = Rect::new(content_x, cy, content_w.min(320.0 * s), 28.0 * s);
            let chip_hit = if att.is_image() {
                Hit::OpenAttachment(att.id.clone())
            } else {
                Hit::DownloadAttachment(att.id.clone())
            };
            layer.rounded(
                chip,
                [6.0 * s; 4],
                color(if !offscreen && self.controls.is_hovered(&chip_hit) {
                    0x1c2736
                } else {
                    0x131922
                }),
                clip,
            );
            let isz = 14.0 * s;
            layer.icon(
                Icon::FileText,
                0x88b8e0,
                Rect::new(chip.x + 8.0 * s, chip.y + (chip.height - isz) * 0.5, isz, isz),
                intersect(chip, clip),
            );
            let chip_text = format!("{} ({})", att.filename, fmt_size(att.size));
            self.renderer.centered_label(
                layer,
                &chip_text,
                Rect::new(chip.x + 28.0 * s, chip.y, chip.width - 36.0 * s, chip.height),
                11.5 * s,
                color(0x9fc5e8),
                false,
                false,
                intersect(chip, clip),
            );
            if !offscreen {
                self.hit_rects.push((chip_hit, intersect(chip, clip)));
            }
            cy += 34.0 * s;
        }

        if !msg.reactions.is_empty() {
            cy += 4.0 * s;
            let row_h = 30.0 * s;
            let emoji_px = 19.0 * s;
            let count_px = 12.5 * s;
            let attr_px = 12.0 * s;
            let add_sz = 26.0 * s;
            let total_rows = msg.reactions.len();
            for (r_idx, grp) in msg.reactions.iter().enumerate() {
                let mine = grp.member_ids.iter().any(|id| id == self_id);
                let count_str = grp.member_ids.len().to_string();
                let custom_att = if let Some((em_name, em_id)) = parse_custom_emoji_token(&grp.emoji)
                {
                    self.custom_emojis
                        .iter()
                        .find(|e| e.id == em_id || e.name.eq_ignore_ascii_case(em_name))
                        .map(|e| e.attachment_id.clone())
                } else {
                    grp.emoji
                        .strip_prefix(':')
                        .and_then(|s| s.strip_suffix(':'))
                        .and_then(|inner| {
                            self.custom_emojis
                                .iter()
                                .find(|e| e.name.eq_ignore_ascii_case(inner))
                                .map(|e| e.attachment_id.clone())
                        })
                };
                let custom_sz = 22.0 * s;
                let emoji_w = if custom_att.is_some() {
                    custom_sz
                } else {
                    self.renderer
                        .measure_text(&grp.emoji, emoji_px, false)
                        .x
                        .max(emoji_px)
                };
                let count_w = self.renderer.measure_text(&count_str, count_px, mine).x;
                let pill_w = emoji_w + count_w + 22.0 * s;
                let pill = Rect::new(content_x, cy, pill_w, row_h);
                let hit = Hit::ToggleReaction {
                    message_id: msg.id.clone(),
                    emoji: grp.emoji.clone(),
                };
                let hovered = !offscreen && self.controls.is_hovered(&hit);
                let pill_bg = if mine {
                    0x1f4d6e
                } else if hovered {
                    0x273345
                } else {
                    0x18202c
                };
                layer.rounded(
                    pill,
                    [row_h * 0.5; 4],
                    color(if mine { 0x3b8ec2 } else { 0x2a3647 }),
                    clip,
                );
                layer.rounded(
                    Rect::new(pill.x + 1.0, pill.y + 1.0, pill.width - 2.0, pill.height - 2.0),
                    [(row_h * 0.5 - 1.0).max(2.0); 4],
                    color(pill_bg),
                    clip,
                );
                if let Some(att_id) = &custom_att {
                    let img_rect = Rect::new(
                        pill.x + 8.0 * s,
                        pill.y + (row_h - custom_sz) * 0.5,
                        custom_sz,
                        custom_sz,
                    );
                    if let Some(sz) = self.renderer.image_size(att_id) {
                        layer.image_contain(
                            att_id.clone(),
                            img_rect,
                            sz,
                            [3.0 * s; 4],
                            intersect(pill, clip),
                        );
                    } else {
                        layer.rounded(img_rect, [4.0 * s; 4], color(0x283548), intersect(pill, clip));
                    }
                } else {
                    self.renderer.centered_label(
                        layer,
                        &grp.emoji,
                        Rect::new(pill.x + 8.0 * s, pill.y, emoji_w, row_h),
                        emoji_px,
                        color(0xffffff),
                        false,
                        true,
                        intersect(pill, clip),
                    );
                }
                self.renderer.centered_label(
                    layer,
                    &count_str,
                    Rect::new(pill.x + 8.0 * s + emoji_w + 5.0 * s, pill.y, count_w + 2.0 * s, row_h),
                    count_px,
                    color(if mine { 0xd8f1ff } else { 0xb5c6db }),
                    mine,
                    false,
                    intersect(pill, clip),
                );

                let names: Vec<String> = grp
                    .member_ids
                    .iter()
                    .map(|id| {
                        if let Some(m) = self.members.get(id) {
                            format!("@{}", m.handle)
                        } else if let Some(me) = &self.self_member
                            && &me.id == id
                        {
                            format!("@{}", me.handle)
                        } else {
                            "@user".to_owned()
                        }
                    })
                    .collect();

                let is_last = r_idx + 1 == total_rows;
                let attr_x = pill.x + pill.width + 10.0 * s;
                let reserve_add = if is_last && !offscreen { add_sz + 8.0 * s } else { 0.0 };
                let avail_w = (content_x + content_w - attr_x - reserve_add).max(0.0);
                let mut shown = String::new();
                let mut shown_count = 0usize;
                for (ni, name) in names.iter().enumerate() {
                    let sep = if ni == 0 { "" } else { ", " };
                    let remaining = names.len().saturating_sub(ni + 1);
                    let suffix = if remaining > 0 {
                        format!(" +{remaining}")
                    } else {
                        String::new()
                    };
                    let candidate = format!("{shown}{sep}{name}{suffix}");
                    if ni == 0 || self.renderer.measure_text(&candidate, attr_px, false).x <= avail_w {
                        shown.push_str(sep);
                        shown.push_str(name);
                        shown_count = ni + 1;
                    } else {
                        break;
                    }
                }
                let truncated = shown_count < names.len();
                if truncated {
                    let rem = names.len() - shown_count;
                    if shown.is_empty() {
                        shown = format!("+{rem}");
                    } else {
                        shown.push_str(&format!(" +{rem}"));
                    }
                }
                let attr_w = self.renderer.measure_text(&shown, attr_px, false).x.min(avail_w);
                if avail_w > 16.0 * s && !shown.is_empty() {
                    self.renderer.centered_label(
                        layer,
                        &shown,
                        Rect::new(attr_x, cy, avail_w, row_h),
                        attr_px,
                        color(0x93a8c2),
                        false,
                        false,
                        clip,
                    );
                }
                let row_hit_rect = Rect::new(
                    pill.x,
                    pill.y,
                    (pill.width + 10.0 * s + attr_w).min(content_w - reserve_add),
                    row_h,
                );
                if !offscreen {
                    self.hit_rects.push((hit, intersect(row_hit_rect, clip)));
                    if hovered && (truncated || custom_att.is_some()) {
                        self.hovered_reaction_tooltip = Some((
                            row_hit_rect,
                            format!("{}  {}", grp.emoji, names.join(", ")),
                        ));
                    }
                }
                if is_last && !offscreen {
                    let add_x = (attr_x + attr_w + 8.0 * s)
                        .min(content_x + content_w - add_sz);
                    let add_r = Rect::new(add_x, cy + (row_h - add_sz) * 0.5, add_sz, add_sz);
                    self.paint_icon_button(
                        layer,
                        Hit::OpenReactionPicker(msg.id.clone()),
                        add_r,
                        Icon::Smile,
                        14.0 * s,
                        true,
                        false,
                        false,
                        true,
                        clip,
                    );
                }
                cy += 34.0 * s;
            }
        }
    }
}

impl ChadApp for VibecordApp {
    fn update(&mut self, ctx: &mut Ctx) {
        self.process_net_events(ctx);
        let _ = self.translator.poll();
        let (_, update_err) = self.updater.poll();
        if let Some(err) = update_err {
            self.set_toast(err);
        }
        let now = now_secs();
        let scale = self.effective_scale(ctx);
        let _ = self.renderer.tick_animations(ctx, ctx.dt);
        let mut animated = self.renderer.has_animations();
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        if let Some(player) = &mut self.video_player {
            if let Some(f) = player.take_frame() {
                self.renderer.update_yuv420_frame(
                    ctx,
                    "video:player",
                    f.width,
                    f.height,
                    &f.y,
                    &f.u,
                    &f.v,
                );
                animated = true;
            }
        }
        if let Some(auto) = &self.autoscroll {
            let speed = auto.speed(scale);
            if speed != 0.0 && self.body_max_scroll > 0.0 {
                let prev = self.scroll_y;
                self.scroll_y = (self.scroll_y + speed * ctx.dt.clamp(0.0, 0.05))
                    .clamp(0.0, self.body_max_scroll);
                if speed < 0.0 {
                    self.stick_to_bottom = false;
                } else if self.scroll_y > prev && self.scroll_y >= self.body_max_scroll - 1.0 {
                    self.stick_to_bottom = true;
                }
            }
            animated = true;
        }
        if let Some(next_y) =
            self.minimap
                .advance(self.scroll_y, self.body_max_scroll, ctx.dt, scale)
        {
            self.scroll_y = next_y;
            self.stick_to_bottom = next_y >= self.body_max_scroll - 1.0;
            if self.minimap.jump_target.is_some() {
                animated = true;
            }
        }
        if self.body_scroll.active() {
            let prev = self.scroll_y;
            self.scroll_y = self
                .body_scroll
                .advance(self.scroll_y, self.body_max_scroll, ctx.dt, scale);
            if self.scroll_y > prev && self.scroll_y >= self.body_max_scroll - 1.0 {
                self.stick_to_bottom = true;
            }
            if self.body_scroll.active() {
                animated = true;
            }
        }
        if self.sidebar_motion.active() {
            self.sidebar_scroll = self.sidebar_motion.advance(
                self.sidebar_scroll,
                self.sidebar_max_scroll,
                ctx.dt,
                scale,
            );
            if self.sidebar_motion.active() {
                animated = true;
            }
        }
        if let Some((target, delta)) = self.touch_fling.step(web_time::Instant::now()) {
            match target {
                TouchScrollTarget::Body => {
                    let prev = self.scroll_y;
                    self.scroll_y = (self.scroll_y + delta).clamp(0.0, self.body_max_scroll);
                    if delta < 0.0 {
                        self.stick_to_bottom = false;
                    } else if self.scroll_y > prev && self.scroll_y >= self.body_max_scroll - 1.0 {
                        self.stick_to_bottom = true;
                    }
                    if (self.scroll_y <= 0.0 && delta < 0.0)
                        || (self.scroll_y >= self.body_max_scroll && delta > 0.0)
                    {
                        self.touch_fling.cancel();
                    }
                }
                TouchScrollTarget::Sidebar => {
                    self.sidebar_scroll =
                        (self.sidebar_scroll + delta).clamp(0.0, self.sidebar_max_scroll);
                    if (self.sidebar_scroll <= 0.0 && delta < 0.0)
                        || (self.sidebar_scroll >= self.sidebar_max_scroll && delta > 0.0)
                    {
                        self.touch_fling.cancel();
                    }
                }
            }
            if self.touch_fling.is_active() {
                animated = true;
            }
        }
        // Long-press hold detection & edge auto-scroll during touch text selection.
        if let Some(t) = &mut self.touch {
            if !t.scrolling && !t.long_press_fired && t.selection.is_none() {
                if now - t.started_at >= 0.38 {
                    let start = t.start;
                    t.long_press_fired = true;
                    self.controls.press(None);
                    let hit = hit_test(&self.hit_rects, start);
                    if let Some(ref h) = hit
                        && matches!(h, Hit::Composer | Hit::ModalField(_) | Hit::ForumPostField(_))
                    {
                        self.focus = match h {
                            Hit::Composer => Focus::Composer,
                            Hit::ForumPostField(0) => Focus::ForumTitle,
                            Hit::ForumPostField(_) => Focus::ForumBody,
                            Hit::ModalField(idx) => {
                                set_modal_focused_field(&mut self.modal, *idx);
                                Focus::ModalField
                            }
                            _ => Focus::None,
                        };
                        let chain = self.renderer.ui_regular;
                        let mut empty_editor = false;
                        let mut has_sel = false;
                        if let Some(ed) = editor_for_hit_in(
                            h,
                            &mut self.modal,
                            &mut self.forum_title,
                            &mut self.forum_body,
                            &mut self.composer,
                        ) {
                            empty_editor = ed.text.is_empty();
                            ed.mouse_down(&mut self.renderer.text, chain, start, 2, false);
                            has_sel = !ed.selected().is_empty();
                        }
                        if empty_editor {
                            self.touch_selection_active = false;
                        } else {
                            t.selection =
                                Some(TouchSelectionDrag::EditorLongPress { hit: h.clone() });
                            self.touch_selection_active = has_sel;
                        }
                        #[cfg(target_os = "android")]
                        {
                            ctx.selection_haptic();
                            self.android_input_revision =
                                self.android_input_revision.wrapping_add(1).max(1);
                            if empty_editor {
                                self.android_text_menu_request = true;
                            }
                        }
                        #[cfg(not(target_os = "android"))]
                        let _ = (empty_editor, has_sel);
                        animated = true;
                    } else if self.modal.is_none() && contains(self.last_body_rect, start) {
                        self.body_scroll.stop();
                        self.minimap.cancel();
                        self.reaction_picker_msg = None;
                        if let Some(pt) = self.renderer.text_at(start, 8.0 * scale, 14.0 * scale) {
                            self.mobile_action_msg = Some(pt.key.clone());
                            self.renderer.select_word_at(&pt);
                            self.selecting_messages = true;
                            t.selection = Some(TouchSelectionDrag::MessageLongPress);
                            self.touch_selection_active = true;
                        } else if let Some(Hit::MessageBubble(id)) = hit
                            && !id.starts_with("__outbox:")
                        {
                            self.renderer.clear_selection();
                            self.touch_selection_active = false;
                            self.mobile_action_msg = Some(id);
                        }
                        animated = true;
                    }
                } else {
                    animated = true;
                }
            } else if matches!(
                t.selection,
                Some(TouchSelectionDrag::MessageLongPress | TouchSelectionDrag::MessageHandle)
            ) && self.body_max_scroll > 0.0
            {
                let margin = 28.0 * scale;
                let y = t.last.y;
                let top = self.last_body_rect.y;
                let bot = self.last_body_rect.y + self.last_body_rect.height;
                let speed = if y < top + margin {
                    (y - (top + margin)) * 18.0
                } else if y > bot - margin {
                    (y - (bot - margin)) * 18.0
                } else {
                    0.0
                };
                if speed != 0.0 {
                    self.scroll_y = (self.scroll_y
                        + speed.clamp(-1400.0 * scale, 1400.0 * scale) * ctx.dt.clamp(0.0, 0.05))
                    .clamp(0.0, self.body_max_scroll);
                    if speed < 0.0 {
                        self.stick_to_bottom = false;
                    }
                    if let Some(pt) = self.renderer.nearest_text(t.last) {
                        self.renderer.extend_selection(pt);
                    }
                    animated = true;
                }
            }
        }
        // Outbox watchdog: if a sent message/edit is un-acked after 4s on a supposedly live socket,
        // assume half-open TCP death and reconnect immediately so queued text is delivered without drop.
        if self.connected && (!self.outbox.is_empty() || !self.pending_edits.is_empty()) {
            let stale_msg = self.outbox.iter().any(|e| now - e.last_sent_at >= 4.0);
            let stale_edit = self.pending_edits.iter().any(|(_, _, t)| now - *t >= 4.0);
            if stale_msg || stale_edit {
                self.connected = false;
                self.conn_state = ConnState::Connecting;
                self.status_line = "Reconnecting...".into();
                for e in &mut self.outbox {
                    e.last_sent_at = now;
                }
                for (_, _, t) in &mut self.pending_edits {
                    *t = now;
                }
                self.net.send(NetCommand::ReconnectNow);
            }
            animated = true;
        }
        if let Some((_, expires_at)) = &self.toast {
            if now >= *expires_at {
                self.toast = None;
            }
            animated = true;
        }
        if animated {
            ctx.request_redraw();
        }
    }

    fn event(&mut self, ctx: &mut Ctx, event: &WindowEvent) {
        match event {
            WindowEvent::CloseRequested => ctx.exit(),
            WindowEvent::Focused(focused) => {
                if *focused {
                    self.updater.check_if_stale(60);
                } else {
                    self.touch = None;
                    self.touch_fling.cancel();
                    self.controls.press(None);
                    if let Some(v) = &mut self.media_viewer {
                        v.touches.clear();
                        v.pinch_active = false;
                        v.touch_swipe_x = 0.0;
                        v.touch_swipe_y = 0.0;
                        v.touch_moved = false;
                    }
                }
                ctx.request_redraw();
            }
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            WindowEvent::DragEntered { id, .. } => {
                use chad::winit::{data_transfer::TypeHint, event_loop::DndAction};
                if let Some(el) = ctx.event_loop()
                    && el.data_transfer(*id).is_ok_and(|t| t.has_type(&TypeHint::UriList))
                {
                    let _ = el.set_valid_dnd_actions(*id, &[DndAction::Copy]);
                    self.drag_hover = true;
                    ctx.request_redraw();
                }
            }
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            WindowEvent::DragDropped { id, .. } => {
                use chad::winit::data_transfer::TypeHint;
                self.drag_hover = false;
                if let Some(el) = ctx.event_loop()
                    && let Ok(serial) = el.fetch_data_transfer(*id, &TypeHint::UriList)
                {
                    self.pending_drops.insert((*id, serial));
                }
                ctx.request_redraw();
            }
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            WindowEvent::DragLeft { id } => {
                self.drag_hover = false;
                self.pending_drops.retain(|(drop_id, _)| drop_id != id);
                ctx.request_redraw();
            }
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            WindowEvent::DataTransferReceived { id, serial, value }
                if self.pending_drops.contains(&(*id, *serial)) =>
            {
                match value.try_as_uris() {
                    Ok(uris) => {
                        self.pending_drops.remove(&(*id, *serial));
                        if let Some(path) = uris.iter().find_map(|u| parse_file_uri(u))
                            && let Ok(bytes) = std::fs::read(&path)
                        {
                            let filename = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("file.bin")
                                .to_owned();
                            let mime = guess_mime(&filename).to_owned();
                            self.open_drop_confirm(ctx, filename, mime, bytes);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => {
                        self.pending_drops.remove(&(*id, *serial));
                    }
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::PointerMoved {
                timestamp,
                position,
                source: PointerSource::Touch { finger_id, .. },
                ..
            } => {
                let pos = Vec2::new(position.x as f32, position.y as f32);
                self.cursor = pos;
                let fid = finger_id.into_raw();
                let scale = self.effective_scale(ctx);
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                {
                    if let Some(slot) = v.touches.iter().position(|(id, _)| *id == fid as u64) {
                        if v.touches.len() >= 2 {
                            let old_p0 = v.touches[0].1;
                            let old_p1 = v.touches[1].1;
                            v.touches[slot].1 = pos;
                            let new_p0 = v.touches[0].1;
                            let new_p1 = v.touches[1].1;
                            let old_mid = Vec2::new(
                                (old_p0.x + old_p1.x) * 0.5,
                                (old_p0.y + old_p1.y) * 0.5,
                            );
                            let new_mid = Vec2::new(
                                (new_p0.x + new_p1.x) * 0.5,
                                (new_p0.y + new_p1.y) * 0.5,
                            );
                            let old_dist = (old_p1.x - old_p0.x).hypot(old_p1.y - old_p0.y);
                            let new_dist = (new_p1.x - new_p0.x).hypot(new_p1.y - new_p0.y);
                            if v.current().is_some_and(Attachment::is_image)
                                && old_dist > 10.0
                                && new_dist > 10.0
                            {
                                let factor = (new_dist / old_dist).clamp(0.75, 1.35);
                                let old_zoom = v.zoom;
                                let new_zoom = (old_zoom * factor).clamp(0.85, 12.0);
                                let cx = v.stage_rect.x + v.stage_rect.width * 0.5;
                                let cy = v.stage_rect.y + v.stage_rect.height * 0.5;
                                v.pan.x += new_mid.x - old_mid.x;
                                v.pan.y += new_mid.y - old_mid.y;
                                if new_zoom <= 1.01 {
                                    v.zoom = new_zoom;
                                    v.pan = Vec2::default();
                                } else {
                                    let rel_x = new_mid.x - cx - v.pan.x;
                                    let rel_y = new_mid.y - cy - v.pan.y;
                                    let ratio = new_zoom / old_zoom.max(0.01);
                                    v.zoom = new_zoom;
                                    v.pan.x -= rel_x * (ratio - 1.0);
                                    v.pan.y -= rel_y * (ratio - 1.0);
                                }
                            }
                        } else if !v.pinch_active {
                            v.touches[0].1 = pos;
                            let dx = pos.x - v.touch_start.x;
                            let dy = pos.y - v.touch_start.y;
                            if !v.touch_moved && dx.hypot(dy) > 8.0 * scale {
                                v.touch_moved = true;
                            }
                            if v.touch_moved {
                                if v.zoom > 1.01 {
                                    v.pan.x = v.touch_pan_start.x + dx;
                                    v.pan.y = v.touch_pan_start.y + dy;
                                } else if dx.abs() >= dy.abs() && v.items.len() > 1 {
                                    v.touch_swipe_x = dx;
                                    v.touch_swipe_y = 0.0;
                                } else if dy > 0.0 {
                                    v.touch_swipe_y = dy;
                                    v.touch_swipe_x = 0.0;
                                }
                            }
                        } else {
                            // Transitioned from 2 fingers down to 1 finger: allow smooth pan while zoomed.
                            v.touches[0].1 = pos;
                            if v.zoom > 1.01 {
                                v.pan.x = v.touch_pan_start.x + (pos.x - v.touch_start.x);
                                v.pan.y = v.touch_pan_start.y + (pos.y - v.touch_start.y);
                            }
                        }
                        ctx.request_redraw();
                        return;
                    }
                    return;
                }
                if self.minimap.touch_finger == Some(fid) {
                    let scale = self.effective_scale(ctx);
                    if let Some(g) = MinimapGeometry::compute(
                        self.last_body_rect,
                        self.scroll_y,
                        self.body_max_scroll,
                        scale,
                    ) {
                        match self.minimap.move_pointer(g, pos, self.body_max_scroll, scale) {
                            Ok(Some(next_y)) => {
                                self.body_scroll.stop();
                                self.touch_fling.cancel();
                                self.scroll_y = next_y;
                                self.stick_to_bottom = next_y >= self.body_max_scroll - 1.0;
                                ctx.request_redraw();
                            }
                            Ok(None) => {}
                            Err(()) => {
                                ctx.request_redraw();
                            }
                        }
                    }
                    return;
                }
                let scale = self.effective_scale(ctx);
                if let Some(t) = &mut self.touch
                    && t.finger_id == fid
                {
                    let prev_last = t.last;
                    t.last = pos;
                    if let Some(sel) = &t.selection {
                        match sel {
                            TouchSelectionDrag::MessageLongPress
                            | TouchSelectionDrag::MessageHandle => {
                                if let Some(pt) = self.renderer.nearest_text(pos)
                                    && self.renderer.extend_selection(pt)
                                {
                                    ctx.request_redraw();
                                }
                            }
                            TouchSelectionDrag::EditorLongPress { hit } => {
                                let chain = self.renderer.ui_regular;
                                if let Some(ed) = editor_for_hit_in(
                                    hit,
                                    &mut self.modal,
                                    &mut self.forum_title,
                                    &mut self.forum_body,
                                    &mut self.composer,
                                ) {
                                    ed.mouse_drag(&mut self.renderer.text, chain, pos);
                                    ctx.request_redraw();
                                }
                            }
                            TouchSelectionDrag::EditorHandle { hit, offset } => {
                                let chain = self.renderer.ui_regular;
                                let target = Vec2::new(pos.x - offset.x, pos.y - offset.y);
                                if let Some(ed) = editor_for_hit_in(
                                    hit,
                                    &mut self.modal,
                                    &mut self.forum_title,
                                    &mut self.forum_body,
                                    &mut self.composer,
                                ) {
                                    ed.hit(&mut self.renderer.text, chain, target, true);
                                    ctx.request_redraw();
                                }
                            }
                        }
                        return;
                    }
                    let ts = timestamp.or_else(|| Some(std::time::Duration::from_secs_f64(now_secs())));
                    self.touch_fling.sample(fid as u64, pos.y, ts);
                    let dx = pos.x - t.start.x;
                    let dy_total = pos.y - t.start.y;
                    if !t.scrolling && (dx * dx + dy_total * dy_total).sqrt() > 8.0 * scale {
                        t.scrolling = true;
                        self.controls.press(None);
                    }
                    if t.scrolling {
                        let step = pos.y - prev_last.y;
                        if t.in_sidebar {
                            self.sidebar_scroll =
                                (self.sidebar_scroll - step).clamp(0.0, self.sidebar_max_scroll);
                        } else {
                            self.scroll_y =
                                (self.scroll_y - step).clamp(0.0, self.body_max_scroll);
                            if step > 0.0 {
                                self.stick_to_bottom = false;
                            }
                        }
                        ctx.request_redraw();
                    }
                }
            }
            WindowEvent::PointerMoved { position, .. } => {
                self.last_input_touch = false;
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                {
                    if self.video_dragging_seek {
                        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                        if let Some(p) = &mut self.video_player {
                            let dur = p.duration_secs();
                            if dur > 0.0 && self.video_seek_rect.width > 1.0 {
                                let frac = ((self.cursor.x - self.video_seek_rect.x)
                                    / self.video_seek_rect.width)
                                    .clamp(0.0, 1.0);
                                p.seek(frac * dur);
                            }
                        }
                        self.update_cursor_icon(ctx);
                        ctx.request_redraw();
                        return;
                    }
                    if v.dragging {
                        let dx = self.cursor.x - v.drag_start.x;
                        let dy = self.cursor.y - v.drag_start.y;
                        if dx * dx + dy * dy > 16.0 {
                            v.drag_moved = true;
                        }
                        if v.zoom > 1.01 {
                            v.pan.x = v.drag_pan_start.x + dx;
                            v.pan.y = v.drag_pan_start.y + dy;
                        }
                        self.update_cursor_icon(ctx);
                        ctx.request_redraw();
                        return;
                    }
                    let hit = hit_test(&self.hit_rects, self.cursor);
                    if hit != self.controls.hovered || v.loupe || v.right_loupe {
                        self.controls.move_pointer(hit);
                        ctx.request_redraw();
                    }
                    self.update_cursor_icon(ctx);
                    return;
                }
                if let Some(Modal::AvatarCrop {
                    img_w,
                    img_h,
                    center_x,
                    center_y,
                    zoom,
                    dragging,
                    drag_last,
                    stage_size,
                    ..
                }) = &mut self.modal
                    && *dragging
                {
                    let dx = self.cursor.x - drag_last.x;
                    let dy = self.cursor.y - drag_last.y;
                    *drag_last = self.cursor;
                    let sz = stage_size.max(32.0);
                    let (_, _, u_span, v_span) =
                        avatar_crop_uv(*img_w, *img_h, *center_x, *center_y, *zoom);
                    *center_x = (*center_x - (dx / sz) * u_span)
                        .clamp(u_span * 0.5, 1.0 - u_span * 0.5);
                    *center_y = (*center_y - (dy / sz) * v_span)
                        .clamp(v_span * 0.5, 1.0 - v_span * 0.5);
                    ctx.request_redraw();
                    return;
                }
                if let Some(auto) = &mut self.autoscroll {
                    auto.pointer = self.cursor;
                    ctx.request_redraw();
                    return;
                }
                if self.minimap.drag.is_some() && self.minimap.touch_finger.is_none() {
                    let scale = self.effective_scale(ctx);
                    if let Some(g) = MinimapGeometry::compute(
                        self.last_body_rect,
                        self.scroll_y,
                        self.body_max_scroll,
                        scale,
                    ) && let Ok(Some(next_y)) =
                        self.minimap
                            .move_pointer(g, self.cursor, self.body_max_scroll, scale)
                    {
                        self.body_scroll.stop();
                        self.scroll_y = next_y;
                        self.stick_to_bottom = next_y >= self.body_max_scroll - 1.0;
                    }
                    ctx.request_redraw();
                    return;
                }
                if let Some(drag_hit) = self.dragging_editor.clone() {
                    let pos = self.cursor;
                    let chain = self.renderer.ui_regular;
                    if let Some(ed) = editor_for_hit_in(
                        &drag_hit,
                        &mut self.modal,
                        &mut self.forum_title,
                        &mut self.forum_body,
                        &mut self.composer,
                    ) {
                        ed.mouse_drag(&mut self.renderer.text, chain, pos);
                    }
                    ctx.request_redraw();
                    return;
                }
                if self.selecting_messages {
                    if let Some(pt) = self.renderer.nearest_text(self.cursor)
                        && self.renderer.extend_selection(pt)
                    {
                        ctx.request_redraw();
                    }
                    return;
                }
                let hit = hit_test(&self.hit_rects, self.cursor);
                if hit != self.controls.hovered {
                    self.controls.move_pointer(hit);
                    ctx.request_redraw();
                }
                self.update_cursor_icon(ctx);
            }
            WindowEvent::PointerLeft { kind, .. } => {
                if let chad::winit::event::PointerKind::Touch(finger_id) = kind {
                    let fid = finger_id.into_raw();
                    if self.touch.as_ref().is_some_and(|t| t.finger_id == fid) {
                        self.touch = None;
                        self.touch_fling.cancel();
                        self.controls.press(None);
                    }
                    if self.minimap.touch_finger == Some(fid) {
                        self.minimap.cancel();
                    }
                    if let Some(v) = &mut self.media_viewer {
                        v.touches.retain(|(id, _)| *id != fid as u64);
                        if v.touches.is_empty() {
                            if v.zoom < 1.02 {
                                v.zoom = 1.0;
                                v.pan = Vec2::default();
                            }
                            v.pinch_active = false;
                            v.touch_swipe_x = 0.0;
                            v.touch_swipe_y = 0.0;
                            v.touch_moved = false;
                        }
                    }
                }
                self.controls.move_pointer(None);
                ctx.request_redraw();
            }
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                timestamp,
                position,
                button: ButtonSource::Touch { finger_id, .. },
                ..
            } => {
                self.last_input_touch = true;
                self.controls.move_pointer(None);
                self.touch_fling.cancel();
                let pos = Vec2::new(position.x as f32, position.y as f32);
                self.cursor = pos;
                let fid = finger_id.into_raw();
                let scale = self.effective_scale(ctx);
                let now = now_secs();
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                {
                    let hit = hit_test(&self.hit_rects, pos);
                    let is_stage_or_backdrop =
                        matches!(hit, None | Some(Hit::ViewerStage | Hit::ViewerBackdrop));
                    if is_stage_or_backdrop || !v.touches.is_empty() {
                        if let Some(slot) = v.touches.iter().position(|(id, _)| *id == fid as u64) {
                            v.touches[slot].1 = pos;
                        } else {
                            v.touches.push((fid as u64, pos));
                        }
                        self.controls.press(None);
                        self.touch = None;
                        if v.touches.len() == 1 {
                            v.pinch_active = false;
                            v.touch_start = pos;
                            v.touch_pan_start = v.pan;
                            v.touch_swipe_x = 0.0;
                            v.touch_swipe_y = 0.0;
                            v.touch_moved = false;
                        } else {
                            v.pinch_active = true;
                            v.touch_moved = true;
                            v.touch_swipe_x = 0.0;
                            v.touch_swipe_y = 0.0;
                        }
                        ctx.request_redraw();
                        return;
                    }
                    // Single touch landed on a HUD button in the media viewer.
                    self.touch = Some(TouchDrag {
                        finger_id: fid,
                        start: pos,
                        last: pos,
                        started_at: now,
                        scrolling: false,
                        in_sidebar: false,
                        long_press_fired: false,
                        selection: None,
                    });
                    self.controls.press(hit);
                    ctx.request_redraw();
                    return;
                }
                let show_rail = !cfg!(any(target_arch = "wasm32", target_os = "android"));
                let layout = Layout::compute(
                    self.viewport_rect(ctx),
                    scale,
                    show_rail,
                    self.sidebar_open,
                    68.0 * scale,
                );
                let in_sidebar = layout.sidebar.width > 0.0 && contains(layout.sidebar, pos);

                // Any touch outside the open compact channels drawer collapses it immediately.
                if self.modal.is_none() && layout.compact && self.sidebar_open && !in_sidebar {
                    self.sidebar_open = false;
                    self.controls.press(None);
                    self.controls.move_pointer(None);
                    self.touch = None;
                    ctx.request_redraw();
                    return;
                }

                // 1. Touch on minimap track (defers tap jump until release; cancels on back-swipe).
                if self.modal.is_none()
                    && !in_sidebar
                    && let Some(g) = MinimapGeometry::compute(
                        self.last_body_rect,
                        self.scroll_y,
                        self.body_max_scroll,
                        scale,
                    )
                    && contains(g.track, pos)
                {
                    self.reaction_picker_msg = None;
                    self.mobile_action_msg = None;
                    self.selecting_messages = false;
                    self.controls.press(None);
                    self.minimap
                        .press(g, pos, self.last_body_rect.height, self.body_max_scroll, Some(fid));
                    ctx.request_redraw();
                    return;
                }

                // 2. Touch on active message selection teardrops.
                if self.modal.is_none()
                    && self.touch_selection_active
                    && let Some((start_c, end_c)) = self.renderer.selection_endpoints()
                {
                    let vis = sanscale::edit::handles(
                        start_c,
                        end_c,
                        self.last_body_rect,
                        8.0 * scale,
                        (2.0 * scale).max(1.5),
                    );
                    if let Some((handle, _)) = sanscale::edit::grab_handle(pos, &vis, 30.0 * scale) {
                        self.renderer
                            .grab_selection_endpoint(handle == sanscale::edit::Handle::Start);
                        self.selecting_messages = true;
                        self.controls.press(None);
                        self.touch = Some(TouchDrag {
                            finger_id: fid,
                            start: pos,
                            last: pos,
                            started_at: now,
                            scrolling: false,
                            in_sidebar: false,
                            long_press_fired: true,
                            selection: Some(TouchSelectionDrag::MessageHandle),
                        });
                        ctx.request_redraw();
                        return;
                    }
                }

                // 3. Touch on active editor selection teardrops.
                if self.touch_selection_active
                    && let Some(active_hit) = match self.focus {
                        Focus::Composer => Some(Hit::Composer),
                        Focus::ForumTitle => Some(Hit::ForumPostField(0)),
                        Focus::ForumBody => Some(Hit::ForumPostField(1)),
                        Focus::ModalField => Some(Hit::ModalField(modal_focused_field(&self.modal))),
                        Focus::None => None,
                    }
                    && let Some(ed) = editor_for_hit_in(
                        &active_hit,
                        &mut self.modal,
                        &mut self.forum_title,
                        &mut self.forum_body,
                        &mut self.composer,
                    )
                    && let Some(offset) = ed.grab_selection_handle(&self.renderer.text, pos)
                {
                    self.controls.press(None);
                    self.touch = Some(TouchDrag {
                        finger_id: fid,
                        start: pos,
                        last: pos,
                        started_at: now,
                        scrolling: false,
                        in_sidebar: false,
                        long_press_fired: true,
                        selection: Some(TouchSelectionDrag::EditorHandle {
                            hit: active_hit,
                            offset,
                        }),
                    });
                    ctx.request_redraw();
                    return;
                }

                let ts = timestamp.or_else(|| Some(std::time::Duration::from_secs_f64(now)));
                self.touch_fling.begin(
                    if in_sidebar {
                        TouchScrollTarget::Sidebar
                    } else {
                        TouchScrollTarget::Body
                    },
                    fid as u64,
                    pos.y,
                    ts,
                );
                self.body_scroll.stop();
                self.sidebar_motion.stop();
                self.touch = Some(TouchDrag {
                    finger_id: fid,
                    start: pos,
                    last: pos,
                    started_at: now,
                    scrolling: false,
                    in_sidebar,
                    long_press_fired: false,
                    selection: None,
                });
                let hit = hit_test(&self.hit_rects, pos);
                self.controls.press(hit);
                ctx.request_redraw();
            }
            WindowEvent::PointerButton {
                state: ElementState::Released,
                timestamp,
                position,
                button: ButtonSource::Touch { finger_id, .. },
                ..
            } => {
                self.last_input_touch = true;
                let pos = Vec2::new(position.x as f32, position.y as f32);
                self.cursor = pos;
                let scale = self.effective_scale(ctx);
                let fid = finger_id.into_raw();
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                {
                    if let Some(slot) = v.touches.iter().position(|(id, _)| *id == fid as u64) {
                        v.touches.remove(slot);
                        if v.touches.len() == 1 {
                            v.touch_start = v.touches[0].1;
                            v.touch_pan_start = v.pan;
                            ctx.request_redraw();
                            return;
                        }
                        if v.touches.is_empty() {
                            if v.zoom < 1.02 {
                                v.zoom = 1.0;
                                v.pan = Vec2::default();
                            }
                            let was_pinch = v.pinch_active;
                            let was_moved = v.touch_moved;
                            let swipe_x = v.touch_swipe_x;
                            let swipe_y = v.touch_swipe_y;
                            let item_count = v.items.len();
                            let is_img = v.current().is_some_and(Attachment::is_image);
                            v.pinch_active = false;
                            v.touch_moved = false;
                            v.touch_swipe_x = 0.0;
                            v.touch_swipe_y = 0.0;

                            if !was_pinch {
                                if was_moved {
                                    if swipe_x.abs() > 64.0 * scale && item_count > 1 {
                                        if swipe_x < 0.0 {
                                            self.step_media_viewer(1);
                                        } else {
                                            self.step_media_viewer(-1);
                                        }
                                    } else if swipe_y > 90.0 * scale {
                                        self.close_media_viewer();
                                    }
                                } else {
                                    let hit = hit_test(&self.hit_rects, pos);
                                    match hit {
                                        Some(Hit::ViewerBackdrop) => {
                                            self.close_media_viewer();
                                        }
                                        Some(Hit::ViewerStage) if is_img => {
                                            let now_ms = Utc::now().timestamp_millis();
                                            let d = (pos.x - v.last_tap_pos.x)
                                                .hypot(pos.y - v.last_tap_pos.y);
                                            if now_ms - v.last_tap_ms <= 360 && d <= 36.0 * scale {
                                                v.last_tap_ms = 0;
                                                self.toggle_viewer_zoom_at(pos);
                                            } else {
                                                v.last_tap_ms = now_ms;
                                                v.last_tap_pos = pos;
                                            }
                                        }
                                        Some(Hit::ViewerStage) => {
                                            self.activate_hit(Hit::ViewerStage, ctx);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        ctx.request_redraw();
                        return;
                    }
                    // HUD button release while media viewer is open.
                    let _ = self.touch.take();
                    let hit = hit_test(&self.hit_rects, pos);
                    if let Some(activated) = self.controls.release(hit) {
                        self.activate_hit(activated, ctx);
                    }
                    self.controls.move_pointer(None);
                    ctx.request_redraw();
                    return;
                }
                if self.minimap.touch_finger == Some(fid) {
                    if self.minimap.release() {
                        self.body_scroll.stop();
                        if let Some(target) = self.minimap.jump_target {
                            self.stick_to_bottom = target >= self.body_max_scroll - 1.0;
                        }
                    }
                    ctx.request_redraw();
                    return;
                }
                let ended = self.touch.take().filter(|t| t.finger_id == fid);
                if ended.as_ref().is_some_and(|t| t.long_press_fired || t.selection.is_some()) {
                    self.touch_fling.cancel();
                    #[cfg(target_os = "android")]
                    if ended.as_ref().is_some_and(|t| {
                        matches!(
                            t.selection,
                            Some(
                                TouchSelectionDrag::EditorLongPress { .. }
                                    | TouchSelectionDrag::EditorHandle { .. }
                            )
                        )
                    }) {
                        self.android_input_revision =
                            self.android_input_revision.wrapping_add(1).max(1);
                        self.android_text_menu_request = true;
                    }
                    self.selecting_messages = false;
                    self.controls.press(None);
                    self.controls.move_pointer(None);
                    #[cfg(target_arch = "wasm32")]
                    self.sync_web_ime_from_active();
                    ctx.request_redraw();
                    return;
                }
                let was_scrolling = ended.as_ref().is_some_and(|t| t.scrolling);
                if !was_scrolling {
                    self.touch_fling.cancel();
                    let now_ms = Utc::now().timestamp_millis();
                    let dx = pos.x - self.last_tap_pos.x;
                    let dy = pos.y - self.last_tap_pos.y;
                    if now_ms - self.last_tap_ms <= 420 && (dx * dx + dy * dy).sqrt() <= 24.0 * scale {
                        self.tap_count = (self.tap_count % 3) + 1;
                    } else {
                        self.tap_count = 1;
                    }
                    self.last_tap_ms = now_ms;
                    self.last_tap_pos = pos;
                    let taps = self.tap_count;

                    let hit = hit_test(&self.hit_rects, pos);
                    if let Some(activated) = self.controls.release(hit) {
                        match activated {
                            Hit::MessageBubble(ref msg_id) if !msg_id.starts_with("__outbox:") => {
                                self.reaction_picker_msg = None;
                                self.focus = Focus::None;
                                #[cfg(target_arch = "wasm32")]
                                {
                                    self.web_ime_focused = false;
                                    crate::platform::blur_web_ime();
                                }
                                #[cfg(target_os = "android")]
                                ctx.hide_keyboard();
                                if taps == 1
                                    && let Some(url) = self.renderer.hit_markdown_link(msg_id, pos)
                                {
                                    self.mobile_action_msg = None;
                                    self.touch_selection_active = false;
                                    self.renderer.clear_selection();
                                    open_url(&url);
                                } else if taps == 2
                                    && let Some(pt) =
                                        self.renderer.text_at(pos, 10.0 * scale, 16.0 * scale)
                                {
                                    self.renderer.select_word_at(&pt);
                                    self.touch_selection_active = true;
                                    self.mobile_action_msg = Some(msg_id.clone());
                                } else if taps >= 3
                                    && let Some(pt) =
                                        self.renderer.text_at(pos, 10.0 * scale, 16.0 * scale)
                                {
                                    self.renderer.select_message(&pt.key);
                                    self.touch_selection_active = true;
                                    self.mobile_action_msg = Some(msg_id.clone());
                                } else if self.mobile_action_msg.as_deref() == Some(msg_id.as_str())
                                    && !self.renderer.has_non_empty_selection()
                                {
                                    self.mobile_action_msg = None;
                                    self.touch_selection_active = false;
                                } else {
                                    self.renderer.clear_selection();
                                    self.touch_selection_active = false;
                                    self.mobile_action_msg = Some(msg_id.clone());
                                }
                                ctx.request_redraw();
                            }
                            other => {
                                let keep_mobile_ui = matches!(
                                    other,
                                    Hit::CopySelection
                                        | Hit::CopyMessage(_)
                                        | Hit::ReplyMessage(_)
                                        | Hit::EditMessage(_)
                                        | Hit::DeleteMessage(_)
                                        | Hit::OpenReactionPicker(_)
                                        | Hit::ToggleReaction { .. }
                                );
                                if !keep_mobile_ui {
                                    self.mobile_action_msg = None;
                                    self.touch_selection_active = false;
                                    self.renderer.clear_selection();
                                    self.reaction_picker_msg = None;
                                }
                                if matches!(
                                    other,
                                    Hit::Composer | Hit::ModalField(_) | Hit::ForumPostField(_)
                                ) {
                                    let chain = self.renderer.ui_regular;
                                    let mut has_sel = false;
                                    if let Some(ed) = editor_for_hit_in(
                                        &other,
                                        &mut self.modal,
                                        &mut self.forum_title,
                                        &mut self.forum_body,
                                        &mut self.composer,
                                    ) {
                                        ed.mouse_down(&mut self.renderer.text, chain, pos, taps, false);
                                        has_sel = !ed.selected().is_empty();
                                    }
                                    self.touch_selection_active = taps >= 2 && has_sel;
                                    #[cfg(target_os = "android")]
                                    if taps >= 2 && has_sel {
                                        self.android_input_revision =
                                            self.android_input_revision.wrapping_add(1).max(1);
                                        self.android_text_menu_request = true;
                                    }
                                }
                                self.activate_hit(other.clone(), ctx);
                                self.request_soft_keyboard(&other);
                            }
                        }
                    } else {
                        self.mobile_action_msg = None;
                        self.touch_selection_active = false;
                        self.renderer.clear_selection();
                        self.reaction_picker_msg = None;
                        self.focus = Focus::None;
                        #[cfg(target_arch = "wasm32")]
                        {
                            self.web_ime_focused = false;
                            crate::platform::blur_web_ime();
                        }
                        #[cfg(target_os = "android")]
                        ctx.hide_keyboard();
                        ctx.request_redraw();
                    }
                } else {
                    let ts = timestamp
                        .or_else(|| Some(std::time::Duration::from_secs_f64(now_secs())));
                    self.touch_fling
                        .release(fid as u64, was_scrolling, pos.y, ts, scale, web_time::Instant::now());
                    self.controls.press(None);
                    ctx.request_redraw();
                }
                self.controls.move_pointer(None);
            }
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                position,
                button: ButtonSource::Mouse(MouseButton::Middle),
                ..
            } => {
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                if self.autoscroll.take().is_some() {
                    ctx.request_redraw();
                    return;
                }
                if self.modal.is_none()
                    && contains(self.last_body_rect, self.cursor)
                    && self.body_max_scroll > 1.0
                {
                    self.body_scroll.stop();
                    self.minimap.cancel();
                    self.selecting_messages = false;
                    self.controls.press(None);
                    self.autoscroll = Some(Autoscroll {
                        anchor: self.cursor,
                        pointer: self.cursor,
                        pressed_at: Some(now_secs()),
                    });
                    ctx.request_redraw();
                }
            }
            WindowEvent::PointerButton {
                state: ElementState::Released,
                position,
                button: ButtonSource::Mouse(MouseButton::Middle),
                ..
            } => {
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                if let Some(auto) = &mut self.autoscroll
                    && auto
                        .pressed_at
                        .take()
                        .is_some_and(|t| now_secs() - t >= 0.22)
                {
                    self.autoscroll = None;
                    ctx.request_redraw();
                }
            }
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                button: ButtonSource::Mouse(MouseButton::Right),
                ..
            } => {
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                    && v.current().is_some_and(Attachment::is_image)
                {
                    v.right_loupe = true;
                    ctx.request_redraw();
                    return;
                }
                if self.autoscroll.take().is_some() || self.reaction_picker_msg.take().is_some() {
                    ctx.request_redraw();
                }
            }
            WindowEvent::PointerButton {
                state: ElementState::Released,
                button: ButtonSource::Mouse(MouseButton::Right),
                ..
            } => {
                if let Some(v) = &mut self.media_viewer
                    && v.right_loupe
                {
                    v.right_loupe = false;
                    ctx.request_redraw();
                }
            }
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                position,
                button: ButtonSource::Mouse(MouseButton::Left),
                ..
            } => {
                self.last_input_touch = false;
                #[cfg(target_arch = "wasm32")]
                {
                    self.web_ime_focused = false;
                    crate::platform::blur_web_ime();
                }
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                {
                    let hit = hit_test(&self.hit_rects, self.cursor);
                    if matches!(hit, Some(Hit::VideoSeek)) {
                        self.video_dragging_seek = true;
                        self.activate_hit(Hit::VideoSeek, ctx);
                        return;
                    }
                    if matches!(hit, Some(Hit::ViewerStage)) {
                        v.dragging = true;
                        v.drag_start = self.cursor;
                        v.drag_pan_start = v.pan;
                        v.drag_moved = false;
                    }
                    self.controls.press(hit);
                    ctx.request_redraw();
                    return;
                }
                if let Some(Modal::AvatarCrop {
                    dragging,
                    drag_last,
                    ..
                }) = &mut self.modal
                {
                    let hit = hit_test(&self.hit_rects, self.cursor);
                    if matches!(hit, Some(Hit::AvatarCropStage)) {
                        *dragging = true;
                        *drag_last = self.cursor;
                        self.controls.press(hit);
                        ctx.request_redraw();
                        return;
                    }
                }
                if self.autoscroll.take().is_some() {
                    self.controls.press(None);
                    ctx.request_redraw();
                    return;
                }
                if self.modal.is_none() && self.sidebar_open {
                    let scale = self.effective_scale(ctx);
                    let show_rail = !cfg!(any(target_arch = "wasm32", target_os = "android"));
                    let layout = Layout::compute(
                        self.viewport_rect(ctx),
                        scale,
                        show_rail,
                        self.sidebar_open,
                        68.0 * scale,
                    );
                    if layout.compact && !contains(layout.sidebar, self.cursor) {
                        self.sidebar_open = false;
                        self.controls.press(None);
                        ctx.request_redraw();
                        return;
                    }
                }
                if self.modal.is_none() {
                    let scale = self.effective_scale(ctx);
                    if let Some(g) = MinimapGeometry::compute(
                        self.last_body_rect,
                        self.scroll_y,
                        self.body_max_scroll,
                        scale,
                    ) && contains(g.track, self.cursor)
                    {
                        self.body_scroll.stop();
                        self.reaction_picker_msg = None;
                        self.mobile_action_msg = None;
                        self.touch_selection_active = false;
                        self.selecting_messages = false;
                        self.controls.press(None);
                        self.minimap.press(
                            g,
                            self.cursor,
                            self.last_body_rect.height,
                            self.body_max_scroll,
                            None,
                        );
                        if let Some(target) = self.minimap.jump_target {
                            self.stick_to_bottom = target >= self.body_max_scroll - 1.0;
                        }
                        ctx.request_redraw();
                        return;
                    }
                }
                self.mobile_action_msg = None;
                self.touch_selection_active = false;
                let hit = hit_test(&self.hit_rects, self.cursor);
                if !matches!(
                    hit,
                    Some(
                        Hit::OpenReactionPicker(_)
                            | Hit::ToggleReaction { .. }
                            | Hit::OpenEmojiPicker(_)
                            | Hit::OpenEmojiManager
                    )
                ) {
                    self.reaction_picker_msg = None;
                }
                if let Some(ref h) = hit
                    && matches!(h, Hit::Composer | Hit::ModalField(_) | Hit::ForumPostField(_))
                {
                    self.renderer.clear_selection();
                    self.selecting_messages = false;
                    self.focus = match h {
                        Hit::Composer => Focus::Composer,
                        Hit::ForumPostField(0) => {
                            self.forum_compose_open = true;
                            Focus::ForumTitle
                        }
                        Hit::ForumPostField(_) => {
                            self.forum_compose_open = true;
                            Focus::ForumBody
                        }
                        Hit::ModalField(idx) => {
                            set_modal_focused_field(&mut self.modal, *idx);
                            Focus::ModalField
                        }
                        _ => Focus::None,
                    };
                    let now_ms = Utc::now().timestamp_millis();
                    let scale = self.effective_scale(ctx);
                    let dx = self.cursor.x - self.last_click_pos.x;
                    let dy = self.cursor.y - self.last_click_pos.y;
                    if now_ms - self.last_click_ms <= 420 && (dx * dx + dy * dy).sqrt() <= 8.0 * scale {
                        self.click_count = (self.click_count % 3) + 1;
                    } else {
                        self.click_count = 1;
                    }
                    self.last_click_ms = now_ms;
                    self.last_click_pos = self.cursor;
                    let clicks = self.click_count;
                    let shift = self.modifiers.shift_key();
                    let pos = self.cursor;
                    let chain = self.renderer.ui_regular;
                    if let Some(ed) = editor_for_hit_in(
                        h,
                        &mut self.modal,
                        &mut self.forum_title,
                        &mut self.forum_body,
                        &mut self.composer,
                    ) {
                        ed.mouse_down(&mut self.renderer.text, chain, pos, clicks, shift);
                    }
                    self.dragging_editor = hit;
                    self.controls.press(None);
                    ctx.request_redraw();
                    return;
                }
                let is_body_text = self.modal.is_none()
                    && matches!(hit, None | Some(Hit::MessageBubble(_)));
                if is_body_text {
                    let scale = self.effective_scale(ctx);
                    if contains(self.last_body_rect, self.cursor)
                        && let Some(pt) = self.renderer.text_at(self.cursor, 8.0 * scale, 14.0 * scale)
                    {
                        let now_ms = Utc::now().timestamp_millis();
                        let dx = self.cursor.x - self.last_click_pos.x;
                        let dy = self.cursor.y - self.last_click_pos.y;
                        if now_ms - self.last_click_ms <= 420
                            && (dx * dx + dy * dy).sqrt() <= 8.0 * scale
                        {
                            self.click_count = (self.click_count % 3) + 1;
                        } else {
                            self.click_count = 1;
                        }
                        self.last_click_ms = now_ms;
                        self.last_click_pos = self.cursor;
                        let clicks = self.click_count;
                        let shift = self.modifiers.shift_key();
                        if clicks == 2 {
                            self.renderer.select_word_at(&pt);
                        } else if clicks >= 3 {
                            self.renderer.select_message(&pt.key);
                        } else if shift && self.renderer.selection.is_some() {
                            self.renderer.extend_selection(pt);
                        } else {
                            self.renderer.begin_selection(pt);
                        }
                        self.selecting_messages = true;
                        self.focus = Focus::None;
                        self.dragging_editor = None;
                        self.controls.press(None);
                        ctx.request_redraw();
                        return;
                    }
                }
                let keep_composer_focus = matches!(
                    hit,
                    Some(
                        Hit::InsertMention(_)
                            | Hit::InsertEmojiShortcode(_)
                            | Hit::InsertUnicodeEmoji(_)
                    )
                );
                self.selecting_messages = false;
                if !keep_composer_focus {
                    self.focus = Focus::None;
                }
                self.dragging_editor = None;
                self.controls.press(hit);
                self.update_cursor_icon(ctx);
                ctx.request_redraw();
            }
            WindowEvent::PointerButton {
                state: ElementState::Released,
                position,
                button: ButtonSource::Mouse(MouseButton::Left),
                ..
            } => {
                self.cursor = Vec2::new(position.x as f32, position.y as f32);
                if let Some(v) = &mut self.media_viewer
                    && !v.web_video_active
                {
                    v.dragging = false;
                    if self.video_dragging_seek {
                        self.video_dragging_seek = false;
                        self.controls.press(None);
                        ctx.request_redraw();
                        return;
                    }
                    let hit = hit_test(&self.hit_rects, self.cursor);
                    if let Some(activated) = self.controls.release(hit) {
                        self.activate_hit(activated, ctx);
                    } else {
                        ctx.request_redraw();
                    }
                    return;
                }
                if let Some(Modal::AvatarCrop { dragging, .. }) = &mut self.modal
                    && *dragging
                {
                    *dragging = false;
                    self.controls.press(None);
                    ctx.request_redraw();
                    return;
                }
                if self.minimap.drag.is_some() && self.minimap.touch_finger.is_none() {
                    let _ = self.minimap.release();
                    ctx.request_redraw();
                    return;
                }
                if self.dragging_editor.take().is_some() {
                    ctx.request_redraw();
                    return;
                }
                if self.selecting_messages {
                    self.selecting_messages = false;
                    if !self.renderer.has_non_empty_selection()
                        && let Some(url) = self.renderer.hit_any_markdown_link(self.cursor)
                    {
                        open_url(&url);
                    }
                    ctx.request_redraw();
                    return;
                }
                let hit = hit_test(&self.hit_rects, self.cursor);
                if let Some(activated) = self.controls.release(hit) {
                    self.activate_hit(activated, ctx);
                } else {
                    ctx.request_redraw();
                }
                self.update_cursor_icon(ctx);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.autoscroll = None;
                self.minimap.jump_target = None;
                self.touch_fling.cancel();
                let scale = self.effective_scale(ctx);
                let (scroll_dx, scroll_dy, precise) = self.wheel_decoder.decode(
                    &delta,
                    scale,
                    ctx.scale_factor() as f32,
                    web_time::Instant::now(),
                );
                let (dx, dy) = (-scroll_dx, -scroll_dy);
                if self.media_viewer.as_ref().is_some_and(|v| !v.web_video_active) {
                    if dy.abs() > 0.0 {
                        let steps = (dy / (80.0 * scale)).clamp(-2.0, 2.0);
                        let factor = 1.25f32.powf(steps);
                        self.zoom_viewer_at(factor, self.cursor);
                        ctx.request_redraw();
                    }
                    return;
                }
                if let Some(Modal::AvatarCrop {
                    img_w,
                    img_h,
                    center_x,
                    center_y,
                    zoom,
                    ..
                }) = &mut self.modal
                {
                    if dy.abs() > 0.0 {
                        let steps = (dy / (80.0 * scale)).clamp(-2.0, 2.0);
                        let factor = 1.18f32.powf(steps);
                        *zoom = (*zoom * factor).clamp(1.0, 5.0);
                        let (_, _, u_span, v_span) =
                            avatar_crop_uv(*img_w, *img_h, *center_x, *center_y, *zoom);
                        *center_x = center_x.clamp(u_span * 0.5, 1.0 - u_span * 0.5);
                        *center_y = center_y.clamp(v_span * 0.5, 1.0 - v_span * 0.5);
                        ctx.request_redraw();
                    }
                    return;
                }
                if let Some(Modal::EmojiManager {
                    tab: 0,
                    scroll_y,
                    max_scroll,
                    ..
                }) = &mut self.modal
                {
                    if dy.abs() > 0.0 && *max_scroll > 0.0 {
                        *scroll_y = (*scroll_y - dy).clamp(0.0, *max_scroll);
                        ctx.request_redraw();
                    }
                    return;
                }
                if let Some(hit) = hit_test(&self.hit_rects, self.cursor)
                    && matches!(hit, Hit::Composer | Hit::ModalField(_) | Hit::ForumPostField(_))
                {
                    let chain = self.renderer.ui_regular;
                    let scrolled = editor_for_hit_in(
                        &hit,
                        &mut self.modal,
                        &mut self.forum_title,
                        &mut self.forum_body,
                        &mut self.composer,
                    )
                    .is_some_and(|ed| {
                        let horiz = ed.single_line || dx.abs() > dy.abs();
                        let amount = if horiz { -if dx != 0.0 { dx } else { dy } } else { -dy };
                        ed.wheel(&mut self.renderer.text, chain, amount, horiz)
                    });
                    if scrolled {
                        ctx.request_redraw();
                        return;
                    }
                }
                let show_rail = !cfg!(any(target_arch = "wasm32", target_os = "android"));
                let layout = Layout::compute(
                    self.viewport_rect(ctx),
                    scale,
                    show_rail,
                    self.sidebar_open,
                    68.0 * scale,
                );
                if (self.modifiers.control_key() || self.modifiers.meta_key()) && dy.abs() > 0.0 {
                    self.body_scroll.stop();
                    self.sidebar_motion.stop();
                    let steps = (dy / (64.0 * scale)).clamp(-2.0, 2.0);
                    let factor = 1.08f32.powf(steps);
                    if contains(layout.body, self.cursor) {
                        let next = (self.store.clamped_chat_text_scale() * factor).clamp(0.65, 2.2);
                        self.store.chat_text_scale = (next * 100.0).round() / 100.0;
                        self.store.save();
                        self.set_toast(format!(
                            "Chat text {}%",
                            (self.store.chat_text_scale * 100.0).round() as i32
                        ));
                    } else {
                        let next = (self.store.clamped_ui_scale() * factor).clamp(0.65, 2.0);
                        self.store.ui_scale = (next * 100.0).round() / 100.0;
                        self.store.save();
                        self.set_toast(format!(
                            "UI scale {}%",
                            (self.store.ui_scale * 100.0).round() as i32
                        ));
                    }
                    ctx.request_redraw();
                    return;
                }
                if contains(layout.sidebar, self.cursor) {
                    self.sidebar_scroll = self.sidebar_motion.scroll(
                        self.sidebar_scroll,
                        self.sidebar_max_scroll,
                        -dy,
                        precise,
                    );
                } else if contains(layout.body, self.cursor) {
                    if dy > 0.0 {
                        self.stick_to_bottom = false;
                    }
                    let prev = self.scroll_y;
                    self.scroll_y = self.body_scroll.scroll(
                        self.scroll_y,
                        self.body_max_scroll,
                        -dy,
                        precise,
                    );
                    if self.scroll_y > prev && self.scroll_y >= self.body_max_scroll - 1.0 {
                        self.stick_to_bottom = true;
                    }
                }
                ctx.request_redraw();
            }
            WindowEvent::Ime(ime) => {
                #[cfg(target_arch = "wasm32")]
                if self.web_ime_focused {
                    return;
                }
                let in_composer = self.modal.is_none() && self.focus == Focus::Composer;
                if let Some(ed) = self.active_input_mut() {
                    match ime {
                        Ime::Preedit(text, cursor) => {
                            ed.preedit(text.clone(), *cursor);
                            ctx.request_redraw();
                        }
                        Ime::Commit(text) => {
                            if ed.replace(text) && in_composer {
                                self.maybe_send_typing();
                            }
                            ctx.request_redraw();
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                let shift = self.modifiers.shift_key();
                let ctrl = self.modifiers.control_key() || self.modifiers.meta_key();

                if event.logical_key == Key::Named(NamedKey::Escape) {
                    if self.media_viewer.is_some() {
                        self.close_media_viewer();
                        ctx.request_redraw();
                    } else if self.pinned_drawer_open {
                        self.pinned_drawer_open = false;
                        ctx.request_redraw();
                    } else if self.autoscroll.take().is_some() {
                        ctx.request_redraw();
                    } else if self.reaction_picker_msg.take().is_some() {
                        ctx.request_redraw();
                    } else if self.mobile_action_msg.take().is_some() {
                        self.touch_selection_active = false;
                        self.renderer.clear_selection();
                        ctx.request_redraw();
                    } else if self.sidebar_open {
                        self.sidebar_open = false;
                        ctx.request_redraw();
                    } else if self.dismiss_modal() {
                        ctx.request_redraw();
                    } else if self.renderer.has_non_empty_selection() {
                        self.renderer.clear_selection();
                        ctx.request_redraw();
                    } else if self.forum_compose_open {
                        self.forum_compose_open = false;
                        self.forum_thumbnail = None;
                        self.forum_error = None;
                        self.focus = Focus::None;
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
                if self.media_viewer.as_ref().is_some_and(|v| !v.web_video_active) {
                    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                    if let Some(player) = &mut self.video_player {
                        match &event.logical_key {
                            Key::Character(c) if c == " " || c.eq_ignore_ascii_case("k") => {
                                player.toggle_pause()
                            }
                            Key::Character(c) if c.eq_ignore_ascii_case("m") => player.toggle_mute(),
                            Key::Character(c) if c.eq_ignore_ascii_case("j") => player.seek_by(-10.0),
                            Key::Character(c) if c.eq_ignore_ascii_case("l") => player.seek_by(10.0),
                            Key::Named(NamedKey::ArrowLeft) if shift => self.step_media_viewer(-1),
                            Key::Named(NamedKey::ArrowRight) if shift => self.step_media_viewer(1),
                            Key::Named(NamedKey::ArrowLeft) => player.seek_by(-5.0),
                            Key::Named(NamedKey::ArrowRight) => player.seek_by(5.0),
                            Key::Named(NamedKey::ArrowUp) => player.adjust_volume(0.1),
                            Key::Named(NamedKey::ArrowDown) => player.adjust_volume(-0.1),
                            Key::Character(c) if c.len() == 1 && c.as_bytes()[0].is_ascii_digit() => {
                                let d = (c.as_bytes()[0] - b'0') as f32;
                                let dur = player.duration_secs();
                                if dur > 0.0 {
                                    player.seek((d / 10.0) * dur);
                                }
                            }
                            _ => {}
                        }
                        ctx.request_redraw();
                        return;
                    }
                    match &event.logical_key {
                        Key::Named(NamedKey::ArrowLeft) => self.step_media_viewer(-1),
                        Key::Named(NamedKey::ArrowRight) => self.step_media_viewer(1),
                        Key::Character(c) if c == "+" || c == "=" => {
                            self.activate_hit(Hit::ViewerZoomIn, ctx);
                            return;
                        }
                        Key::Character(c) if c == "-" || c == "_" => {
                            self.activate_hit(Hit::ViewerZoomOut, ctx);
                            return;
                        }
                        Key::Character(c) if c == "0" => {
                            self.activate_hit(Hit::ViewerZoomReset, ctx);
                            return;
                        }
                        Key::Character(c) if c.eq_ignore_ascii_case("r") => {
                            self.activate_hit(Hit::ViewerRotate, ctx);
                            return;
                        }
                        Key::Character(c) if c.eq_ignore_ascii_case("m") => {
                            self.activate_hit(Hit::ViewerToggleLoupe, ctx);
                            return;
                        }
                        _ => {}
                    }
                    ctx.request_redraw();
                    return;
                }
                #[cfg(target_arch = "wasm32")]
                if self.web_ime_focused {
                    return;
                }

                if event.logical_key == Key::Named(NamedKey::Tab) {
                    if let Some(modal) = &mut self.modal {
                        let cycled = match modal {
                            Modal::Settings {
                                tab: 1,
                                focused_field,
                                ..
                            } => {
                                *focused_field = if shift {
                                    match *focused_field {
                                        1 => 5,
                                        2 => 1,
                                        3 => 2,
                                        4 => 3,
                                        _ => 4,
                                    }
                                } else {
                                    match *focused_field {
                                        1 => 2,
                                        2 => 3,
                                        3 => 4,
                                        4 => 5,
                                        _ => 1,
                                    }
                                };
                                true
                            }
                            Modal::ConnectInvite(JoinStep::EnterInvite {
                                mode: 1,
                                focused_field,
                                ..
                            }) => {
                                *focused_field = if shift {
                                    match *focused_field {
                                        1 => 3,
                                        2 => 1,
                                        _ => 2,
                                    }
                                } else {
                                    match *focused_field {
                                        1 => 2,
                                        2 => 3,
                                        _ => 1,
                                    }
                                };
                                true
                            }
                            Modal::ConnectInvite(JoinStep::ChooseHandle {
                                focused_field, ..
                            }) => {
                                *focused_field = if *focused_field == 0 { 1 } else { 0 };
                                true
                            }
                            Modal::SetPassphrase {
                                has_existing: true,
                                focused_field,
                                ..
                            } => {
                                *focused_field = if *focused_field == 0 { 1 } else { 0 };
                                true
                            }
                            _ => false,
                        };
                        if cycled {
                            self.focus = Focus::ModalField;
                            ctx.request_redraw();
                            return;
                        }
                    }
                    if self.modal.is_none() && self.forum_compose_open {
                        self.focus = if self.focus == Focus::ForumTitle {
                            Focus::ForumBody
                        } else {
                            Focus::ForumTitle
                        };
                        ctx.request_redraw();
                        return;
                    }
                    if let Some((_, query)) = self.composer_emoji_prefix()
                        && let Some(first) = self.composer_emoji_matches(&query).into_iter().next()
                    {
                        let hit = match first {
                            EmojiMatch::Custom { name, .. } => Hit::InsertEmojiShortcode(name),
                            EmojiMatch::Standard { glyph, .. } => {
                                Hit::InsertUnicodeEmoji(glyph.into())
                            }
                        };
                        self.activate_hit(hit, ctx);
                        ctx.request_redraw();
                        return;
                    }
                    if let Some((_, query)) = self.composer_mention_prefix()
                        && let Some(first) = self.composer_mention_matches(&query).into_iter().next()
                    {
                        self.activate_hit(Hit::InsertMention(first.handle), ctx);
                        ctx.request_redraw();
                        return;
                    }
                    return;
                }

                #[cfg(not(target_arch = "wasm32"))]
                if self.modifiers.alt_key()
                    && !ctrl
                    && (matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("t"))
                        || matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyT)))
                {
                    self.activate_hit(Hit::ToggleTranslate, ctx);
                    return;
                }

                if ctrl {
                    let is_key = |ch: &str, code: KeyCode| {
                        matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case(ch))
                            || matches!(event.physical_key, PhysicalKey::Code(k) if k == code)
                    };
                    if is_key("c", KeyCode::KeyC) {
                        if let Some(ed) = self.active_input_mut() {
                            let sel = ed.selected();
                            if !sel.is_empty() {
                                copy_to_clipboard(sel);
                                return;
                            }
                        }
                        if let Some(txt) = self.renderer.selected_text() {
                            copy_to_clipboard(&txt);
                            self.set_toast("Copied selection".into());
                            ctx.request_redraw();
                        }
                        return;
                    }
                    if is_key("x", KeyCode::KeyX) {
                        if let Some(ed) = self.active_input_mut() {
                            if let Some(cut) = ed.cut() {
                                copy_to_clipboard(&cut);
                                ctx.request_redraw();
                            }
                        }
                        return;
                    }
                    if is_key("=", KeyCode::Equal) || is_key("+", KeyCode::NumpadAdd) {
                        if shift {
                            self.adjust_chat_text_scale(1);
                        } else {
                            self.adjust_ui_scale(1);
                        }
                        ctx.request_redraw();
                        return;
                    }
                    if is_key("-", KeyCode::Minus) || is_key("_", KeyCode::NumpadSubtract) {
                        if shift {
                            self.adjust_chat_text_scale(-1);
                        } else {
                            self.adjust_ui_scale(-1);
                        }
                        ctx.request_redraw();
                        return;
                    }
                    if is_key("0", KeyCode::Digit0) || is_key("0", KeyCode::Numpad0) {
                        self.reset_scales();
                        ctx.request_redraw();
                        return;
                    }
                    if is_key("v", KeyCode::KeyV) {
                        #[cfg(target_arch = "wasm32")]
                        {
                            crate::platform::request_web_paste();
                            return;
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let target = if matches!(self.modal, Some(Modal::Feedback { .. })) {
                                Some(UploadTarget::Feedback)
                            } else if matches!(self.modal, Some(Modal::Settings { tab: 0, .. })) {
                                Some(UploadTarget::Avatar)
                            } else if matches!(self.modal, Some(Modal::EmojiManager { .. })) {
                                Some(UploadTarget::CustomEmoji)
                            } else if self.modal.is_none()
                                && self.forum_compose_open
                                && self.active_thread_id.is_none()
                            {
                                Some(UploadTarget::ForumThumbnail)
                            } else if self.modal.is_none() && self.active_stream_key().is_some() {
                                Some(UploadTarget::Composer)
                            } else {
                                None
                            };
                            if let Some(target) = target {
                                if let Some(png_bytes) = read_clipboard_png() {
                                    if target == UploadTarget::CustomEmoji {
                                        self.load_emoji_candidate(ctx, "paste.png", png_bytes);
                                        ctx.request_redraw();
                                        return;
                                    }
                                    if target == UploadTarget::Avatar {
                                        self.open_avatar_crop(ctx, png_bytes);
                                        ctx.request_redraw();
                                        return;
                                    }
                                    if let Some(profile) = self.store.active_profile().cloned() {
                                        self.upload_target = target;
                                        if target == UploadTarget::Composer {
                                            self.focus = Focus::Composer;
                                        }
                                        self.net.send(NetCommand::UploadAttachment {
                                            server_url: profile.url,
                                            token: profile.access_token,
                                            filename: "paste.png".into(),
                                            mime: "image/png".into(),
                                            bytes: png_bytes,
                                        });
                                        self.set_toast(match target {
                                            UploadTarget::Avatar => "Uploading pasted avatar...".into(),
                                            UploadTarget::ForumThumbnail => {
                                                "Uploading pasted thumbnail...".into()
                                            }
                                            _ => "Uploading pasted image...".into(),
                                        });
                                        ctx.request_redraw();
                                        return;
                                    }
                                }
                            }
                            if let Some(clip_text) = read_from_clipboard() {
                                let in_composer =
                                    self.modal.is_none() && self.focus == Focus::Composer;
                                if let Some(ed) = self.active_input_mut() {
                                    if ed.replace(&clip_text) && in_composer {
                                        self.maybe_send_typing();
                                    }
                                    ctx.request_redraw();
                                }
                            }
                            return;
                        }
                    }
                    let shortcut_key = if is_key("a", KeyCode::KeyA) {
                        Some("a")
                    } else if is_key("z", KeyCode::KeyZ) {
                        Some("z")
                    } else if is_key("y", KeyCode::KeyY) {
                        Some("y")
                    } else {
                        None
                    };
                    if let Some(k) = shortcut_key {
                        let has_stream = self.active_stream_key().is_some();
                        let is_forum = self
                            .active_channel()
                            .is_some_and(|c| c.kind == ChannelKind::Forum);
                        let chain = self.renderer.ui_regular;
                        if let Some(ed) = active_input_in(
                            self.focus,
                            &mut self.modal,
                            self.forum_compose_open,
                            self.active_thread_id.is_none(),
                            is_forum,
                            &mut self.forum_title,
                            &mut self.forum_body,
                            has_stream,
                            &mut self.composer,
                        ) {
                            ed.key(&mut self.renderer.text, chain, k, true, shift);
                        }
                        ctx.request_redraw();
                        return;
                    }
                }

                if event.logical_key == Key::Named(NamedKey::Enter) {
                    self.handle_enter_key(shift, ctx);
                    ctx.request_redraw();
                    return;
                }

                let editor_key = match &event.logical_key {
                    Key::Named(NamedKey::Backspace) => Some("Backspace"),
                    Key::Named(NamedKey::Delete) => Some("Delete"),
                    Key::Named(NamedKey::ArrowLeft) => Some("ArrowLeft"),
                    Key::Named(NamedKey::ArrowRight) => Some("ArrowRight"),
                    Key::Named(NamedKey::ArrowUp) => Some("ArrowUp"),
                    Key::Named(NamedKey::ArrowDown) => Some("ArrowDown"),
                    Key::Named(NamedKey::Home) => Some("Home"),
                    Key::Named(NamedKey::End) => Some("End"),
                    Key::Named(NamedKey::PageUp) => Some("PageUp"),
                    Key::Named(NamedKey::PageDown) => Some("PageDown"),
                    _ => None,
                };
                if let Some(k) = editor_key {
                    let in_composer = self.modal.is_none() && self.focus == Focus::Composer;
                    let has_stream = self.active_stream_key().is_some();
                    let is_forum = self
                        .active_channel()
                        .is_some_and(|c| c.kind == ChannelKind::Forum);
                    let chain = self.renderer.ui_regular;
                    let edited = active_input_in(
                        self.focus,
                        &mut self.modal,
                        self.forum_compose_open,
                        self.active_thread_id.is_none(),
                        is_forum,
                        &mut self.forum_title,
                        &mut self.forum_body,
                        has_stream,
                        &mut self.composer,
                    )
                    .is_some_and(|ed| ed.key(&mut self.renderer.text, chain, k, ctrl, shift));
                    if edited && in_composer {
                        self.maybe_send_typing();
                    }
                    ctx.request_redraw();
                } else if !ctrl {
                    if let Some(txt) = &event.text {
                        if !txt.is_empty() && !txt.chars().all(char::is_control) {
                            let in_composer =
                                self.modal.is_none() && self.focus == Focus::Composer;
                            if let Some(ed) = self.active_input_mut() {
                                if ed.replace(txt) && in_composer {
                                    self.maybe_send_typing();
                                }
                                ctx.request_redraw();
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
        self.renderer.clear_scenes();
        #[cfg(target_arch = "wasm32")]
        let app_focused = ctx.focused || self.web_ime_focused;
        #[cfg(not(target_arch = "wasm32"))]
        let app_focused = ctx.focused;

        let now = Utc::now().timestamp();
        self.typing_until.retain(|_, exp| *exp > now);

        let scale = self.effective_scale(ctx);
        let show_rail = !cfg!(any(target_arch = "wasm32", target_os = "android"));
        let viewport = self.viewport_rect(ctx);
        let pending_has_img = self
            .pending_attachments
            .iter()
            .any(|a| a.is_image() && self.renderer.image_size(&a.id).is_some());
        let pending_h = if self.pending_attachments.is_empty() {
            0.0
        } else if pending_has_img {
            54.0 * scale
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
        let chat_scale = self.store.clamped_chat_text_scale();
        let composer_h = if has_stream {
            let probe = Layout::compute(viewport, scale, show_rail, self.sidebar_open, 60.0 * scale);
            let field_w = (probe.composer.width - 170.0 * scale).max(60.0);
            let field_h = self.composer.height(
                &mut self.renderer,
                field_w,
                13.5 * scale * chat_scale,
                38.0 * scale,
                130.0 * scale,
            );
            field_h + 22.0 * scale + pending_h + banner_h + typing_h
        } else {
            0.0
        };
        let layout = Layout::compute(
            viewport,
            scale,
            show_rail,
            self.sidebar_open,
            composer_h,
        );
        let s = layout.scale;

        let mut layer = Layer::default();

        // 1. Server rail (native multi-server)
        if layout.rail.width > 0.0 {
            layer.rect(layout.rail, color(0x0b0e14), layout.screen);
            let mut y = layout.rail.y + 12.0 * s;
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
                self.renderer.centered_label(
                    &mut layer,
                    &glyph,
                    rect,
                    16.0 * s,
                    color(0xf0f5fc),
                    true,
                    true,
                    layout.rail,
                );
                self.hit_rects.push((Hit::ServerTab(idx), rect));
                y += 46.0 * s;
            }
            let add_rect = Rect::new(layout.rail.x + 8.0 * s, y, 38.0 * s, 38.0 * s);
            self.paint_icon_button(
                &mut layer,
                Hit::AddServer,
                add_rect,
                Icon::Plus,
                18.0 * s,
                true,
                false,
                false,
                false,
                layout.rail,
            );
            layer.rect(
                Rect::new(
                    layout.rail.x + layout.rail.width - 1.0,
                    layout.rail.y,
                    1.0,
                    layout.rail.height,
                ),
                color(0x1f2735),
                layout.screen,
            );
        }

        // 2. Main pane background + header
        layer.rect(
            Rect::new(layout.header.x, layout.screen.y, layout.header.width, layout.screen.height),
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

        let mut hx = layout.header.x + if layout.compact { 10.0 * s } else { 14.0 * s };
        if layout.compact {
            let toggle = Rect::new(hx, layout.header.y + 8.0 * s, 32.0 * s, 32.0 * s);
            self.paint_icon_button(
                &mut layer,
                Hit::SidebarToggle,
                toggle,
                Icon::Menu,
                18.0 * s,
                true,
                false,
                false,
                false,
                layout.header,
            );
            hx += 36.0 * s;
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
            let back = Rect::new(hx, layout.header.y + 9.0 * s, 30.0 * s, 30.0 * s);
            self.paint_icon_button(
                &mut layer,
                Hit::BackToForum,
                back,
                Icon::Back,
                16.0 * s,
                true,
                false,
                false,
                false,
                layout.header,
            );
            hx += 34.0 * s;
        }

        if let Some(ch) = &active_ch
            && (!layout.compact || active_th.is_none())
        {
            let ch_icon = match ch.kind {
                ChannelKind::Forum => Icon::Forum,
                ChannelKind::Voice => Icon::Speaker,
                ChannelKind::Text => Icon::Hash,
            };
            let isz = 17.0 * s;
            layer.icon(
                ch_icon,
                0x8a9ab0,
                Rect::new(hx, layout.header.y + (layout.header.height - isz) * 0.5, isz, isz),
                layout.header,
            );
            hx += isz + 7.0 * s;
        }

        let header_title = match (&active_ch, &active_th) {
            (Some(_), Some(th)) if layout.compact => th.title.clone(),
            (Some(ch), Some(th)) => format!("{}  /  {}", ch.name, th.title),
            (Some(ch), None) => ch.name.clone(),
            _ => self.server_name.clone(),
        };
        let fb_d = 30.0 * s;
        let web_dl_w = if cfg!(target_arch = "wasm32") {
            if layout.compact { 38.0 * s } else { 108.0 * s }
        } else {
            0.0
        };
        let mut header_rx = layout.header.x + layout.header.width - fb_d - web_dl_w - 22.0 * s;
        self.hovered_status_tooltip = None;
        let conn_dot_info = |conn: &ConnState, rtt: Option<u32>| -> (u32, String) {
            match conn {
                ConnState::Live => (
                    0x3cc47c,
                    match rtt {
                        Some(ms) => format!("Connected · {ms} ms"),
                        None => "Connected".into(),
                    },
                ),
                ConnState::Connecting => (0xe5a93b, "Connecting...".into()),
                ConnState::Reconnecting { attempt, wait_secs } => (
                    0xe5a93b,
                    format!("Reconnecting in {wait_secs}s (attempt {attempt}) · Click to retry"),
                ),
                ConnState::Offline(reason) => (
                    0xe55b67,
                    if reason.trim().is_empty() {
                        "Offline · Click to retry".into()
                    } else {
                        format!("Offline: {reason} · Click to retry")
                    },
                ),
            }
        };
        if layout.sidebar.width <= 0.0 && (self.store.active_profile().is_some() || self.connected) {
            let (dot_col, tip) = conn_dot_info(&self.conn_state, self.ping_rtt_ms);
            let dot_d = 9.0 * s;
            let hit_sz = 22.0 * s;
            header_rx -= hit_sz;
            let hit_r = Rect::new(
                header_rx,
                layout.header.y + (layout.header.height - hit_sz) * 0.5,
                hit_sz,
                hit_sz,
            );
            layer.rounded(
                Rect::new(
                    hit_r.x + (hit_r.width - dot_d) * 0.5,
                    hit_r.y + (hit_r.height - dot_d) * 0.5,
                    dot_d,
                    dot_d,
                ),
                [dot_d * 0.5; 4],
                color(dot_col),
                layout.header,
            );
            let clipped = intersect(hit_r, layout.header);
            if self.controls.is_hovered(&Hit::ConnStatus) {
                self.hovered_status_tooltip = Some((clipped, tip));
            }
            self.hit_rects.push((Hit::ConnStatus, clipped));
            header_rx -= 6.0 * s;
        }
        if layout.sidebar.width <= 0.0 {
            match self.updater.state().clone() {
                UpdateState::Idle => {}
                UpdateState::Available(info) => {
                    let upd_label = if cfg!(target_arch = "wasm32") {
                        "Refresh".to_owned()
                    } else {
                        format!("v{}", info.version)
                    };
                    let pill_h = 22.0 * s;
                    let pill_w = self.renderer.measure_text(&upd_label, 11.0 * s, true).x + 16.0 * s;
                    header_rx -= pill_w;
                    let ur = Rect::new(
                        header_rx,
                        layout.header.y + (layout.header.height - pill_h) * 0.5,
                        pill_w,
                        pill_h,
                    );
                    let hit = Hit::TriggerUpdate;
                    let hov = self.controls.is_hovered(&hit);
                    layer.rounded(
                        ur,
                        [11.0 * s; 4],
                        color(if hov { 0x57eb95 } else { 0x35b86e }),
                        layout.header,
                    );
                    layer.rounded(
                        Rect::new(ur.x + 1.0, ur.y + 1.0, ur.width - 2.0, ur.height - 2.0),
                        [10.0 * s; 4],
                        color(if hov { 0x1d4f34 } else { 0x143b27 }),
                        layout.header,
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        &upd_label,
                        ur,
                        11.0 * s,
                        color(0xc8ffe0),
                        true,
                        true,
                        intersect(ur, layout.header),
                    );
                    self.hit_rects.push((hit, intersect(ur, layout.header)));
                    header_rx -= 6.0 * s;
                }
                UpdateState::Downloading { pct, .. } => {
                    let upd_label = format!("{pct}%");
                    let pill_h = 22.0 * s;
                    let pill_w = self.renderer.measure_text(&upd_label, 11.0 * s, true).x + 16.0 * s;
                    header_rx -= pill_w;
                    let ur = Rect::new(
                        header_rx,
                        layout.header.y + (layout.header.height - pill_h) * 0.5,
                        pill_w,
                        pill_h,
                    );
                    layer.rounded(ur, [11.0 * s; 4], color(0x3b8ec2), layout.header);
                    layer.rounded(
                        Rect::new(ur.x + 1.0, ur.y + 1.0, ur.width - 2.0, ur.height - 2.0),
                        [10.0 * s; 4],
                        color(0x16364d),
                        layout.header,
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        &upd_label,
                        ur,
                        11.0 * s,
                        color(0xd8f3ff),
                        true,
                        true,
                        intersect(ur, layout.header),
                    );
                    header_rx -= 6.0 * s;
                }
            }
        }
        if let Some(stream_key) = self.active_stream_key() {
            let pin_count = self
                .pinned_messages
                .get(&stream_key)
                .map_or(0, Vec::len);
            let pin_label = if pin_count > 0 {
                format!("{pin_count}")
            } else {
                String::new()
            };
            let btn_h = 26.0 * s;
            let btn_w = if pin_count > 0 {
                26.0 * s + self.renderer.measure_text(&pin_label, 11.0 * s, true).x + 6.0 * s
            } else {
                28.0 * s
            };
            header_rx -= btn_w;
            let pr = Rect::new(
                header_rx,
                layout.header.y + (layout.header.height - btn_h) * 0.5,
                btn_w,
                btn_h,
            );
            let hit = Hit::TogglePinnedDrawer;
            let hov = self.controls.is_hovered(&hit);
            let active = self.pinned_drawer_open;
            layer.rounded(
                pr,
                [7.0 * s; 4],
                color(if active { 0x3b8ec2 } else if hov { 0x324661 } else { 0x263345 }),
                layout.header,
            );
            layer.rounded(
                Rect::new(pr.x + 1.0, pr.y + 1.0, pr.width - 2.0, pr.height - 2.0),
                [6.0 * s; 4],
                color(if active { 0x1b4563 } else if hov { 0x212f42 } else { 0x161f2c }),
                layout.header,
            );
            let isz = 14.0 * s;
            let ix = if pin_count > 0 {
                pr.x + 6.0 * s
            } else {
                pr.x + (pr.width - isz) * 0.5
            };
            layer.icon(
                Icon::Pin,
                if active || pin_count > 0 { 0x7fd8ff } else { 0x9bb0c9 },
                Rect::new(ix, pr.y + (pr.height - isz) * 0.5, isz, isz),
                layout.header,
            );
            if pin_count > 0 {
                self.renderer.centered_label(
                    &mut layer,
                    &pin_label,
                    Rect::new(ix + isz + 4.0 * s, pr.y, pr.width - isz - 12.0 * s, pr.height),
                    11.0 * s,
                    color(0xd8f3ff),
                    true,
                    false,
                    intersect(pr, layout.header),
                );
            }
            self.hit_rects.push((hit, intersect(pr, layout.header)));
            header_rx -= 6.0 * s;
        }
        if let Some(th) = &active_th {
            let is_pinned_th = self.pinned_thread_ids.iter().any(|id| id == &th.id);
            let label = if is_pinned_th { "Pinned" } else { "Pin Post" };
            let btn_h = 26.0 * s;
            let btn_w = if layout.compact {
                28.0 * s
            } else {
                self.renderer.measure_text(label, 11.0 * s, true).x + 28.0 * s
            };
            header_rx -= btn_w;
            let tr = Rect::new(
                header_rx,
                layout.header.y + (layout.header.height - btn_h) * 0.5,
                btn_w,
                btn_h,
            );
            let hit = Hit::TogglePinThread(th.id.clone());
            let hov = self.controls.is_hovered(&hit);
            layer.rounded(
                tr,
                [7.0 * s; 4],
                color(if is_pinned_th { 0x3b8ec2 } else if hov { 0x324661 } else { 0x263345 }),
                layout.header,
            );
            layer.rounded(
                Rect::new(tr.x + 1.0, tr.y + 1.0, tr.width - 2.0, tr.height - 2.0),
                [6.0 * s; 4],
                color(if is_pinned_th { 0x1b4563 } else if hov { 0x212f42 } else { 0x161f2c }),
                layout.header,
            );
            let isz = 13.0 * s;
            if layout.compact {
                layer.icon(
                    Icon::Pin,
                    if is_pinned_th { 0x7fd8ff } else { 0x9bb0c9 },
                    Rect::new(
                        tr.x + (tr.width - isz) * 0.5,
                        tr.y + (tr.height - isz) * 0.5,
                        isz,
                        isz,
                    ),
                    layout.header,
                );
            } else {
                layer.icon(
                    Icon::Pin,
                    if is_pinned_th { 0x7fd8ff } else { 0x9bb0c9 },
                    Rect::new(tr.x + 7.0 * s, tr.y + (tr.height - isz) * 0.5, isz, isz),
                    layout.header,
                );
                self.renderer.centered_label(
                    &mut layer,
                    label,
                    Rect::new(tr.x + 22.0 * s, tr.y, tr.width - 26.0 * s, tr.height),
                    11.0 * s,
                    color(if is_pinned_th { 0xd8f3ff } else { 0xc4d5e8 }),
                    true,
                    false,
                    intersect(tr, layout.header),
                );
            }
            self.hit_rects.push((hit, intersect(tr, layout.header)));
            header_rx -= 6.0 * s;
        }
        let title_avail = (header_rx - hx - 4.0 * s).max(0.0);
        let title_rect = Rect::new(hx, layout.header.y, title_avail, layout.header.height);
        let title_w = self.renderer.centered_label_fit(
            &mut layer,
            &header_title,
            title_rect,
            if layout.compact { 14.5 * s } else { 15.5 * s },
            color(0xeef4fc),
            true,
            false,
            layout.header,
        );
        if let Some(ch) = &active_ch {
            if !layout.compact && active_th.is_none() && !ch.topic.is_empty() {
                let topic_x = hx + title_w + 14.0 * s;
                let topic_w = (header_rx - topic_x - 4.0 * s).max(0.0);
                if topic_w > 56.0 * s {
                    self.renderer.centered_label_fit(
                        &mut layer,
                        &ch.topic,
                        Rect::new(topic_x, layout.header.y, topic_w, layout.header.height),
                        12.5 * s,
                        color(0x7c8aa0),
                        false,
                        false,
                        layout.header,
                    );
                }
            }
        }

        // 3. Body: Optional GPU Live Stream Stage (works on Web, Desktop, Android) + Forum feed OR Chat rows
        let mut body = layout.body;
        let shown_stream = if self.active_voice_channel_id.is_some() {
            self.active_streams
                .iter()
                .find(|d| self.watching_streams.contains(d.as_str()))
                .cloned()
        } else {
            None
        };
        if let Some(dev_id) = shown_stream {
            let stage_h = if self.stream_expanded {
                (body.height * 0.72).max(160.0 * s)
            } else {
                (body.height * 0.44).clamp(170.0 * s, 360.0 * s)
            }
            .min((body.height - 60.0 * s).max(120.0 * s));
            let stage = Rect::new(body.x, body.y, body.width, stage_h);
            body = Rect::new(
                body.x,
                body.y + stage_h,
                body.width,
                (body.height - stage_h).max(1.0),
            );

            layer.rect(stage, color(0x0c1017), layout.screen);
            layer.rect(
                Rect::new(stage.x, stage.y + stage.height - 1.0, stage.width, 1.0),
                color(0x26354a),
                layout.screen,
            );
            let bar_h = 34.0 * s;
            let bar = Rect::new(stage.x, stage.y, stage.width, bar_h);
            let streamer = self
                .voice_participants
                .iter()
                .find(|p| p.device_id == dev_id)
                .and_then(|p| self.members.get(&p.member_id))
                .map(|m| m.handle.clone())
                .unwrap_or_else(|| "screen".into());
            let badge = Rect::new(bar.x + 12.0 * s, bar.y + 8.0 * s, 38.0 * s, 18.0 * s);
            layer.rounded(badge, [5.0 * s; 4], color(0xc93b4b), stage);
            self.renderer.centered_label(
                &mut layer,
                "LIVE",
                badge,
                10.0 * s,
                color(0xffffff),
                true,
                true,
                stage,
            );
            self.renderer.centered_label(
                &mut layer,
                &format!("@{streamer}'s screen"),
                Rect::new(bar.x + 58.0 * s, bar.y, (bar.width - 140.0 * s).max(40.0), bar.height),
                12.5 * s,
                color(0xdbe8f8),
                true,
                false,
                stage,
            );
            let btn_sz = 24.0 * s;
            let close_r = Rect::new(
                bar.x + bar.width - btn_sz - 10.0 * s,
                bar.y + (bar.height - btn_sz) * 0.5,
                btn_sz,
                btn_sz,
            );
            let exp_r = Rect::new(close_r.x - btn_sz - 6.0 * s, close_r.y, btn_sz, btn_sz);
            self.paint_icon_button(
                &mut layer,
                Hit::ToggleStreamStage,
                exp_r,
                Icon::Expand,
                14.0 * s,
                true,
                self.stream_expanded,
                false,
                false,
                stage,
            );
            self.paint_icon_button(
                &mut layer,
                Hit::CloseStreamStage,
                close_r,
                Icon::Close,
                14.0 * s,
                true,
                false,
                false,
                false,
                stage,
            );

            let vid_area = Rect::new(
                stage.x + 12.0 * s,
                stage.y + bar_h + 2.0 * s,
                (stage.width - 24.0 * s).max(16.0),
                (stage.height - bar_h - 12.0 * s).max(16.0),
            );
            let img_key = format!("stream:{dev_id}");
            if let Some((iw, ih)) = self.renderer.image_size(&img_key) {
                let fit = (vid_area.width / iw as f32).min(vid_area.height / ih as f32);
                let dw = (iw as f32 * fit).max(1.0);
                let dh = (ih as f32 * fit).max(1.0);
                let dst = Rect::new(
                    vid_area.x + (vid_area.width - dw) * 0.5,
                    vid_area.y + (vid_area.height - dh) * 0.5,
                    dw,
                    dh,
                );
                layer.image(img_key, dst, stage);
            }
        }
        let show_forum_list = active_ch
            .as_ref()
            .is_some_and(|c| c.kind == ChannelKind::Forum)
            && active_th.is_none();
        self.last_body_rect = body;

        if show_forum_list {
            let ch_id = active_ch.as_ref().unwrap().id.clone();
            let threads = self.threads.get(&ch_id).cloned().unwrap_or_default();
            let pad = 16.0 * s;
            let card_w = (body.width - pad * 2.0).max(100.0);
            let card_h = 88.0 * s;
            let gap = 10.0 * s;
            let compose_h = if self.forum_compose_open {
                let mut h = 224.0 * s;
                if self.forum_thumbnail.is_some() {
                    h += 44.0 * s;
                }
                if !self.forum_attachments.is_empty() {
                    h += 34.0 * s;
                }
                h
            } else {
                50.0 * s
            };
            let total_h =
                pad * 2.0 + compose_h + 14.0 * s + threads.len() as f32 * (card_h + gap);
            let max_scroll = (total_h - body.height).max(0.0);
            self.body_max_scroll = max_scroll;
            self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);

            let mut y = body.y + pad - self.scroll_y;
            let comp_rect = Rect::new(body.x + pad, y, card_w, compose_h);
            layer.rounded(comp_rect, [10.0 * s; 4], color(0x283447), body);
            let comp_inner = Rect::new(
                comp_rect.x + 1.0,
                comp_rect.y + 1.0,
                comp_rect.width - 2.0,
                comp_rect.height - 2.0,
            );
            layer.rounded(comp_inner, [9.0 * s; 4], color(0x131923), body);

            if !self.forum_compose_open {
                let isz = 16.0 * s;
                layer.icon(
                    Icon::Forum,
                    0x75879e,
                    Rect::new(
                        comp_rect.x + 14.0 * s,
                        comp_rect.y + (comp_rect.height - isz) * 0.5,
                        isz,
                        isz,
                    ),
                    intersect(comp_rect, body),
                );
                let btn_w = 92.0 * s;
                let btn_h = 32.0 * s;
                let prompt_rect = Rect::new(
                    comp_rect.x + 38.0 * s,
                    comp_rect.y,
                    (comp_rect.width - btn_w - 58.0 * s).max(40.0),
                    comp_rect.height,
                );
                self.renderer.centered_label(
                    &mut layer,
                    "Start a new post...",
                    prompt_rect,
                    13.5 * s,
                    color(0x6e7f96),
                    false,
                    false,
                    intersect(comp_rect, body),
                );
                self.hit_rects
                    .push((Hit::ForumNewPostToggle, intersect(comp_rect, body)));
                let btn = Rect::new(
                    comp_rect.x + comp_rect.width - btn_w - 10.0 * s,
                    comp_rect.y + (comp_rect.height - btn_h) * 0.5,
                    btn_w,
                    btn_h,
                );
                self.paint_button(
                    &mut layer,
                    Hit::ForumNewPostToggle,
                    btn,
                    "New Post",
                    12.5 * s,
                    true,
                    intersect(comp_rect, body),
                );
            } else {
                let ip = 14.0 * s;
                let fw = (comp_rect.width - ip * 2.0).max(80.0);
                let f_clip = intersect(comp_rect, body);
                let title_rect = Rect::new(comp_rect.x + ip, comp_rect.y + ip, fw, 36.0 * s);
                self.forum_title.draw(
                    &mut self.renderer,
                    &mut layer,
                    title_rect,
                    14.0 * s,
                    app_focused && self.modal.is_none() && self.focus == Focus::ForumTitle,
                    "Post title",
                    f_clip,
                );
                self.hit_rects
                    .push((Hit::ForumPostField(0), intersect(title_rect, f_clip)));
                let body_rect =
                    Rect::new(comp_rect.x + ip, comp_rect.y + ip + 44.0 * s, fw, 102.0 * s);
                self.forum_body.draw(
                    &mut self.renderer,
                    &mut layer,
                    body_rect,
                    13.5 * s,
                    app_focused && self.modal.is_none() && self.focus == Focus::ForumBody,
                    "Enter a message (Markdown supported, Shift+Enter newline, Ctrl+V thumbnail)...",
                    f_clip,
                );
                self.hit_rects
                    .push((Hit::ForumPostField(1), intersect(body_rect, f_clip)));
                let mut extra_y = body_rect.y + body_rect.height + 8.0 * s;
                if let Some(thumb) = self.forum_thumbnail.clone() {
                    let row_y = extra_y;
                    let tr = Rect::new(comp_rect.x + ip, row_y, 38.0 * s, 38.0 * s);
                    if let Some(sz) = self.renderer.image_size(&thumb.id) {
                        layer.image_cover(thumb.id.clone(), tr, sz, [6.0 * s; 4], f_clip);
                    } else {
                        layer.rounded(tr, [6.0 * s; 4], color(0x1f2b3c), f_clip);
                    }
                    self.renderer.centered_label(
                        &mut layer,
                        &format!("Thumbnail: {}", thumb.filename),
                        Rect::new(tr.x + tr.width + 10.0 * s, row_y, (fw - 140.0 * s).max(60.0), 38.0 * s),
                        12.0 * s,
                        color(0xa9c4de),
                        false,
                        false,
                        f_clip,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::ForumPostClearThumbnail,
                        Rect::new(comp_rect.x + comp_rect.width - ip - 74.0 * s, row_y + 6.0 * s, 74.0 * s, 26.0 * s),
                        "Remove",
                        11.0 * s,
                        false,
                        f_clip,
                    );
                    extra_y += 44.0 * s;
                }
                if !self.forum_attachments.is_empty() {
                    let mut cx = comp_rect.x + ip;
                    let max_x = comp_rect.x + comp_rect.width - ip;
                    for (idx, att) in self.forum_attachments.clone().iter().enumerate() {
                        let short_name: String = att.filename.chars().take(22).collect();
                        let label = format!("{short_name}  ×");
                        let pw = (self.renderer.measure_text(&label, 11.0 * s, false).x + 18.0 * s)
                            .min(max_x - cx);
                        if pw < 36.0 * s {
                            break;
                        }
                        let pr = Rect::new(cx, extra_y + 2.0 * s, pw, 26.0 * s);
                        let hov = self.controls.is_hovered(&Hit::ForumPostRemoveAttachment(idx));
                        layer.rounded(
                            pr,
                            [6.0 * s; 4],
                            color(if hov { 0x26384d } else { 0x1b2636 }),
                            f_clip,
                        );
                        self.renderer.centered_label(
                            &mut layer,
                            &label,
                            pr,
                            11.0 * s,
                            color(0xcde2f7),
                            false,
                            true,
                            f_clip,
                        );
                        self.hit_rects.push((Hit::ForumPostRemoveAttachment(idx), intersect(pr, f_clip)));
                        cx += pw + 6.0 * s;
                    }
                }
                let can_post = !self.forum_title.text.trim().is_empty()
                    && (!self.forum_body.text.trim().is_empty()
                        || self.forum_thumbnail.is_some()
                        || !self.forum_attachments.is_empty());
                let foot_y = comp_rect.y + comp_rect.height - ip - 32.0 * s;
                let thumb_btn_w = 104.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::ForumPostPickThumbnail,
                    Rect::new(comp_rect.x + ip, foot_y, thumb_btn_w, 32.0 * s),
                    if self.forum_thumbnail.is_some() {
                        "Change Thumb"
                    } else {
                        "Thumbnail"
                    },
                    11.5 * s,
                    false,
                    f_clip,
                );
                let attach_btn_w = 88.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::ForumPostAttach,
                    Rect::new(comp_rect.x + ip + thumb_btn_w + 8.0 * s, foot_y, attach_btn_w, 32.0 * s),
                    "Attach File",
                    11.5 * s,
                    false,
                    f_clip,
                );
                if let Some(err) = self.forum_error.clone() {
                    self.renderer.centered_label(
                        &mut layer,
                        &err,
                        Rect::new(
                            comp_rect.x + ip + thumb_btn_w + attach_btn_w + 16.0 * s,
                            foot_y,
                            (fw - thumb_btn_w - attach_btn_w - 186.0 * s).max(40.0),
                            32.0 * s,
                        ),
                        12.0 * s,
                        color(0xeb7882),
                        false,
                        false,
                        f_clip,
                    );
                }
                let post_w = 80.0 * s;
                let cancel_w = 76.0 * s;
                self.paint_button(
                    &mut layer,
                    Hit::ForumPostCancel,
                    Rect::new(comp_rect.x + comp_rect.width - ip - post_w - cancel_w - 8.0 * s, foot_y, cancel_w, 32.0 * s),
                    "Cancel",
                    12.5 * s,
                    false,
                    f_clip,
                );
                self.paint_button_styled(
                    &mut layer,
                    Hit::ForumPostSubmit,
                    Rect::new(comp_rect.x + comp_rect.width - ip - post_w, foot_y, post_w, 32.0 * s),
                    "Post",
                    12.5 * s,
                    can_post,
                    true,
                    f_clip,
                );
            }

            y += compose_h + 14.0 * s;

            if threads.is_empty() {
                self.renderer.label(
                    &mut layer,
                    "No posts yet. Start one above.",
                    Vec2::new(body.x + pad + 4.0 * s, y),
                    13.5 * s,
                    color(0x7c8aa0),
                    false,
                    body,
                );
            } else {
                for th in &threads {
                    let rect = Rect::new(body.x + pad, y, card_w, card_h);
                    if rect.y + rect.height >= body.y && rect.y <= body.y + body.height {
                        let hit = Hit::Thread(th.id.clone());
                        let pin_hit = Hit::TogglePinThread(th.id.clone());
                        let is_pinned = self.pinned_thread_ids.iter().any(|id| id == &th.id);
                        let hovered = self.controls.is_hovered(&hit) || self.controls.is_hovered(&pin_hit);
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
                        let c_clip = intersect(rect, body);
                        let has_thumb = th.thumbnail_attachment_id.is_some();
                        let thumb_sz = 64.0 * s;
                        let pin_sz = 26.0 * s;
                        let right_pad = 12.0 * s
                            + pin_sz
                            + 8.0 * s
                            + if has_thumb { thumb_sz + 12.0 * s } else { 0.0 };
                        let text_w = (rect.width - 16.0 * s - right_pad).max(0.0);
                        self.renderer.centered_label_fit(
                            &mut layer,
                            &th.title,
                            Rect::new(rect.x + 16.0 * s, rect.y + 9.0 * s, text_w, 22.0 * s),
                            15.0 * s,
                            color(0xedf4fc),
                            true,
                            false,
                            c_clip,
                        );
                        if !th.excerpt.is_empty() {
                            self.renderer.centered_label_fit(
                                &mut layer,
                                &th.excerpt,
                                Rect::new(rect.x + 16.0 * s, rect.y + 33.0 * s, text_w, 20.0 * s),
                                12.5 * s,
                                color(0x9cb0c8),
                                false,
                                false,
                                c_clip,
                            );
                        }
                        let author = self
                            .members
                            .get(&th.author_id)
                            .map(|m| m.handle.as_str())
                            .unwrap_or("unknown");
                        let replies = th.message_count.saturating_sub(1);
                        let meta = format!(
                            "by @{author}   ·   {replies} {}   ·   {}",
                            if replies == 1 { "reply" } else { "replies" },
                            fmt_ts(th.last_message_at)
                        );
                        self.renderer.centered_label_fit(
                            &mut layer,
                            &meta,
                            Rect::new(rect.x + 16.0 * s, rect.y + 57.0 * s, text_w, 20.0 * s),
                            11.5 * s,
                            color(0x7c8fa6),
                            false,
                            false,
                            c_clip,
                        );
                        self.hit_rects.push((hit, c_clip));
                        if let Some(tid) = &th.thumbnail_attachment_id {
                            let tr = Rect::new(
                                rect.x + rect.width - 12.0 * s - pin_sz - 10.0 * s - thumb_sz,
                                rect.y + (rect.height - thumb_sz) * 0.5,
                                thumb_sz,
                                thumb_sz,
                            );
                            if let Some(sz) = self.renderer.image_size(tid) {
                                layer.image_cover(tid.clone(), tr, sz, [8.0 * s; 4], c_clip);
                                self.hit_rects
                                    .push((Hit::OpenAttachment(tid.clone()), intersect(tr, c_clip)));
                            } else {
                                layer.rounded(tr, [8.0 * s; 4], color(0x131a24), c_clip);
                            }
                        }
                        let pr = Rect::new(
                            rect.x + rect.width - 12.0 * s - pin_sz,
                            rect.y + 12.0 * s,
                            pin_sz,
                            pin_sz,
                        );
                        self.paint_icon_button(
                            &mut layer,
                            pin_hit,
                            pr,
                            Icon::Pin,
                            14.0 * s,
                            true,
                            is_pinned,
                            false,
                            false,
                            c_clip,
                        );
                    }
                    y += card_h + gap;
                }
            }
        } else if let Some(stream_key) = self.active_stream_key() {
            if self.pinned_drawer_open {
                let pins = self
                    .pinned_messages
                    .get(&stream_key)
                    .cloned()
                    .unwrap_or_default();
                let item_h = 56.0 * s;
                let head_h = 30.0 * s;
                let max_items = pins.len().min(4);
                let panel_h = if pins.is_empty() {
                    head_h + 44.0 * s
                } else {
                    (head_h + max_items as f32 * item_h + 10.0 * s).min(body.height * 0.48)
                };
                let panel = Rect::new(body.x, body.y, body.width, panel_h);
                body = Rect::new(
                    body.x,
                    body.y + panel_h,
                    body.width,
                    (body.height - panel_h).max(1.0),
                );
                layer.rect(panel, color(0x111722), layout.screen);
                layer.rect(
                    Rect::new(panel.x, panel.y + panel.height - 1.0, panel.width, 1.0),
                    color(0x273549),
                    layout.screen,
                );
                self.renderer.centered_label(
                    &mut layer,
                    &format!("PINNED MESSAGES ({})", pins.len()),
                    Rect::new(panel.x + 14.0 * s, panel.y, panel.width - 60.0 * s, head_h),
                    10.5 * s,
                    color(0x7fd8ff),
                    true,
                    false,
                    panel,
                );
                self.paint_icon_button(
                    &mut layer,
                    Hit::TogglePinnedDrawer,
                    Rect::new(panel.x + panel.width - 32.0 * s, panel.y + 3.0 * s, 24.0 * s, 24.0 * s),
                    Icon::Close,
                    13.0 * s,
                    true,
                    false,
                    false,
                    false,
                    panel,
                );
                if pins.is_empty() {
                    self.renderer.centered_label(
                        &mut layer,
                        "No pinned messages yet. Hover any message and click the pin icon to keep key info here.",
                        Rect::new(panel.x + 14.0 * s, panel.y + head_h, panel.width - 28.0 * s, 36.0 * s),
                        12.0 * s,
                        color(0x7c8fa6),
                        false,
                        false,
                        panel,
                    );
                } else {
                    let mut py = panel.y + head_h + 2.0 * s;
                    for pm in pins.iter().take(4) {
                        let row = Rect::new(panel.x + 12.0 * s, py, panel.width - 24.0 * s, item_h - 6.0 * s);
                        layer.rounded(row, [8.0 * s; 4], color(0x192231), panel);
                        let p_clip = intersect(row, panel);
                        let author = self.members.get(&pm.author_id).cloned();
                        let aname = author
                            .as_ref()
                            .map(|m| m.handle.clone())
                            .unwrap_or_else(|| "member".into());
                        let av_id = author.and_then(|m| m.avatar_attachment_id);
                        let av_d = 28.0 * s;
                        self.paint_avatar(
                            &mut layer,
                            Rect::new(row.x + 8.0 * s, row.y + (row.height - av_d) * 0.5, av_d, av_d),
                            &aname,
                            av_id.as_deref(),
                            false,
                            11.5 * s,
                            p_clip,
                        );
                        let thumb_att = pm.attachments.iter().find(|a| a.is_image()).cloned();
                        let unpin_w = 56.0 * s;
                        let thumb_w = if thumb_att.is_some() { 42.0 * s } else { 0.0 };
                        let tx = row.x + 44.0 * s;
                        let tw = (row.width - 54.0 * s - unpin_w - thumb_w).max(60.0);
                        self.renderer.centered_label(
                            &mut layer,
                            &format!("@{aname}  ·  {}", fmt_ts(pm.created_at)),
                            Rect::new(tx, row.y + 5.0 * s, tw, 17.0 * s),
                            11.5 * s,
                            color(0x9fd2f5),
                            true,
                            false,
                            p_clip,
                        );
                        let flat = pm.body.replace('\n', " ");
                        let snip = if flat.trim().is_empty() && !pm.attachments.is_empty() {
                            format!("[{}]", pm.attachments[0].filename)
                        } else {
                            flat
                        };
                        self.renderer.centered_label(
                            &mut layer,
                            &snip,
                            Rect::new(tx, row.y + 24.0 * s, tw, 19.0 * s),
                            12.0 * s,
                            color(0xd8e5f5),
                            false,
                            false,
                            p_clip,
                        );
                        if let Some(att) = thumb_att {
                            let tr = Rect::new(
                                row.x + row.width - unpin_w - 14.0 * s - 36.0 * s,
                                row.y + (row.height - 36.0 * s) * 0.5,
                                36.0 * s,
                                36.0 * s,
                            );
                            if let Some(sz) = self.renderer.image_size(&att.id) {
                                layer.image_cover(att.id.clone(), tr, sz, [5.0 * s; 4], p_clip);
                                self.hit_rects
                                    .push((Hit::OpenAttachment(att.id), intersect(tr, p_clip)));
                            }
                        }
                        self.paint_button(
                            &mut layer,
                            Hit::PinMessage(pm.id.clone()),
                            Rect::new(
                                row.x + row.width - unpin_w - 6.0 * s,
                                row.y + (row.height - 24.0 * s) * 0.5,
                                unpin_w,
                                24.0 * s,
                            ),
                            "Unpin",
                            10.5 * s,
                            false,
                            p_clip,
                        );
                        py += item_h;
                    }
                }
            }
            let mut messages = self.messages.get(&stream_key).cloned().unwrap_or_default();
            let self_id = self
                .self_member
                .as_ref()
                .map(|m| m.id.clone())
                .unwrap_or_default();
            for entry in &self.outbox {
                if entry.channel_id == stream_key.channel_id
                    && entry.thread_id == stream_key.thread_id
                {
                    messages.push(Message {
                        id: format!("__outbox:{}", entry.client_nonce),
                        seq: 0,
                        channel_id: entry.channel_id.clone(),
                        thread_id: entry.thread_id.clone(),
                        reply_to: entry.reply_to.clone(),
                        author_id: self_id.clone(),
                        body: if entry.body.is_empty() {
                            "[uploading attachment...]".into()
                        } else {
                            entry.body.clone()
                        },
                        attachments: Vec::new(),
                        reactions: Vec::new(),
                        created_at: entry.created_at,
                        edited_at: None,
                        pinned: false,
                    });
                }
            }
            self.renderer.order_messages(messages.iter().flat_map(|m| {
                [
                    m.id.clone(),
                    format!("{}#ftop", m.id),
                    format!("{}#fbot", m.id),
                ]
            }));
            let hovered_msg = self.hovered_message_id().map(str::to_owned);
            let picker_msg = self.reaction_picker_msg.clone();

            let pad_y = 12.0 * s;
            let avatar_d = 56.0 * s * chat_scale;
            let gutter_w = 16.0 * s + avatar_d + 12.0 * s;
            let reserve_map = if self.body_max_scroll > 1.0 {
                minimap_strip_width(body.width, s)
            } else {
                0.0
            };
            let row_w = (body.width - reserve_map).max(160.0 * s);
            let full_w = (row_w - 34.0 * s).max(80.0);
            let content_w = (row_w - gutter_w - 18.0 * s).max(80.0);
            let font_px = 14.5 * s * chat_scale;

            let by_id: HashMap<&str, &Message> =
                messages.iter().map(|m| (m.id.as_str(), m)).collect();

            struct MsgLayout {
                doc_y: f32,
                row_h: f32,
                grouped: bool,
                av_top_rel: Option<f32>,
                is_self: bool,
                is_bot: bool,
                has_reply: bool,
            }

            let mut layouts: Vec<MsgLayout> = Vec::with_capacity(messages.len());
            let mut total_h = pad_y;
            let mut group_av_top = 0.0f32;
            let mut group_av_bottom = 0.0f32;
            for (idx, msg) in messages.iter().enumerate() {
                let has_reply = msg.reply_to.is_some();
                let grouped = idx > 0
                    && !has_reply
                    && messages[idx - 1].author_id == msg.author_id;
                let next_grouped = messages
                    .get(idx + 1)
                    .is_some_and(|next| next.reply_to.is_none() && next.author_id == msg.author_id);
                let is_self = msg.author_id == self_id;
                let is_bot = self
                    .members
                    .get(&msg.author_id)
                    .is_some_and(|m| m.kind == MemberKind::Bot);

                if idx > 0 && !grouped {
                    total_h = total_h.max(group_av_bottom + 4.0 * s) + 8.0 * s;
                }
                let doc_y = total_h;
                let pad_top = if grouped { 2.0 * s } else { 4.0 * s };
                let pad_bot = if grouped { 2.0 * s } else { 2.0 * s };
                let reply_h = if has_reply { 22.0 * s } else { 0.0 };
                let head_h = if grouped { 0.0 } else { 20.0 * s * chat_scale };
                if !grouped {
                    group_av_top = doc_y + pad_top + reply_h + 2.0 * s;
                    group_av_bottom = group_av_top + avatar_d;
                }
                let av_remain = (group_av_bottom - (doc_y + pad_top + reply_h + head_h)).max(0.0);
                let beside_av = !grouped || av_remain > 1.0;
                let av_top_rel = if beside_av {
                    Some(group_av_top - doc_y)
                } else {
                    None
                };
                let md_h = if msg.body.trim().is_empty() {
                    0.0
                } else {
                    let body_px = if is_emoji_only_message(&msg.body, &self.custom_emojis) {
                        font_px * 1.9
                    } else {
                        font_px
                    };
                    let eff_w = if beside_av { content_w } else { full_w };
                    let mut h = if beside_av && body_px == font_px {
                        if let Some(split_byte) =
                            self.split_float_body(&msg.body, content_w, body_px, av_remain)
                        {
                            let top_part = msg.body[..split_byte].trim_end();
                            let bot_part = msg.body[split_byte..].trim_start();
                            let h1 = self.renderer.markdown_height(
                                &format!("{}#ftop", msg.id),
                                top_part,
                                content_w,
                                body_px,
                                false,
                            );
                            let h2 = self.renderer.markdown_height(
                                &format!("{}#fbot", msg.id),
                                bot_part,
                                full_w,
                                body_px,
                                false,
                            );
                            h1.max(av_remain + 2.0 * s) + h2
                        } else {
                            self.renderer
                                .markdown_height(&msg.id, &msg.body, eff_w, body_px, false)
                        }
                    } else {
                        self.renderer
                            .markdown_height(&msg.id, &msg.body, eff_w, body_px, false)
                    };
                    if self.store.translate.enabled
                        && let Some(translated) = self
                            .translator
                            .get(&msg.id, msg.edited_at)
                            .map(str::to_owned)
                    {
                        let tr_px = font_px * 0.94;
                        let tr_w = (eff_w - 10.0 * s).max(40.0);
                        h += 2.0 * s
                            + self.renderer.wrapped_text_height(&translated, tr_w, tr_px)
                            + 4.0 * s;
                    }
                    h
                };
                let mut att_h = 0.0;
                let att_w = if !beside_av || doc_y + pad_top + reply_h + head_h + md_h >= group_av_bottom {
                    full_w
                } else {
                    content_w
                };
                for att in &msg.attachments {
                    if att.is_image() {
                        if let Some((iw, ih)) = self.renderer.image_size(&att.id) {
                            let max_w = att_w.min(480.0 * s);
                            let sc = (max_w / iw as f32).min((320.0 * s) / ih as f32).min(1.0);
                            att_h += (ih as f32 * sc).max(24.0 * s) + 8.0 * s;
                        } else {
                            att_h += 34.0 * s;
                        }
                    } else if att.is_video() {
                        let card_w = att_w.min(420.0 * s);
                        let card_h = (card_w * 9.0 / 16.0).clamp(140.0 * s, 240.0 * s);
                        att_h += card_h + 8.0 * s;
                    } else if let Some(text) = self.text_previews.get(&att.id) {
                        let expanded = self.expanded_previews.contains(&att.id);
                        let (excerpt, extra_lines) = preview_excerpt(text, if expanded { 80 } else { 16 });
                        let code_h = self.renderer.mono_preview_height(&excerpt, 12.0 * s * chat_scale);
                        let more_h = if extra_lines > 0 { 16.0 * s } else { 0.0 };
                        att_h += code_h + more_h + 16.0 * s + 30.0 * s + 8.0 * s;
                    } else {
                        att_h += 34.0 * s;
                    }
                }
                let react_h = if msg.reactions.is_empty() {
                    0.0
                } else {
                    msg.reactions.len() as f32 * 34.0 * s + 4.0 * s
                };
                let mut row_h = (pad_top + reply_h + head_h + md_h + att_h + react_h + pad_bot)
                    .max(18.0 * s);
                if !next_grouped {
                    row_h = row_h.max((group_av_bottom + 4.0 * s - doc_y).max(0.0));
                }
                total_h += row_h;
                layouts.push(MsgLayout {
                    doc_y,
                    row_h,
                    grouped,
                    av_top_rel,
                    is_self,
                    is_bot,
                    has_reply,
                });
            }
            total_h = total_h.max(group_av_bottom + 4.0 * s) + pad_y;
            self.hovered_reaction_tooltip = None;

            let max_scroll = (total_h - body.height).max(0.0);
            self.body_max_scroll = max_scroll;
            if let Some((anchor_key, anchor_id)) = self.pending_prepend_anchor.take() {
                if anchor_key == stream_key
                    && let Some(pos) = messages.iter().position(|m| m.id == anchor_id)
                {
                    let delta = (layouts[pos].doc_y - pad_y).max(0.0);
                    self.scroll_y = (self.scroll_y + delta).clamp(0.0, max_scroll);
                    self.body_scroll.shift(delta, max_scroll);
                }
            }
            if self.stick_to_bottom {
                self.scroll_y = max_scroll;
            } else {
                self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
            }
            if !self.stick_to_bottom
                && self.connected
                && max_scroll > 0.0
                && self.scroll_y <= 180.0 * s
                && self
                    .has_more_history
                    .get(&stream_key)
                    .copied()
                    .unwrap_or(false)
                && !self.loading_older.contains(&stream_key)
                && let Some(oldest_seq) = self
                    .messages
                    .get(&stream_key)
                    .and_then(|v| v.first())
                    .map(|m| m.seq)
            {
                self.loading_older.insert(stream_key.clone());
                self.net.send(NetCommand::Send(ClientFrame::Subscribe {
                    channel_id: stream_key.channel_id.clone(),
                    thread_id: stream_key.thread_id.clone(),
                    before_seq: Some(oldest_seq),
                    after_seq: None,
                    limit: Some(80),
                }));
            }
            let bottom_anchor = (body.height - total_h).max(0.0);
            let content_clip = Rect::new(body.x, body.y, row_w, body.height);

            if messages.is_empty() {
                self.renderer.centered_label(
                    &mut layer,
                    "No messages yet. Say hello below.",
                    content_clip,
                    14.0 * s,
                    color(0x7c8aa0),
                    false,
                    true,
                    content_clip,
                );
            } else {
                let mut hovered_toolbar: Option<(String, Rect, bool)> = None;
                let mut mobile_anchor: Option<(String, Rect, bool)> = None;
                let mut picker_anchor: Option<(String, Rect)> = None;
                let mobile_msg = self.mobile_action_msg.clone();

                for (msg, lay) in messages.iter().zip(&layouts) {
                    let row_y = body.y + bottom_anchor + lay.doc_y - self.scroll_y;
                    let row_rect = Rect::new(body.x, row_y, row_w, lay.row_h);

                    let vis_bottom = row_rect.y
                        + row_rect.height.max(
                            lay.av_top_rel.map_or(0.0, |t| t + avatar_d),
                        );
                    if vis_bottom >= body.y && row_rect.y <= body.y + body.height {
                        let is_outbox = msg.id.starts_with("__outbox:");
                        if !is_outbox && self.store.translate.enabled {
                            self.translator.observe_visible(
                                &msg.id,
                                msg.edited_at,
                                &msg.body,
                                &self.store.translate,
                            );
                        }
                        let is_hovered = !is_outbox
                            && !self.selecting_messages
                            && ((!self.last_input_touch
                                && hovered_msg.as_deref() == Some(msg.id.as_str()))
                                || picker_msg.as_deref() == Some(msg.id.as_str())
                                || mobile_msg.as_deref() == Some(msg.id.as_str()));
                        self.paint_message_row(
                            &mut layer,
                            msg,
                            &by_id,
                            row_rect,
                            content_clip,
                            s,
                            gutter_w,
                            avatar_d,
                            font_px,
                            lay.grouped,
                            lay.av_top_rel,
                            lay.is_self,
                            lay.is_bot,
                            lay.has_reply,
                            &self_id,
                            is_hovered,
                            false,
                        );
                        if mobile_msg.as_deref() == Some(msg.id.as_str()) && !is_outbox {
                            mobile_anchor = Some((msg.id.clone(), row_rect, lay.is_self));
                        } else if !self.last_input_touch
                            && is_hovered
                            && mobile_msg.is_none()
                            && !self.touch_selection_active
                        {
                            hovered_toolbar = Some((msg.id.clone(), row_rect, lay.is_self));
                        }
                        if picker_msg.as_deref() == Some(msg.id.as_str()) {
                            picker_anchor = Some((msg.id.clone(), row_rect));
                        }
                    }
                }

                if self.loading_older.contains(&stream_key) {
                    let pill_w = 186.0 * s;
                    let pill_h = 24.0 * s;
                    let pill = Rect::new(
                        content_clip.x + (content_clip.width - pill_w) * 0.5,
                        content_clip.y + 8.0 * s,
                        pill_w,
                        pill_h,
                    );
                    layer.rounded(pill, [12.0 * s; 4], color(0x1b2636), content_clip);
                    self.renderer.centered_label(
                        &mut layer,
                        "Loading earlier messages...",
                        pill,
                        11.0 * s,
                        color(0x9fb8d4),
                        false,
                        true,
                        content_clip,
                    );
                }

                // Touch selection teardrops on chat messages (via sanscale::edit::handles).
                if self.touch_selection_active
                    && let Some((start_c, end_c)) = self.renderer.selection_endpoints()
                {
                    layer.above();
                    let vis = sanscale::edit::handles(
                        start_c,
                        end_c,
                        content_clip,
                        8.0 * s,
                        (2.0 * s).max(1.5),
                    );
                    for h in vis.into_iter().flatten() {
                        layer.rect(h.stem, color(0x67d4ff), content_clip);
                        layer.rounded(h.knob, [h.radius; 4], color(0x67d4ff), body);
                    }
                }

                // Pinned mobile floating action bar (supports partial Copy + Copy All + Reply/React/Edit/Delete).
                let has_sel = self.renderer.has_non_empty_selection();
                if mobile_anchor.is_some() || (self.touch_selection_active && has_sel) {
                    layer.above();
                    let mut items: Vec<(Hit, &str, bool)> = Vec::new();
                    if has_sel {
                        items.push((Hit::CopySelection, "Copy", false));
                    }
                    if let Some((ref msg_id, _, is_self)) = mobile_anchor {
                        items.push((
                            Hit::CopyMessage(msg_id.clone()),
                            if has_sel { "Copy All" } else { "Copy" },
                            false,
                        ));
                        items.push((Hit::ReplyMessage(msg_id.clone()), "Reply", false));
                        items.push((Hit::OpenReactionPicker(msg_id.clone()), "React", false));
                        items.push((Hit::PinMessage(msg_id.clone()), "Pin", false));
                        if is_self {
                            items.push((Hit::EditMessage(msg_id.clone()), "Edit", false));
                            items.push((Hit::DeleteMessage(msg_id.clone()), "Del", true));
                        }
                    }
                    let btn_h = 30.0 * s;
                    let pad = 6.0 * s;
                    let gap = 4.0 * s;
                    let widths: Vec<f32> = items
                        .iter()
                        .map(|(_, label, _)| self.renderer.measure_text(label, 12.0 * s, true).x + 16.0 * s)
                        .collect();
                    let total_w = pad * 2.0
                        + widths.iter().sum::<f32>()
                        + gap * (items.len().saturating_sub(1) as f32);
                    let bar_h = btn_h + pad * 2.0;
                    let anchor_rect = self
                        .renderer
                        .selection_bounds()
                        .or_else(|| mobile_anchor.as_ref().map(|(_, r, _)| *r))
                        .unwrap_or(content_clip);
                    let bar_x = (anchor_rect.x + anchor_rect.width * 0.5 - total_w * 0.5).clamp(
                        content_clip.x + 8.0 * s,
                        (content_clip.x + content_clip.width - total_w - 8.0 * s)
                            .max(content_clip.x + 8.0 * s),
                    );
                    let bar_y = if anchor_rect.y - bar_h - 8.0 * s >= body.y + 4.0 * s {
                        anchor_rect.y - bar_h - 8.0 * s
                    } else {
                        (anchor_rect.y + anchor_rect.height + 24.0 * s)
                            .min((body.y + body.height - bar_h - 8.0 * s).max(body.y + 4.0 * s))
                    };
                    let bar = Rect::new(bar_x, bar_y, total_w, bar_h);
                    layer.rounded(bar, [10.0 * s; 4], color(0x324661), body);
                    layer.rounded(
                        Rect::new(bar.x + 1.0, bar.y + 1.0, bar.width - 2.0, bar.height - 2.0),
                        [9.0 * s; 4],
                        color(0x111722),
                        body,
                    );
                    let mut bx = bar.x + pad;
                    for ((hit, label, danger), w) in items.into_iter().zip(widths) {
                        let br = Rect::new(bx, bar.y + pad, w, btn_h);
                        let primary = matches!(hit, Hit::CopySelection);
                        let bg = if danger {
                            0x522127
                        } else if primary {
                            0x1e5c82
                        } else if self.controls.is_pressed(&hit) {
                            0x1a2433
                        } else {
                            0x1c2636
                        };
                        let fg = if danger {
                            0xffc7ce
                        } else if primary {
                            0xe6f8ff
                        } else {
                            0xe5effa
                        };
                        layer.rounded(br, [7.0 * s; 4], color(bg), body);
                        self.renderer.centered_label(
                            &mut layer,
                            label,
                            br,
                            12.0 * s,
                            color(fg),
                            true,
                            true,
                            intersect(br, body),
                        );
                        self.hit_rects.push((hit, intersect(br, body)));
                        bx += w + gap;
                    }
                } else if let Some((msg_id, row_rect, is_self)) = hovered_toolbar {
                    // Floating desktop hover action toolbar rendered in an overlay pass above message rows.
                    layer.above();
                    let mut actions: Vec<(Hit, Icon, bool)> = vec![
                        (Hit::OpenReactionPicker(msg_id.clone()), Icon::Smile, false),
                        (Hit::ReplyMessage(msg_id.clone()), Icon::Reply, false),
                        (Hit::PinMessage(msg_id.clone()), Icon::Pin, false),
                        (Hit::CopyMessage(msg_id.clone()), Icon::Copy, false),
                    ];
                    if is_self {
                        actions.push((Hit::EditMessage(msg_id.clone()), Icon::Edit, false));
                        actions.push((Hit::DeleteMessage(msg_id.clone()), Icon::Trash, true));
                    }
                    let btn_sz = 24.0 * s;
                    let bar_h = 30.0 * s;
                    let total_w = 5.0 * s + actions.len() as f32 * (btn_sz + 3.0 * s);
                    let bar_x = (row_rect.x + row_rect.width - total_w - 14.0 * s).clamp(
                        content_clip.x + 8.0 * s,
                        (content_clip.x + content_clip.width - total_w - 8.0 * s)
                            .max(content_clip.x + 8.0 * s),
                    );
                    let bar_y = (row_rect.y - bar_h * 0.55).max(content_clip.y + 4.0 * s);
                    let bar = Rect::new(bar_x, bar_y, total_w, bar_h);
                    layer.rounded(bar, [8.0 * s; 4], color(0x2a384d), content_clip);
                    layer.rounded(
                        Rect::new(bar.x + 1.0, bar.y + 1.0, bar.width - 2.0, bar.height - 2.0),
                        [7.0 * s; 4],
                        color(0x111722),
                        content_clip,
                    );
                    self.hit_rects
                        .push((Hit::MessageBubble(msg_id), intersect(bar, content_clip)));
                    let mut ax = bar.x + 4.0 * s;
                    for (hit, icon, danger) in actions {
                        let br = Rect::new(ax, bar.y + 3.0 * s, btn_sz, btn_sz);
                        self.paint_icon_button(
                            &mut layer,
                            hit,
                            br,
                            icon,
                            14.0 * s,
                            true,
                            false,
                            danger,
                            false,
                            content_clip,
                        );
                        ax += btn_sz + 3.0 * s;
                    }
                }

                // Full reactor list tooltip when a reaction's inline attribution is truncated.
                if let Some((anchor, tip)) = self.hovered_reaction_tooltip.clone() {
                    layer.above();
                    let tip_px = 12.0 * s;
                    let tw = (self.renderer.measure_text(&tip, tip_px, false).x + 20.0 * s)
                        .min((content_clip.width - 16.0 * s).max(80.0 * s));
                    let th = 28.0 * s;
                    let tx = anchor.x.clamp(
                        content_clip.x + 8.0 * s,
                        (content_clip.x + content_clip.width - tw - 8.0 * s)
                            .max(content_clip.x + 8.0 * s),
                    );
                    let ty = if anchor.y - th - 6.0 * s >= content_clip.y + 4.0 * s {
                        anchor.y - th - 6.0 * s
                    } else {
                        anchor.y + anchor.height + 6.0 * s
                    };
                    let tr = Rect::new(tx, ty, tw, th);
                    layer.rounded(tr, [7.0 * s; 4], color(0x30425a), body);
                    layer.rounded(
                        Rect::new(tr.x + 1.0, tr.y + 1.0, tr.width - 2.0, tr.height - 2.0),
                        [6.0 * s; 4],
                        color(0x111824),
                        body,
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        &tip,
                        Rect::new(tr.x + 10.0 * s, tr.y, tr.width - 20.0 * s, tr.height),
                        tip_px,
                        color(0xd8e8fa),
                        false,
                        false,
                        intersect(tr, body),
                    );
                }

                // Compact color + server custom emoji reaction picker popover.
                if let Some((msg_id, row_rect)) = picker_anchor {
                    layer.above();
                    let cols = 5usize;
                    let cell = 38.0 * s;
                    let gap = 4.0 * s;
                    let pad = 8.0 * s;
                    let custom_shown = self.custom_emojis.len().min(20);
                    let custom_rows = if custom_shown > 0 {
                        custom_shown.div_ceil(cols)
                    } else {
                        0
                    };
                    let custom_h = if custom_rows > 0 {
                        18.0 * s
                            + custom_rows as f32 * cell
                            + (custom_rows.saturating_sub(1) as f32) * gap
                            + 8.0 * s
                    } else {
                        0.0
                    };
                    let rows = REACTION_PALETTE.len().div_ceil(cols);
                    let std_h = rows as f32 * cell + (rows.saturating_sub(1) as f32) * gap;
                    let foot_h = 30.0 * s;
                    let pw = pad * 2.0 + cols as f32 * cell + (cols.saturating_sub(1) as f32) * gap;
                    let ph = pad * 2.0 + custom_h + std_h + 8.0 * s + foot_h;
                    let px = (row_rect.x + row_rect.width - pw - 14.0 * s).clamp(
                        content_clip.x + 8.0 * s,
                        (content_clip.x + content_clip.width - pw - 8.0 * s).max(content_clip.x + 8.0 * s),
                    );
                    let py = if row_rect.y + 28.0 * s + ph <= body.y + body.height {
                        row_rect.y + 26.0 * s
                    } else {
                        (row_rect.y - ph - 4.0 * s).max(body.y + 4.0 * s)
                    };
                    let pop = Rect::new(px, py, pw, ph);
                    layer.rounded(pop, [10.0 * s; 4], color(0x30425a), body);
                    layer.rounded(
                        Rect::new(pop.x + 1.0, pop.y + 1.0, pop.width - 2.0, pop.height - 2.0),
                        [9.0 * s; 4],
                        color(0x131a26),
                        body,
                    );
                    let mut y_cur = pop.y + pad;
                    if custom_shown > 0 {
                        self.renderer.centered_label(
                            &mut layer,
                            "SERVER EMOJIS",
                            Rect::new(pop.x + pad, y_cur, pw - pad * 2.0, 14.0 * s),
                            9.5 * s,
                            color(0x7c90a8),
                            true,
                            false,
                            body,
                        );
                        y_cur += 18.0 * s;
                        let emojis_snap: Vec<(String, String, String)> = self
                            .custom_emojis
                            .iter()
                            .take(custom_shown)
                            .map(|e| (e.id.clone(), e.name.clone(), e.attachment_id.clone()))
                            .collect();
                        for (idx, (em_id, em_name, att_id)) in emojis_snap.into_iter().enumerate() {
                            let c = idx % cols;
                            let r = idx / cols;
                            let cr = Rect::new(
                                pop.x + pad + c as f32 * (cell + gap),
                                y_cur + r as f32 * (cell + gap),
                                cell,
                                cell,
                            );
                            let hit = Hit::ToggleReaction {
                                message_id: msg_id.clone(),
                                emoji: format!("<:{em_name}:{em_id}>"),
                            };
                            if self.controls.is_hovered(&hit) {
                                layer.rounded(cr, [6.0 * s; 4], color(0x253449), body);
                            }
                            let inner = Rect::new(
                                cr.x + 5.0 * s,
                                cr.y + 5.0 * s,
                                cr.width - 10.0 * s,
                                cr.height - 10.0 * s,
                            );
                            if let Some(sz) = self.renderer.image_size(&att_id) {
                                layer.image_contain(att_id, inner, sz, [3.0 * s; 4], body);
                            } else {
                                layer.rounded(inner, [4.0 * s; 4], color(0x253041), body);
                            }
                            self.hit_rects.push((hit, intersect(cr, body)));
                        }
                        y_cur += custom_rows as f32 * cell
                            + (custom_rows.saturating_sub(1) as f32) * gap
                            + 8.0 * s;
                    }
                    for (idx, emoji) in REACTION_PALETTE.iter().enumerate() {
                        let c = idx % cols;
                        let r = idx / cols;
                        let cr = Rect::new(
                            pop.x + pad + c as f32 * (cell + gap),
                            y_cur + r as f32 * (cell + gap),
                            cell,
                            cell,
                        );
                        let hit = Hit::ToggleReaction {
                            message_id: msg_id.clone(),
                            emoji: (*emoji).into(),
                        };
                        if self.controls.is_hovered(&hit) {
                            layer.rounded(cr, [6.0 * s; 4], color(0x253449), body);
                        }
                        self.renderer.centered_label(
                            &mut layer,
                            emoji,
                            cr,
                            21.0 * s,
                            color(0xffffff),
                            false,
                            true,
                            body,
                        );
                        self.hit_rects.push((hit, intersect(cr, body)));
                    }
                    let foot_w = pw - pad * 2.0;
                    let half_w = (foot_w - 6.0 * s) * 0.5;
                    let foot_y = y_cur + std_h + 8.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::OpenEmojiPicker(Some(msg_id)),
                        Rect::new(pop.x + pad, foot_y, half_w, foot_h),
                        "More Emojis",
                        11.0 * s,
                        false,
                        body,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::OpenEmojiManager,
                        Rect::new(pop.x + pad + half_w + 6.0 * s, foot_y, half_w, foot_h),
                        "+ Custom",
                        11.0 * s,
                        false,
                        body,
                    );
                }

                // Real GPU offscreen-rendered minimap (Tau architecture: baked per-row textures).
                if let Some(g) = MinimapGeometry::compute(body, self.scroll_y, max_scroll, s) {
                    layer.above();
                    let clip = intersect(body, g.track);
                    layer.rect(g.track, color(0x0b1016), clip);
                    const MAX_SLICE_H: u32 = 1024;
                    let tex_w = (g.track.width * 2.0).round().clamp(144.0, 320.0) as u32;
                    let tex_scale = tex_w as f32 / row_w.max(1.0);
                    let scrolling = self.body_scroll.active() || self.minimap.active();
                    let mut bake_budget: usize = if scrolling { 1 } else { 4 };
                    let mut pending_bake = false;

                    for (msg, lay) in messages.iter().zip(&layouts) {
                        let y0 = g.track.y + lay.doc_y * g.scale_y - g.map_scroll;
                        let h = lay.row_h * g.scale_y;
                        if y0 + h <= clip.y || y0 >= clip.y + clip.height {
                            continue;
                        }
                        let mut att_stamp: u64 = 0;
                        for (i, att) in msg.attachments.iter().enumerate() {
                            let bit = 1u64 << (i.min(20) * 3);
                            if self.renderer.image_size(&att.id).is_some() {
                                att_stamp |= bit;
                            }
                            if self.text_previews.contains_key(&att.id) {
                                att_stamp |= bit << 1;
                            }
                            if self.expanded_previews.contains(&att.id) {
                                att_stamp |= bit << 2;
                            }
                        }
                        let row_tex_h = ((lay.row_h * tex_scale).ceil() as u32).max(2);
                        let tiles = row_tex_h.div_ceil(MAX_SLICE_H);
                        let react_total: usize =
                            msg.reactions.iter().map(|r| r.member_ids.len()).sum();
                        let emoji_count = self.custom_emojis.len();
                        let tr_len = if self.store.translate.enabled {
                            self.translator
                                .get(&msg.id, msg.edited_at)
                                .map_or(0, str::len)
                        } else {
                            0
                        };
                        let tile_key = |t: u32| {
                            format!(
                                "mini/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{tex_w}/{t}",
                                msg.id,
                                msg.edited_at.unwrap_or(0),
                                msg.body.len(),
                                tr_len,
                                msg.reactions.len(),
                                react_total,
                                emoji_count,
                                lay.grouped as u8,
                                lay.av_top_rel.map(f32::to_bits).unwrap_or(0),
                                att_stamp,
                                row_w.to_bits(),
                                s.to_bits(),
                                chat_scale.to_bits(),
                            )
                        };

                        let all_cached = (0..tiles).all(|t| self.renderer.touch_minimap(&tile_key(t)));
                        if all_cached {
                            for t in 0..tiles {
                                let tile_tex_h = (row_tex_h - t * MAX_SLICE_H).min(MAX_SLICE_H);
                                let slice_top = (t * MAX_SLICE_H) as f32 / tex_scale;
                                let slice_h = (lay.row_h - slice_top)
                                    .min(tile_tex_h as f32 / tex_scale)
                                    .max(0.0);
                                let rect = Rect::new(
                                    g.track.x,
                                    y0 + slice_top * g.scale_y,
                                    g.track.width,
                                    (slice_h * g.scale_y).max(1.0),
                                );
                                layer.image(tile_key(t), rect, intersect(rect, clip));
                            }
                            continue;
                        }

                        if bake_budget > 0 {
                            for t in 0..tiles {
                                let tile_tex_h = (row_tex_h - t * MAX_SLICE_H).min(MAX_SLICE_H);
                                let slice_top = (t * MAX_SLICE_H) as f32 / tex_scale;
                                let slice_h = (lay.row_h - slice_top)
                                    .min(tile_tex_h as f32 / tex_scale)
                                    .max(1.0);
                                let mut tile_layer = Layer::default();
                                self.paint_message_row(
                                    &mut tile_layer,
                                    msg,
                                    &by_id,
                                    Rect::new(0.0, -slice_top, row_w, lay.row_h),
                                    Rect::new(0.0, 0.0, row_w, slice_h),
                                    s,
                                    gutter_w,
                                    avatar_d,
                                    font_px,
                                    lay.grouped,
                                    lay.av_top_rel,
                                    lay.is_self,
                                    lay.is_bot,
                                    lay.has_reply,
                                    &self_id,
                                    false,
                                    true,
                                );
                                let k = tile_key(t);
                                self.renderer.render_to_minimap(
                                    ctx,
                                    k.clone(),
                                    row_w,
                                    slice_h,
                                    tex_w,
                                    tile_tex_h,
                                    &tile_layer,
                                );
                                let rect = Rect::new(
                                    g.track.x,
                                    y0 + slice_top * g.scale_y,
                                    g.track.width,
                                    (slice_h * g.scale_y).max(1.0),
                                );
                                layer.image(k, rect, intersect(rect, clip));
                            }
                            bake_budget -= 1;
                        } else {
                            let fill = if lay.is_self {
                                color_alpha(0x1b2b3f, 0.85)
                            } else {
                                color_alpha(0x131b24, 0.80)
                            };
                            layer.rect(Rect::new(g.track.x, y0, g.track.width, h.max(2.0)), fill, clip);
                            pending_bake = true;
                        }
                    }
                    if pending_bake {
                        ctx.request_redraw();
                    }

                    // Minimap viewport slider + left hairline (Tau styling)
                    layer.above();
                    let dragging = self.minimap.drag.is_some();
                    let hovered = contains(g.track, self.cursor);
                    layer.rect(Rect::new(g.track.x, clip.y, s.max(1.0), clip.height), color(0x222c3c), clip);
                    let slider_fill = if dragging {
                        color_alpha(0x67d4ff, 0.24)
                    } else if hovered {
                        color_alpha(0x94a3b8, 0.20)
                    } else {
                        color_alpha(0x94a3b8, 0.12)
                    };
                    let edge_col = if dragging {
                        color_alpha(0x67d4ff, 0.92)
                    } else if hovered {
                        color_alpha(0x67d4ff, 0.68)
                    } else {
                        color_alpha(0x94a3b8, 0.42)
                    };
                    layer.rect(g.slider, slider_fill, clip);
                    layer.rect(
                        Rect::new(g.slider.x, g.slider.y, (2.0 * s).max(1.0), g.slider.height),
                        edge_col,
                        clip,
                    );
                    let hairline = s.max(1.0);
                    layer.rect(
                        Rect::new(g.slider.x, g.slider.y, g.slider.width, hairline),
                        color_alpha(0x94a3b8, 0.28),
                        clip,
                    );
                    layer.rect(
                        Rect::new(g.slider.x, g.slider.y + g.slider.height - hairline, g.slider.width, hairline),
                        color_alpha(0x94a3b8, 0.28),
                        clip,
                    );
                }
            }

            // Middle-button autoscroll anchor badge (Tau/Windows style)
            if let Some(auto) = &self.autoscroll {
                layer.above();
                let a = auto.anchor;
                let radius = 13.5 * s;
                layer.rounded(
                    Rect::new(a.x - radius, a.y - radius, radius * 2.0, radius * 2.0),
                    [radius; 4],
                    color(0x67d4ff),
                    body,
                );
                let ir = radius - 2.0 * s;
                layer.rounded(
                    Rect::new(a.x - ir, a.y - ir, ir * 2.0, ir * 2.0),
                    [ir; 4],
                    color(0x161f2b),
                    body,
                );
                let isz = 18.0 * s;
                layer.icon(
                    Icon::Autoscroll,
                    0x67d4ff,
                    Rect::new(a.x - isz * 0.5, a.y - isz * 0.5, isz, isz),
                    body,
                );
            }
        }

        // 4. Composer bar (typing indicator + reply/edit banner + pending attachments + input)
        if layout.composer.height > 0.0 {
            layer.rect(layout.composer, color(0x121720), layout.screen);
            layer.rect(
                Rect::new(layout.composer.x, layout.composer.y, layout.composer.width, 1.0),
                color(0x232c3b),
                layout.screen,
            );
            let mut cy = layout.composer.y + 8.0 * s;
            if !active_typers.is_empty() {
                let text = if active_typers.len() == 1 {
                    format!("{} is typing...", active_typers[0])
                } else {
                    format!("{} are typing...", active_typers.join(", "))
                };
                self.renderer.centered_label(
                    &mut layer,
                    &text,
                    Rect::new(layout.composer.x + 16.0 * s, cy, layout.composer.width - 32.0 * s, 16.0 * s),
                    11.0 * s,
                    color(0x7ca7cc),
                    false,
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
                self.renderer.centered_label(
                    &mut layer,
                    &banner_text,
                    Rect::new(layout.composer.x + 16.0 * s, cy, layout.composer.width - 100.0 * s, 20.0 * s),
                    11.5 * s,
                    color(0x88c8f5),
                    true,
                    false,
                    layout.composer,
                );
                let cancel_r = Rect::new(
                    layout.composer.x + layout.composer.width - 74.0 * s,
                    cy,
                    60.0 * s,
                    20.0 * s,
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
                let tile_h = if pending_has_img { 46.0 * s } else { 22.0 * s };
                for (i, att) in self.pending_attachments.clone().iter().enumerate() {
                    if att.is_image()
                        && let Some(sz) = self.renderer.image_size(&att.id)
                    {
                        let r = Rect::new(cx, cy, tile_h, tile_h);
                        layer.image_cover(att.id.clone(), r, sz, [6.0 * s; 4], layout.composer);
                        let badge = Rect::new(r.x + r.width - 16.0 * s, r.y + 2.0 * s, 14.0 * s, 14.0 * s);
                        layer.rounded(badge, [7.0 * s; 4], color_alpha(0x0c1118, 0.85), layout.composer);
                        self.renderer.centered_label(
                            &mut layer,
                            "x",
                            badge,
                            9.5 * s,
                            color(0xeef5ff),
                            true,
                            true,
                            layout.composer,
                        );
                        self.hit_rects.push((Hit::RemovePendingAttachment(i), r));
                        cx += tile_h + 8.0 * s;
                    } else {
                        let chip_text = format!("{} [x]", att.filename);
                        let w = self.renderer.measure_text(&chip_text, 11.5 * s, false).x + 14.0 * s;
                        let r = Rect::new(cx, cy + (tile_h - 22.0 * s) * 0.5, w, 22.0 * s);
                        layer.rounded(r, [6.0 * s; 4], color(0x203245), layout.composer);
                        self.renderer.centered_label(
                            &mut layer,
                            &chip_text,
                            r,
                            11.5 * s,
                            color(0xcfe4fa),
                            false,
                            true,
                            layout.composer,
                        );
                        self.hit_rects.push((Hit::RemovePendingAttachment(i), r));
                        cx += w + 8.0 * s;
                    }
                }
                cy += tile_h + 6.0 * s;
            }
            let row_h = (layout.composer.y + layout.composer.height - cy - 12.0 * s).max(38.0 * s);
            let btn_h = 38.0 * s;
            let btn_y = cy + (row_h - btn_h).max(0.0);
            let attach_rect = Rect::new(layout.composer.x + 14.0 * s, btn_y, btn_h, btn_h);
            self.paint_icon_button(
                &mut layer,
                Hit::AttachFile,
                attach_rect,
                Icon::Attach,
                20.0 * s,
                true,
                false,
                false,
                false,
                layout.composer,
            );

            let emoji_rect = Rect::new(
                attach_rect.x + attach_rect.width + 6.0 * s,
                btn_y,
                btn_h,
                btn_h,
            );
            self.paint_icon_button(
                &mut layer,
                Hit::OpenEmojiPicker(None),
                emoji_rect,
                Icon::Smile,
                19.0 * s,
                true,
                false,
                false,
                false,
                layout.composer,
            );

            let send_w = 42.0 * s;
            let send_rect = Rect::new(
                layout.composer.x + layout.composer.width - send_w - 14.0 * s,
                btn_y,
                send_w,
                btn_h,
            );
            let field_x = emoji_rect.x + emoji_rect.width + 8.0 * s;
            let field_w = (send_rect.x - field_x - 10.0 * s).max(60.0);
            let field_rect = Rect::new(field_x, cy, field_w, row_h);
            let can_send =
                !self.composer.text.trim().is_empty() || !self.pending_attachments.is_empty();
            self.composer.draw(
                &mut self.renderer,
                &mut layer,
                field_rect,
                13.5 * s * chat_scale,
                app_focused && self.modal.is_none() && self.focus == Focus::Composer,
                "Message (Markdown, :emoji:, Shift+Enter newline)...",
                layout.composer,
            );
            self.hit_rects
                .push((Hit::Composer, intersect(field_rect, layout.composer)));
            self.paint_icon_button(
                &mut layer,
                Hit::SendMessage,
                send_rect,
                Icon::Send,
                18.0 * s,
                can_send,
                true,
                false,
                false,
                layout.composer,
            );

            // Floating :emoji: autocomplete above the composer while typing a shortcode.
            if let Some((_, query)) = self.composer_emoji_prefix() {
                let matches = self.composer_emoji_matches(&query);
                if !matches.is_empty() {
                    layer.above();
                    let item_h = 34.0 * s;
                    let pad = 6.0 * s;
                    let pop_w = (260.0 * s).min(field_w);
                    let pop_h = pad * 2.0 + matches.len() as f32 * item_h;
                    let pop = Rect::new(
                        field_x,
                        (layout.composer.y - pop_h - 6.0 * s)
                            .max(layout.header.y + layout.header.height + 4.0 * s),
                        pop_w,
                        pop_h,
                    );
                    layer.rounded(pop, [10.0 * s; 4], color(0x30425a), layout.screen);
                    layer.rounded(
                        Rect::new(pop.x + 1.0, pop.y + 1.0, pop.width - 2.0, pop.height - 2.0),
                        [9.0 * s; 4],
                        color(0x131a26),
                        layout.screen,
                    );
                    for (i, item) in matches.into_iter().enumerate() {
                        let rr = Rect::new(
                            pop.x + pad,
                            pop.y + pad + i as f32 * item_h,
                            pop.width - pad * 2.0,
                            item_h,
                        );
                        let (hit, em_name, att_opt, glyph_opt) = match item {
                            EmojiMatch::Custom {
                                name,
                                attachment_id,
                            } => (
                                Hit::InsertEmojiShortcode(name.clone()),
                                name,
                                Some(attachment_id),
                                None,
                            ),
                            EmojiMatch::Standard { name, glyph } => (
                                Hit::InsertUnicodeEmoji(glyph.into()),
                                name.to_owned(),
                                None,
                                Some(glyph),
                            ),
                        };
                        if i == 0 || self.controls.is_hovered(&hit) {
                            layer.rounded(
                                rr,
                                [6.0 * s; 4],
                                color(if self.controls.is_hovered(&hit) {
                                    0x25374e
                                } else {
                                    0x1c2736
                                }),
                                layout.screen,
                            );
                        }
                        let icon_sz = 22.0 * s;
                        let icon_r = Rect::new(
                            rr.x + 6.0 * s,
                            rr.y + (rr.height - icon_sz) * 0.5,
                            icon_sz,
                            icon_sz,
                        );
                        if let Some(att_id) = att_opt {
                            if let Some(sz) = self.renderer.image_size(&att_id) {
                                layer.image_contain(att_id, icon_r, sz, [3.0 * s; 4], layout.screen);
                            } else {
                                layer.rounded(icon_r, [4.0 * s; 4], color(0x253041), layout.screen);
                            }
                        } else if let Some(glyph) = glyph_opt {
                            self.renderer.centered_label(
                                &mut layer,
                                glyph,
                                icon_r,
                                18.0 * s,
                                color(0xffffff),
                                false,
                                true,
                                layout.screen,
                            );
                        }
                        let label = format!(":{em_name}:");
                        self.renderer.centered_label_fit(
                            &mut layer,
                            &label,
                            Rect::new(
                                icon_r.x + icon_r.width + 8.0 * s,
                                rr.y,
                                rr.width - icon_sz - 20.0 * s,
                                rr.height,
                            ),
                            13.0 * s,
                            color(0xe4effc),
                            false,
                            false,
                            layout.screen,
                        );
                        self.hit_rects.push((hit, rr));
                    }
                }
            } else if let Some((_, query)) = self.composer_mention_prefix() {
                let matches = self.composer_mention_matches(&query);
                if !matches.is_empty() {
                    layer.above();
                    let item_h = 34.0 * s;
                    let pad = 6.0 * s;
                    let pop_w = (260.0 * s).min(field_w);
                    let pop_h = pad * 2.0 + matches.len() as f32 * item_h;
                    let pop = Rect::new(
                        field_x,
                        (layout.composer.y - pop_h - 6.0 * s)
                            .max(layout.header.y + layout.header.height + 4.0 * s),
                        pop_w,
                        pop_h,
                    );
                    layer.rounded(pop, [10.0 * s; 4], color(0x30425a), layout.screen);
                    layer.rounded(
                        Rect::new(pop.x + 1.0, pop.y + 1.0, pop.width - 2.0, pop.height - 2.0),
                        [9.0 * s; 4],
                        color(0x131a26),
                        layout.screen,
                    );
                    let mut mention_dots: Vec<Rect> = Vec::new();
                    for (i, member) in matches.into_iter().enumerate() {
                        let rr = Rect::new(
                            pop.x + pad,
                            pop.y + pad + i as f32 * item_h,
                            pop.width - pad * 2.0,
                            item_h,
                        );
                        let hit = Hit::InsertMention(member.handle.clone());
                        if i == 0 || self.controls.is_hovered(&hit) {
                            layer.rounded(
                                rr,
                                [6.0 * s; 4],
                                color(if self.controls.is_hovered(&hit) {
                                    0x25374e
                                } else {
                                    0x1c2736
                                }),
                                layout.screen,
                            );
                        }
                        let av_sz = 22.0 * s;
                        let av_r = Rect::new(
                            rr.x + 6.0 * s,
                            rr.y + (rr.height - av_sz) * 0.5,
                            av_sz,
                            av_sz,
                        );
                        let is_bot = member.kind == MemberKind::Bot;
                        self.paint_avatar(
                            &mut layer,
                            av_r,
                            &member.handle,
                            member.avatar_attachment_id.as_deref(),
                            is_bot,
                            10.5 * s,
                            layout.screen,
                        );
                        if self.online_members.contains(&member.id) {
                            let dot = 7.0 * s;
                            mention_dots.push(Rect::new(
                                av_r.x + av_r.width - dot + 1.0 * s,
                                av_r.y + av_r.height - dot + 1.0 * s,
                                dot,
                                dot,
                            ));
                        }
                        let label = format!("@{}", member.handle);
                        let badge_w = if is_bot { 36.0 * s } else { 0.0 };
                        self.renderer.centered_label_fit(
                            &mut layer,
                            &label,
                            Rect::new(
                                av_r.x + av_r.width + 8.0 * s,
                                rr.y,
                                (rr.width - av_sz - 18.0 * s - badge_w).max(20.0),
                                rr.height,
                            ),
                            13.0 * s,
                            color(0xe4effc),
                            false,
                            false,
                            layout.screen,
                        );
                        if is_bot {
                            let pill = Rect::new(
                                rr.x + rr.width - 34.0 * s,
                                rr.y + (rr.height - 16.0 * s) * 0.5,
                                28.0 * s,
                                16.0 * s,
                            );
                            layer.rounded(pill, [4.0 * s; 4], color(0x52429c), layout.screen);
                            self.renderer.centered_label(
                                &mut layer,
                                "BOT",
                                pill,
                                9.0 * s,
                                color(0xf0ebff),
                                true,
                                true,
                                layout.screen,
                            );
                        }
                        self.hit_rects.push((hit, rr));
                    }
                    if !mention_dots.is_empty() {
                        layer.above();
                        let dpad = 1.5 * s;
                        for dr in mention_dots {
                            let ring = Rect::new(
                                dr.x - dpad,
                                dr.y - dpad,
                                dr.width + dpad * 2.0,
                                dr.height + dpad * 2.0,
                            );
                            layer.rounded(ring, [ring.width * 0.5; 4], color(0x131a26), layout.screen);
                            layer.rounded(dr, [dr.width * 0.5; 4], color(0x3ee080), layout.screen);
                        }
                    }
                }
            }
        }

        // 5. Sidebar (Channels + Forums + Voice + Members + Voice Bar + Pair footer)
        if layout.sidebar.width > 0.0 {
            if layout.compact {
                layer.above();
                layer.rect(layout.screen, color_alpha(0x060a10, 0.52), layout.screen);
            }
            let sb = layout.sidebar;
            layer.rect(sb, color(0x131821), layout.screen);
            layer.rect(
                Rect::new(sb.x + sb.width - 1.0, sb.y, 1.0, sb.height),
                color(0x232c3b),
                layout.screen,
            );

            let srv_title = if !self.server_name.trim().is_empty() {
                self.server_name.clone()
            } else {
                self.store
                    .active_profile()
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Vibecord".into())
            };
            let has_conn = self.store.active_profile().is_some() || self.connected;
            let title_max_w = sb.width - if has_conn { 44.0 * s } else { 28.0 * s };
            let title_measured = self.renderer.measure_text(&srv_title, 15.0 * s, true).x;
            self.renderer.centered_label_fit(
                &mut layer,
                &srv_title,
                Rect::new(sb.x + 14.0 * s, sb.y + 6.0 * s, title_max_w.max(30.0), 22.0 * s),
                15.0 * s,
                color(0xeef4fc),
                true,
                false,
                sb,
            );
            if has_conn {
                let (dot_col, tip) = conn_dot_info(&self.conn_state, self.ping_rtt_ms);
                let dot_d = 9.0 * s;
                let hit_sz = 20.0 * s;
                let dot_cx = (sb.x + 14.0 * s + title_measured.min(title_max_w) + 12.0 * s)
                    .min(sb.x + sb.width - 14.0 * s - dot_d * 0.5);
                let dot_cy = sb.y + 6.0 * s + 11.0 * s;
                layer.rounded(
                    Rect::new(dot_cx - dot_d * 0.5, dot_cy - dot_d * 0.5, dot_d, dot_d),
                    [dot_d * 0.5; 4],
                    color(dot_col),
                    sb,
                );
                let hit_r = intersect(
                    Rect::new(dot_cx - hit_sz * 0.5, dot_cy - hit_sz * 0.5, hit_sz, hit_sz),
                    sb,
                );
                if self.controls.is_hovered(&Hit::ConnStatus) {
                    self.hovered_status_tooltip = Some((hit_r, tip));
                }
                self.hit_rects.push((Hit::ConnStatus, hit_r));
            }
            match self.updater.state().clone() {
                UpdateState::Idle => {
                    let ver_rect = Rect::new(
                        sb.x + 14.0 * s,
                        sb.y + 27.0 * s,
                        sb.width - 28.0 * s,
                        16.0 * s,
                    );
                    let hov = self.controls.is_hovered(&Hit::CheckUpdate);
                    self.renderer.centered_label(
                        &mut layer,
                        concat!("Vibecord v", env!("CARGO_PKG_VERSION")),
                        ver_rect,
                        10.5 * s,
                        color(if hov { 0x9ab0c9 } else { 0x6d7d94 }),
                        false,
                        false,
                        sb,
                    );
                    self.hit_rects.push((Hit::CheckUpdate, intersect(ver_rect, sb)));
                }
                UpdateState::Available(info) => {
                    let cur_lbl = concat!("v", env!("CARGO_PKG_VERSION"));
                    let cur_w = self.renderer.measure_text(cur_lbl, 10.5 * s, false).x;
                    self.renderer.centered_label(
                        &mut layer,
                        cur_lbl,
                        Rect::new(sb.x + 14.0 * s, sb.y + 27.0 * s, cur_w + 4.0 * s, 16.0 * s),
                        10.5 * s,
                        color(0x6d7d94),
                        false,
                        false,
                        sb,
                    );
                    let upd_label = if cfg!(target_arch = "wasm32") {
                        format!("Refresh v{}", info.version)
                    } else {
                        format!("Update v{}", info.version)
                    };
                    let pill_x = sb.x + 14.0 * s + cur_w + 8.0 * s;
                    let pill_max_w = (sb.x + sb.width - 10.0 * s - pill_x).max(40.0 * s);
                    let pill_w = (self.renderer.measure_text(&upd_label, 10.0 * s, true).x + 12.0 * s)
                        .min(pill_max_w);
                    let pill_h = 16.0 * s;
                    let ur = Rect::new(pill_x, sb.y + 27.0 * s, pill_w, pill_h);
                    let hit = Hit::TriggerUpdate;
                    let hov = self.controls.is_hovered(&hit);
                    layer.rounded(
                        ur,
                        [8.0 * s; 4],
                        color(if hov { 0x57eb95 } else { 0x35b86e }),
                        sb,
                    );
                    layer.rounded(
                        Rect::new(ur.x + 1.0, ur.y + 1.0, ur.width - 2.0, ur.height - 2.0),
                        [7.0 * s; 4],
                        color(if hov { 0x1d4f34 } else { 0x143b27 }),
                        sb,
                    );
                    self.renderer.centered_label_fit(
                        &mut layer,
                        &upd_label,
                        Rect::new(ur.x + 4.0 * s, ur.y, (ur.width - 8.0 * s).max(16.0), ur.height),
                        10.0 * s,
                        color(0xc8ffe0),
                        true,
                        true,
                        intersect(ur, sb),
                    );
                    self.hit_rects.push((hit, intersect(ur, sb)));
                }
                UpdateState::Downloading { pct, .. } => {
                    let cur_lbl = concat!("v", env!("CARGO_PKG_VERSION"));
                    let cur_w = self.renderer.measure_text(cur_lbl, 10.5 * s, false).x;
                    self.renderer.centered_label(
                        &mut layer,
                        cur_lbl,
                        Rect::new(sb.x + 14.0 * s, sb.y + 27.0 * s, cur_w + 4.0 * s, 16.0 * s),
                        10.5 * s,
                        color(0x6d7d94),
                        false,
                        false,
                        sb,
                    );
                    let upd_label = format!("Updating {pct}%");
                    let pill_x = sb.x + 14.0 * s + cur_w + 8.0 * s;
                    let pill_max_w = (sb.x + sb.width - 10.0 * s - pill_x).max(40.0 * s);
                    let pill_w = (self.renderer.measure_text(&upd_label, 10.0 * s, true).x + 12.0 * s)
                        .min(pill_max_w);
                    let ur = Rect::new(pill_x, sb.y + 27.0 * s, pill_w, 16.0 * s);
                    layer.rounded(ur, [8.0 * s; 4], color(0x3b8ec2), sb);
                    layer.rounded(
                        Rect::new(ur.x + 1.0, ur.y + 1.0, ur.width - 2.0, ur.height - 2.0),
                        [7.0 * s; 4],
                        color(0x16364d),
                        sb,
                    );
                    self.renderer.centered_label_fit(
                        &mut layer,
                        &upd_label,
                        Rect::new(ur.x + 4.0 * s, ur.y, (ur.width - 8.0 * s).max(16.0), ur.height),
                        10.0 * s,
                        color(0xd8f3ff),
                        true,
                        true,
                        intersect(ur, sb),
                    );
                }
            }
            layer.rect(
                Rect::new(sb.x, sb.y + 47.0 * s, sb.width, 1.0),
                color(0x232c3b),
                sb,
            );

            let voice_bar_h = if self.active_voice_channel_id.is_some() {
                68.0 * s
            } else {
                0.0
            };
            let bottom_bar_h = 54.0 * s;
            let footer_h = bottom_bar_h + voice_bar_h;
            let list_clip = Rect::new(
                sb.x,
                sb.y + 48.0 * s,
                sb.width,
                (sb.height - 48.0 * s - footer_h).max(1.0),
            );
            let mut y = list_clip.y + 10.0 * s - self.sidebar_scroll;

            // Text channels
            self.renderer.centered_label(
                &mut layer,
                "TEXT CHANNELS",
                Rect::new(sb.x + 14.0 * s, y, sb.width - 28.0 * s, 18.0 * s),
                10.5 * s,
                color(0x6d7d94),
                true,
                false,
                list_clip,
            );
            y += 20.0 * s;

            let channels_clone = self.channels.clone();
            let isz = 15.0 * s;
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
                let r_clip = intersect(r, list_clip);
                layer.icon(
                    Icon::Hash,
                    if active || unread > 0 { 0xb5c9e0 } else { 0x6f7f96 },
                    Rect::new(r.x + 9.0 * s, r.y + (r.height - isz) * 0.5, isz, isz),
                    r_clip,
                );
                self.renderer.centered_label(
                    &mut layer,
                    &ch.name,
                    Rect::new(r.x + 30.0 * s, r.y, r.width - 60.0 * s, r.height),
                    13.5 * s,
                    color(if active || unread > 0 { 0xf0f6ff } else { 0x9aa9be }),
                    active || unread > 0,
                    false,
                    r_clip,
                );
                if mentions > 0 || unread > 0 {
                    let badge = if mentions > 0 {
                        format!("@{mentions}")
                    } else {
                        unread.to_string()
                    };
                    let bw = self.renderer.measure_text(&badge, 10.5 * s, true).x + 12.0 * s;
                    let bh = 18.0 * s;
                    let br = Rect::new(
                        r.x + r.width - bw - 6.0 * s,
                        r.y + (r.height - bh) * 0.5,
                        bw,
                        bh,
                    );
                    layer.rounded(
                        br,
                        [9.0 * s; 4],
                        color(if mentions > 0 { 0xc94f5d } else { 0x2a6994 }),
                        list_clip,
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        &badge,
                        br,
                        10.5 * s,
                        color(0xffffff),
                        true,
                        true,
                        list_clip,
                    );
                }
                self.hit_rects.push((hit, r_clip));
                y += 33.0 * s;
            }

            // Forum channels
            y += 10.0 * s;
            self.renderer.centered_label(
                &mut layer,
                "FORUMS",
                Rect::new(sb.x + 14.0 * s, y, sb.width - 28.0 * s, 18.0 * s),
                10.5 * s,
                color(0x6d7d94),
                true,
                false,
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
                let r_clip = intersect(r, list_clip);
                layer.icon(
                    Icon::Forum,
                    if active || unread > 0 { 0xb5c9e0 } else { 0x6f7f96 },
                    Rect::new(r.x + 9.0 * s, r.y + (r.height - isz) * 0.5, isz, isz),
                    r_clip,
                );
                self.renderer.centered_label(
                    &mut layer,
                    &ch.name,
                    Rect::new(r.x + 30.0 * s, r.y, r.width - 60.0 * s, r.height),
                    13.5 * s,
                    color(if active || unread > 0 { 0xf0f6ff } else { 0x9aa9be }),
                    active || unread > 0,
                    false,
                    r_clip,
                );
                if unread > 0 {
                    let badge = unread.to_string();
                    let bw = self.renderer.measure_text(&badge, 10.5 * s, true).x + 12.0 * s;
                    let bh = 18.0 * s;
                    let br = Rect::new(
                        r.x + r.width - bw - 6.0 * s,
                        r.y + (r.height - bh) * 0.5,
                        bw,
                        bh,
                    );
                    layer.rounded(br, [9.0 * s; 4], color(0x2a6994), list_clip);
                    self.renderer.centered_label(
                        &mut layer,
                        &badge,
                        br,
                        10.5 * s,
                        color(0xffffff),
                        true,
                        true,
                        list_clip,
                    );
                }
                self.hit_rects.push((hit, r_clip));
                y += 33.0 * s;
            }

            // Per-user Pinned Forum Posts + Recent Forum Activity
            let mut all_threads: Vec<Thread> = self
                .threads
                .values()
                .flat_map(|v| v.iter().cloned())
                .collect();
            all_threads.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
            let pinned_threads: Vec<Thread> = self
                .pinned_thread_ids
                .iter()
                .filter_map(|pid| all_threads.iter().find(|t| t.id == *pid).cloned())
                .collect();
            if !pinned_threads.is_empty() {
                y += 8.0 * s;
                self.renderer.centered_label(
                    &mut layer,
                    "PINNED POSTS",
                    Rect::new(sb.x + 14.0 * s, y, sb.width - 28.0 * s, 18.0 * s),
                    10.5 * s,
                    color(0x7bc9f0),
                    true,
                    false,
                    list_clip,
                );
                y += 20.0 * s;
                for th in &pinned_threads {
                    let r = Rect::new(sb.x + 8.0 * s, y, sb.width - 16.0 * s, 30.0 * s);
                    let active = self.active_thread_id.as_deref() == Some(th.id.as_str());
                    let hit = Hit::SidebarThread {
                        channel_id: th.channel_id.clone(),
                        thread_id: th.id.clone(),
                    };
                    let pin_hit = Hit::TogglePinThread(th.id.clone());
                    let hov = self.controls.is_hovered(&hit) || self.controls.is_hovered(&pin_hit);
                    if active || hov {
                        layer.rounded(
                            r,
                            [6.0 * s; 4],
                            color(if active { 0x223347 } else { 0x1b2330 }),
                            list_clip,
                        );
                    }
                    let r_clip = intersect(r, list_clip);
                    let thumb_d = 20.0 * s;
                    let tr = Rect::new(r.x + 7.0 * s, r.y + (r.height - thumb_d) * 0.5, thumb_d, thumb_d);
                    if let Some(tid) = &th.thumbnail_attachment_id
                        && let Some(sz) = self.renderer.image_size(tid)
                    {
                        layer.image_cover(tid.clone(), tr, sz, [4.0 * s; 4], r_clip);
                    } else {
                        layer.icon(
                            Icon::Pin,
                            if active { 0x7fd8ff } else { 0x6ba7cc },
                            Rect::new(r.x + 9.0 * s, r.y + (r.height - 13.0 * s) * 0.5, 13.0 * s, 13.0 * s),
                            r_clip,
                        );
                    }
                    self.renderer.centered_label(
                        &mut layer,
                        &th.title,
                        Rect::new(r.x + 31.0 * s, r.y, (r.width - 56.0 * s).max(20.0), r.height),
                        12.5 * s,
                        color(if active { 0xf0f6ff } else { 0xc3d4e8 }),
                        active,
                        false,
                        r_clip,
                    );
                    self.hit_rects.push((hit, r_clip));
                    if hov {
                        let pb = Rect::new(r.x + r.width - 22.0 * s, r.y + 5.0 * s, 20.0 * s, 20.0 * s);
                        self.paint_icon_button(
                            &mut layer,
                            pin_hit,
                            pb,
                            Icon::Close,
                            11.0 * s,
                            true,
                            false,
                            false,
                            false,
                            r_clip,
                        );
                    }
                    y += 32.0 * s;
                }
            }

            let recent_list: Vec<Thread> = all_threads
                .into_iter()
                .filter(|t| !self.pinned_thread_ids.iter().any(|pid| pid == &t.id))
                .take(5)
                .collect();
            if !recent_list.is_empty() {
                y += 8.0 * s;
                self.renderer.centered_label(
                    &mut layer,
                    "RECENT FORUM ACTIVITY",
                    Rect::new(sb.x + 14.0 * s, y, sb.width - 28.0 * s, 18.0 * s),
                    10.5 * s,
                    color(0x6d7d94),
                    true,
                    false,
                    list_clip,
                );
                y += 20.0 * s;
                for th in &recent_list {
                    let r = Rect::new(sb.x + 8.0 * s, y, sb.width - 16.0 * s, 32.0 * s);
                    let active = self.active_thread_id.as_deref() == Some(th.id.as_str());
                    let hit = Hit::SidebarThread {
                        channel_id: th.channel_id.clone(),
                        thread_id: th.id.clone(),
                    };
                    let pin_hit = Hit::TogglePinThread(th.id.clone());
                    let hov = self.controls.is_hovered(&hit) || self.controls.is_hovered(&pin_hit);
                    if active || hov {
                        layer.rounded(
                            r,
                            [6.0 * s; 4],
                            color(if active { 0x223347 } else { 0x1b2330 }),
                            list_clip,
                        );
                    }
                    let r_clip = intersect(r, list_clip);
                    let thumb_d = 22.0 * s;
                    let tr = Rect::new(r.x + 6.0 * s, r.y + (r.height - thumb_d) * 0.5, thumb_d, thumb_d);
                    if let Some(tid) = &th.thumbnail_attachment_id
                        && let Some(sz) = self.renderer.image_size(tid)
                    {
                        layer.image_cover(tid.clone(), tr, sz, [4.0 * s; 4], r_clip);
                    } else {
                        layer.icon(
                            Icon::Forum,
                            if active { 0xb5c9e0 } else { 0x62738a },
                            Rect::new(r.x + 9.0 * s, r.y + (r.height - 13.0 * s) * 0.5, 13.0 * s, 13.0 * s),
                            r_clip,
                        );
                    }
                    self.renderer.centered_label(
                        &mut layer,
                        &th.title,
                        Rect::new(r.x + 32.0 * s, r.y + 1.0 * s, (r.width - 56.0 * s).max(20.0), 17.0 * s),
                        12.0 * s,
                        color(if active { 0xf0f6ff } else { 0xa9bad0 }),
                        active,
                        false,
                        r_clip,
                    );
                    let replies = th.message_count.saturating_sub(1);
                    let sub = format!(
                        "{replies} {} · {}",
                        if replies == 1 { "reply" } else { "replies" },
                        fmt_ts(th.last_message_at)
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        &sub,
                        Rect::new(r.x + 32.0 * s, r.y + 17.0 * s, (r.width - 56.0 * s).max(20.0), 13.0 * s),
                        9.5 * s,
                        color(0x697b94),
                        false,
                        false,
                        r_clip,
                    );
                    self.hit_rects.push((hit, r_clip));
                    if hov {
                        let pb = Rect::new(r.x + r.width - 22.0 * s, r.y + 6.0 * s, 20.0 * s, 20.0 * s);
                        self.paint_icon_button(
                            &mut layer,
                            pin_hit,
                            pb,
                            Icon::Pin,
                            11.5 * s,
                            true,
                            false,
                            false,
                            false,
                            r_clip,
                        );
                    }
                    y += 34.0 * s;
                }
            }

            // Voice channels + live connected participants
            y += 10.0 * s;
            self.renderer.centered_label(
                &mut layer,
                "VOICE CHANNELS",
                Rect::new(sb.x + 14.0 * s, y, sb.width - 28.0 * s, 18.0 * s),
                10.5 * s,
                color(0x6d7d94),
                true,
                false,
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
                let r_clip = intersect(r, list_clip);
                layer.icon(
                    Icon::Speaker,
                    if in_voice { 0x7be8a8 } else { 0x6f7f96 },
                    Rect::new(r.x + 9.0 * s, r.y + (r.height - isz) * 0.5, isz, isz),
                    r_clip,
                );
                self.renderer.centered_label(
                    &mut layer,
                    &ch.name,
                    Rect::new(r.x + 30.0 * s, r.y, r.width - 36.0 * s, r.height),
                    13.5 * s,
                    color(if in_voice { 0x8ef0b5 } else { 0x9aa9be }),
                    in_voice,
                    false,
                    r_clip,
                );
                self.hit_rects.push((hit, r_clip));
                y += 32.0 * s;

                for vp in voice_parts.iter().filter(|p| p.channel_id == ch.id) {
                    let row = Rect::new(sb.x + 18.0 * s, y, sb.width - 26.0 * s, 28.0 * s);
                    let (name, avatar_id, is_bot) = match self.members.get(&vp.member_id) {
                        Some(m) => (
                            m.handle.clone(),
                            m.avatar_attachment_id.clone(),
                            m.kind == MemberKind::Bot,
                        ),
                        None => ("member".to_owned(), None, false),
                    };
                    let speaking = !vp.muted && self.speaking_devices.contains(&vp.device_id);
                    let row_clip = intersect(row, list_clip);
                    let watch_hit = vp.streaming.then(|| Hit::WatchStream {
                        channel_id: ch.id.clone(),
                        device_id: vp.device_id.clone(),
                    });
                    let watch_hov = watch_hit
                        .as_ref()
                        .is_some_and(|h| self.controls.is_hovered(h));
                    let watching = vp.streaming && self.watching_streams.contains(&vp.device_id);
                    if speaking {
                        layer.rounded(row, [6.0 * s; 4], color_alpha(0x3ee080, 0.10), row_clip);
                    } else if watch_hov {
                        layer.rounded(row, [6.0 * s; 4], color(0x1d2738), row_clip);
                    }
                    let av_d = 20.0 * s;
                    let av_r = Rect::new(
                        row.x + 4.0 * s,
                        row.y + (row.height - av_d) * 0.5,
                        av_d,
                        av_d,
                    );
                    if speaking {
                        let pad = 2.0 * s;
                        let ring = Rect::new(
                            av_r.x - pad,
                            av_r.y - pad,
                            av_r.width + pad * 2.0,
                            av_r.height + pad * 2.0,
                        );
                        layer.rounded(ring, [ring.width * 0.5; 4], color(0x3ee080), row_clip);
                    }
                    self.paint_avatar(
                        &mut layer,
                        av_r,
                        &name,
                        avatar_id.as_deref(),
                        is_bot,
                        10.0 * s,
                        row_clip,
                    );

                    // Right-aligned compact status icons (LIVE, Deafen, Mute)
                    let mut right_x = row.x + row.width - 4.0 * s;
                    let st_isz = 13.0 * s;
                    if vp.deafened {
                        right_x -= st_isz + 3.0 * s;
                        layer.icon(
                            Icon::HeadphonesOff,
                            0xeb7882,
                            Rect::new(right_x, row.y + (row.height - st_isz) * 0.5, st_isz, st_isz),
                            row_clip,
                        );
                    }
                    if vp.muted {
                        right_x -= st_isz + 3.0 * s;
                        layer.icon(
                            Icon::MicOff,
                            0xeb7882,
                            Rect::new(right_x, row.y + (row.height - st_isz) * 0.5, st_isz, st_isz),
                            row_clip,
                        );
                    }
                    if vp.streaming {
                        let (label, pill_w, bg) = if watching {
                            ("WATCH", 44.0 * s, if watch_hov { 0x2682a6 } else { 0x1d6887 })
                        } else if watch_hov {
                            ("WATCH", 44.0 * s, 0xdc495a)
                        } else {
                            ("LIVE", 34.0 * s, 0xc93b4b)
                        };
                        let live_h = 15.0 * s;
                        right_x -= pill_w + 4.0 * s;
                        let live_r = Rect::new(
                            right_x,
                            row.y + (row.height - live_h) * 0.5,
                            pill_w,
                            live_h,
                        );
                        layer.rounded(live_r, [4.0 * s; 4], color(bg), row_clip);
                        self.renderer.centered_label(
                            &mut layer,
                            label,
                            live_r,
                            9.0 * s,
                            color(0xffffff),
                            true,
                            true,
                            row_clip,
                        );
                    }
                    if let Some(hit) = watch_hit {
                        self.hit_rects.push((hit, row_clip));
                    }

                    let name_x = av_r.x + av_r.width + 8.0 * s;
                    self.renderer.centered_label_fit(
                        &mut layer,
                        &name,
                        Rect::new(name_x, row.y, (right_x - name_x - 4.0 * s).max(16.0), row.height),
                        12.5 * s,
                        color(if speaking {
                            0xeffbf4
                        } else if vp.streaming {
                            0xf5b378
                        } else {
                            0xc2d1e4
                        }),
                        speaking || vp.streaming,
                        false,
                        row_clip,
                    );
                    y += 28.0 * s;
                }
            }

            // Members
            y += 12.0 * s;
            self.renderer.centered_label(
                &mut layer,
                &format!("MEMBERS ({})", self.members.len()),
                Rect::new(sb.x + 14.0 * s, y, sb.width - 28.0 * s, 18.0 * s),
                10.5 * s,
                color(0x6d7d94),
                true,
                false,
                list_clip,
            );
            y += 20.0 * s;

            let mut sorted_members: Vec<Member> = self.members.values().cloned().collect();
            sorted_members.sort_by(|a, b| {
                let ao = self.online_members.contains(&a.id);
                let bo = self.online_members.contains(&b.id);
                bo.cmp(&ao).then_with(|| a.handle.cmp(&b.handle))
            });
            let mut member_dots: Vec<(Rect, u32)> = Vec::new();
            for m in sorted_members {
                let row = Rect::new(sb.x + 8.0 * s, y, sb.width - 16.0 * s, 26.0 * s);
                let hit = Hit::OpenMemberProfile(m.id.clone());
                if self.controls.is_hovered(&hit) {
                    layer.rounded(row, [6.0 * s; 4], color(0x1b2434), list_clip);
                }
                let inner_x = sb.x + 12.0 * s;
                let online = self.online_members.contains(&m.id);
                let av_d = 20.0 * s;
                let av_r = Rect::new(inner_x, row.y + (row.height - av_d) * 0.5, av_d, av_d);
                self.paint_avatar(
                    &mut layer,
                    av_r,
                    &m.handle,
                    m.avatar_attachment_id.as_deref(),
                    m.kind == MemberKind::Bot,
                    9.5 * s,
                    list_clip,
                );
                let d = 7.0 * s;
                member_dots.push((
                    Rect::new(av_r.x + av_d - d + 1.0, av_r.y + av_d - d + 1.0, d, d),
                    if online { 0x57c985 } else { 0x4d596b },
                ));
                let nw = self.renderer.centered_label(
                    &mut layer,
                    &m.handle,
                    Rect::new(inner_x + av_d + 8.0 * s, row.y, sb.width - 22.0 * s - av_d - 46.0 * s, row.height),
                    13.0 * s,
                    color(if online { 0xd8e4f2 } else { 0x6f7e94 }),
                    false,
                    false,
                    list_clip,
                );
                if m.kind == MemberKind::Bot {
                    let pill_h = 15.0 * s;
                    let pill = Rect::new(
                        inner_x + av_d + 8.0 * s + nw + 6.0 * s,
                        row.y + (row.height - pill_h) * 0.5,
                        30.0 * s,
                        pill_h,
                    );
                    layer.rounded(pill, [4.0 * s; 4], color(0x52429c), list_clip);
                    self.renderer.centered_label(
                        &mut layer,
                        "BOT",
                        pill,
                        9.0 * s,
                        color(0xf0ebff),
                        true,
                        true,
                        list_clip,
                    );
                }
                self.hit_rects.push((hit, intersect(row, list_clip)));
                y += 26.0 * s;
            }
            if !member_dots.is_empty() {
                layer.above();
                let pad = 1.5 * s;
                for (dr, hex) in member_dots {
                    let ring = Rect::new(
                        dr.x - pad,
                        dr.y - pad,
                        dr.width + pad * 2.0,
                        dr.height + pad * 2.0,
                    );
                    layer.rounded(ring, [ring.width * 0.5; 4], color(0x131924), list_clip);
                    layer.rounded(dr, [dr.width * 0.5; 4], color(hex), list_clip);
                }
            }
            let content_h = (y + self.sidebar_scroll - list_clip.y) + 12.0 * s;
            self.sidebar_max_scroll = (content_h - list_clip.height).max(0.0);
            self.sidebar_scroll = self.sidebar_scroll.clamp(0.0, self.sidebar_max_scroll);

            // Voice Connected Dock (icon buttons!) + Discord-style bottom-left User Dock
            let footer_top = sb.y + sb.height - footer_h;
            if let Some(vch_id) = self.active_voice_channel_id.clone() {
                let vbar = Rect::new(sb.x, footer_top, sb.width, voice_bar_h);
                layer.rect(vbar, color(0x111c19), sb);
                layer.rect(
                    Rect::new(vbar.x, vbar.y, vbar.width, 1.0),
                    color(0x244236),
                    sb,
                );
                let vname = self
                    .channels
                    .iter()
                    .find(|c| c.id == vch_id)
                    .map(|c| c.name.as_str())
                    .unwrap_or("voice");
                let self_speaking = !self.voice_muted
                    && self
                        .self_device_id
                        .as_deref()
                        .is_some_and(|id| self.speaking_devices.contains(id));
                let dot_d = 8.0 * s;
                layer.rounded(
                    Rect::new(vbar.x + 12.0 * s, vbar.y + 10.0 * s, dot_d, dot_d),
                    [dot_d * 0.5; 4],
                    color(if self.voice_muted {
                        0xeb7882
                    } else if self_speaking {
                        0x3ee080
                    } else {
                        0x3a6e53
                    }),
                    vbar,
                );
                self.renderer.centered_label_fit(
                    &mut layer,
                    &format!("Voice Connected · {vname}"),
                    Rect::new(vbar.x + 25.0 * s, vbar.y + 4.0 * s, vbar.width - 37.0 * s, 20.0 * s),
                    11.5 * s,
                    color(if self_speaking { 0x9cf7bf } else { 0x7be8a8 }),
                    true,
                    false,
                    vbar,
                );
                let bw = ((vbar.width - 32.0 * s) / 4.0).max(34.0 * s);
                let by = vbar.y + 30.0 * s;
                let bh = 28.0 * s;
                let mut bx = vbar.x + 10.0 * s;
                self.paint_icon_button(
                    &mut layer,
                    Hit::VoiceMute,
                    Rect::new(bx, by, bw, bh),
                    if self.voice_muted { Icon::MicOff } else { Icon::Mic },
                    16.0 * s,
                    true,
                    false,
                    self.voice_muted,
                    false,
                    vbar,
                );
                bx += bw + 4.0 * s;
                self.paint_icon_button(
                    &mut layer,
                    Hit::VoiceDeafen,
                    Rect::new(bx, by, bw, bh),
                    if self.voice_deafened {
                        Icon::HeadphonesOff
                    } else {
                        Icon::Headphones
                    },
                    16.0 * s,
                    true,
                    false,
                    self.voice_deafened,
                    false,
                    vbar,
                );
                bx += bw + 4.0 * s;
                self.paint_icon_button(
                    &mut layer,
                    Hit::VoiceShare,
                    Rect::new(bx, by, bw, bh),
                    Icon::Monitor,
                    16.0 * s,
                    true,
                    self.voice_streaming,
                    false,
                    false,
                    vbar,
                );
                bx += bw + 4.0 * s;
                self.paint_icon_button(
                    &mut layer,
                    Hit::VoiceLeave,
                    Rect::new(bx, by, bw, bh),
                    Icon::PhoneOff,
                    16.0 * s,
                    true,
                    false,
                    true,
                    false,
                    vbar,
                );
            }

            let footer = Rect::new(sb.x, sb.y + sb.height - bottom_bar_h, sb.width, bottom_bar_h);
            layer.rect(footer, color(0x0f131b), sb);
            layer.rect(
                Rect::new(footer.x, footer.y, footer.width, 1.0),
                color(0x1f2735),
                sb,
            );
            let my_handle = self
                .self_member
                .as_ref()
                .map(|m| m.handle.clone())
                .unwrap_or_else(|| "offline".into());
            let my_avatar = self
                .self_member
                .as_ref()
                .and_then(|m| m.avatar_attachment_id.clone());
            let av_d = 30.0 * s;
            let av_rect = Rect::new(
                footer.x + 10.0 * s,
                footer.y + (footer.height - av_d) * 0.5,
                av_d,
                av_d,
            );
            self.paint_avatar(
                &mut layer,
                av_rect,
                &my_handle,
                my_avatar.as_deref(),
                false,
                13.0 * s,
                footer,
            );
            let dot_d = 9.0 * s;
            let dot_r = Rect::new(
                av_rect.x + av_d - dot_d + 1.0,
                av_rect.y + av_d - dot_d + 1.0,
                dot_d,
                dot_d,
            );
            let pad = 1.5 * s;
            layer.above();
            layer.rounded(
                Rect::new(
                    dot_r.x - pad,
                    dot_r.y - pad,
                    dot_r.width + pad * 2.0,
                    dot_r.height + pad * 2.0,
                ),
                [(dot_d + pad * 2.0) * 0.5; 4],
                color(0x0f131b),
                footer,
            );
            layer.rounded(
                dot_r,
                [dot_d * 0.5; 4],
                color(if self.connected { 0x57c985 } else { 0x808c9e }),
                footer,
            );
            let gear_sz = 30.0 * s;
            let gear_rect = Rect::new(
                footer.x + footer.width - gear_sz - 10.0 * s,
                footer.y + (footer.height - gear_sz) * 0.5,
                gear_sz,
                gear_sz,
            );
            self.renderer.centered_label(
                &mut layer,
                &my_handle,
                Rect::new(
                    av_rect.x + av_d + 10.0 * s,
                    footer.y + 8.0 * s,
                    (gear_rect.x - av_rect.x - av_d - 16.0 * s).max(20.0),
                    20.0 * s,
                ),
                13.0 * s,
                color(0xe6eef8),
                true,
                false,
                footer,
            );
            self.renderer.centered_label(
                &mut layer,
                if self.connected { "Online" } else { "Offline" },
                Rect::new(
                    av_rect.x + av_d + 10.0 * s,
                    footer.y + 27.0 * s,
                    (gear_rect.x - av_rect.x - av_d - 16.0 * s).max(20.0),
                    16.0 * s,
                ),
                10.5 * s,
                color(0x7c8ea6),
                false,
                false,
                footer,
            );
            self.paint_icon_button(
                &mut layer,
                Hit::OpenSettings,
                gear_rect,
                Icon::Gear,
                17.0 * s,
                true,
                false,
                false,
                false,
                footer,
            );
        }

        if let Some((anchor, tip)) = self.hovered_status_tooltip.clone() {
            layer.above();
            let tip_px = 11.5 * s;
            let tw = (self.renderer.measure_text(&tip, tip_px, false).x + 18.0 * s)
                .min(layout.screen.width - 20.0 * s);
            let th = 26.0 * s;
            let tx = (anchor.x + anchor.width * 0.5 - tw * 0.5)
                .clamp(layout.screen.x + 8.0 * s, layout.screen.x + layout.screen.width - tw - 8.0 * s);
            let ty = (anchor.y + anchor.height + 4.0 * s)
                .min(layout.screen.y + layout.screen.height - th - 8.0 * s);
            let tr = Rect::new(tx, ty, tw, th);
            layer.rounded(tr, [7.0 * s; 4], color(0x2d3f57), layout.screen);
            layer.rounded(
                Rect::new(tr.x + 1.0, tr.y + 1.0, tr.width - 2.0, tr.height - 2.0),
                [6.0 * s; 4],
                color(0x0f1520),
                layout.screen,
            );
            self.renderer.centered_label(
                &mut layer,
                &tip,
                Rect::new(tr.x + 9.0 * s, tr.y, (tr.width - 18.0 * s).max(16.0), tr.height),
                tip_px,
                color(0xd8e8fa),
                false,
                false,
                layout.screen,
            );
        }

        // 6. Active modal overlay
        if let Some(mut modal) = self.modal.take() {
            layer.above();
            layer.rect(layout.screen, color_alpha(0x07090d, 0.72), layout.screen);
            self.hit_rects.push((Hit::ModalBackdrop, layout.screen));

            let cw = (420.0 * s).min(layout.screen.width - 32.0 * s);
            let ch = match &modal {
                Modal::ConnectInvite(JoinStep::Checking { .. } | JoinStep::Pairing { .. }) => {
                    120.0 * s
                }
                Modal::ConnectInvite(JoinStep::Rejected { .. }) => 184.0 * s,
                Modal::ConnectInvite(JoinStep::EnterInvite { mode, .. }) => {
                    if *mode == 0 {
                        252.0 * s
                    } else {
                        364.0 * s
                    }
                }
                Modal::ConnectInvite(JoinStep::ChooseHandle { .. }) => 306.0 * s,
                Modal::ConnectInvite(JoinStep::ResetPassphrase { .. }) => 242.0 * s,
                Modal::SetPassphrase { has_existing, .. } => {
                    if *has_existing {
                        330.0 * s
                    } else {
                        252.0 * s
                    }
                }
                Modal::Settings { tab, pair_info, .. } => {
                    let h = if *tab == 1 {
                        if cfg!(target_arch = "wasm32") {
                            220.0 * s
                        } else {
                            596.0 * s
                        }
                    } else if pair_info.is_some() {
                        708.0 * s
                    } else {
                        628.0 * s
                    };
                    h.min(layout.screen.height - 24.0 * s)
                }
                Modal::MemberProfile { member_id } => {
                    let bio_h = self
                        .members
                        .get(member_id)
                        .and_then(|m| m.bio.as_deref())
                        .filter(|b| !b.trim().is_empty())
                        .map(|b| {
                            let lines = ((b.chars().count() as f32 / 42.0).ceil()
                                + b.matches('\n').count() as f32)
                                .clamp(1.0, 8.0);
                            lines * 18.0 * s + 16.0 * s
                        })
                        .unwrap_or(32.0 * s);
                    (226.0 * s + bio_h).min(layout.screen.height - 24.0 * s)
                }
                Modal::Feedback { attachments, .. } => {
                    let h = if attachments.is_empty() {
                        286.0 * s
                    } else if attachments.iter().any(Attachment::is_image) {
                        404.0 * s
                    } else {
                        316.0 * s
                    };
                    h.min(layout.screen.height - 24.0 * s)
                }
                Modal::ConfirmUpload { has_preview, .. } => {
                    if *has_preview {
                        430.0 * s
                    } else {
                        260.0 * s
                    }
                }
                Modal::ConfirmDelete { .. } => 196.0 * s,
                Modal::AvatarCrop { .. } => (432.0 * s).min(layout.screen.height - 24.0 * s),
                Modal::EmojiManager { .. } => 520.0 * s.min((layout.screen.height - 40.0 * s) / 520.0),
            };
            let card = Rect::new(
                layout.screen.x + (layout.screen.width - cw) * 0.5,
                layout.screen.y + (layout.screen.height - ch) * 0.5,
                cw,
                ch,
            );
            layer.rounded(card, [12.0 * s; 4], color(0x19202b), layout.screen);
            self.hit_rects.push((Hit::ModalCard, card));

            let pad = 20.0 * s;
            let fw = card.width - pad * 2.0;
            let has_profile = self.store.active_profile().is_some();

            match &mut modal {
                Modal::ConnectInvite(step) => match step {
                    JoinStep::Checking { .. } => {
                        self.renderer.label(
                            &mut layer,
                            "Checking invite...",
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Connecting to server.",
                            Vec2::new(card.x + pad, card.y + 56.0 * s),
                            13.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                    }
                    JoinStep::Pairing {
                        server_name,
                        member_handle,
                    } => {
                        let title = if server_name.trim().is_empty() {
                            "Signing in...".to_owned()
                        } else {
                            format!("Joining {server_name}...")
                        };
                        self.renderer.label(
                            &mut layer,
                            &title,
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        let sub = member_handle
                            .as_deref()
                            .map(|h| format!("Restoring session for @{h}"))
                            .unwrap_or_else(|| "Redeeming single-use link...".into());
                        self.renderer.label(
                            &mut layer,
                            &sub,
                            Vec2::new(card.x + pad, card.y + 56.0 * s),
                            13.0 * s,
                            color(0x8c9cb3),
                            false,
                            card,
                        );
                    }
                    JoinStep::ChooseHandle {
                        server_name,
                        focused_field,
                        handle,
                        passphrase,
                        error,
                        busy,
                        ..
                    } => {
                        let title = if server_name.trim().is_empty() {
                            "Join Server".to_owned()
                        } else {
                            format!("Join {server_name}")
                        };
                        self.renderer.label(
                            &mut layer,
                            &title,
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Handle",
                            Vec2::new(card.x + pad, card.y + 52.0 * s),
                            12.0 * s,
                            color(0x9fb0c7),
                            false,
                            card,
                        );
                        let h_rect = Rect::new(card.x + pad, card.y + 72.0 * s, fw, 36.0 * s);
                        handle.draw(
                            &mut self.renderer,
                            &mut layer,
                            h_rect,
                            13.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 0,
                            "your_handle",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(0), h_rect));

                        self.renderer.label(
                            &mut layer,
                            "Passphrase  (optional — needed to sign in on other devices)",
                            Vec2::new(card.x + pad, card.y + 118.0 * s),
                            12.0 * s,
                            color(0x9fb0c7),
                            false,
                            card,
                        );
                        let p_rect = Rect::new(card.x + pad, card.y + 138.0 * s, fw, 36.0 * s);
                        passphrase.draw(
                            &mut self.renderer,
                            &mut layer,
                            p_rect,
                            13.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 1,
                            "min 8 characters (or set later in Settings)",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(1), p_rect));

                        if let Some(err) = error.as_deref() {
                            self.renderer.wrapped_text(
                                &mut layer,
                                err,
                                Vec2::new(card.x + pad, card.y + 184.0 * s),
                                fw,
                                12.0 * s,
                                color(0xeb7882),
                                false,
                                card,
                            );
                        } else {
                            self.renderer.label(
                                &mut layer,
                                "You can set or change your passphrase anytime in Settings.",
                                Vec2::new(card.x + pad, card.y + 186.0 * s),
                                11.5 * s,
                                color(0x7c8ca3),
                                false,
                                card,
                            );
                        }
                        let submit_label = if *busy {
                            "Redeeming..."
                        } else {
                            "Redeem & Join"
                        };
                        let can_submit = !*busy && !handle.text.trim().is_empty();
                        self.paint_button_styled(
                            &mut layer,
                            Hit::ModalSubmit,
                            Rect::new(
                                card.x + card.width - pad - 134.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                134.0 * s,
                                34.0 * s,
                            ),
                            submit_label,
                            13.5 * s,
                            can_submit,
                            true,
                            card,
                        );
                        if has_profile {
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
                    JoinStep::ResetPassphrase {
                        server_name,
                        member_handle,
                        passphrase,
                        error,
                        busy,
                        ..
                    } => {
                        let title = if server_name.trim().is_empty() {
                            format!("Recover @{member_handle}")
                        } else {
                            format!("Recover @{member_handle} on {server_name}")
                        };
                        self.renderer.label(
                            &mut layer,
                            &title,
                            Vec2::new(card.x + pad, card.y + pad),
                            16.5 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.label(
                            &mut layer,
                            "Choose a new passphrase (signs out old devices)",
                            Vec2::new(card.x + pad, card.y + 54.0 * s),
                            12.0 * s,
                            color(0x9fb0c7),
                            false,
                            card,
                        );
                        let p_rect = Rect::new(card.x + pad, card.y + 76.0 * s, fw, 38.0 * s);
                        passphrase.draw(
                            &mut self.renderer,
                            &mut layer,
                            p_rect,
                            14.0 * s,
                            app_focused && self.focus == Focus::ModalField,
                            "New passphrase (min 8 characters)",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(0), p_rect));
                        if let Some(err) = error.as_deref() {
                            self.renderer.wrapped_text(
                                &mut layer,
                                err,
                                Vec2::new(card.x + pad, card.y + 124.0 * s),
                                fw,
                                12.0 * s,
                                color(0xeb7882),
                                false,
                                card,
                            );
                        }
                        let submit_label = if *busy {
                            "Saving..."
                        } else {
                            "Reset & Sign In"
                        };
                        let can_submit = !*busy && passphrase.text.trim().chars().count() >= 8;
                        self.paint_button_styled(
                            &mut layer,
                            Hit::ModalSubmit,
                            Rect::new(
                                card.x + card.width - pad - 144.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                144.0 * s,
                                34.0 * s,
                            ),
                            submit_label,
                            13.0 * s,
                            can_submit,
                            true,
                            card,
                        );
                        if has_profile {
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
                    JoinStep::EnterInvite {
                        mode,
                        focused_field,
                        input,
                        server_url,
                        handle,
                        passphrase,
                        web_origin,
                        error,
                        busy,
                    } => {
                        self.renderer.label(
                            &mut layer,
                            "Connect to Vibecord",
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        let tab_y = card.y + 46.0 * s;
                        let tab_h = 28.0 * s;
                        let tab_w = 112.0 * s;
                        for (m_idx, m_label) in [(0u8, "Invite Link"), (1u8, "Sign In")] {
                            let tr = Rect::new(
                                card.x + pad + (m_idx as f32) * (tab_w + 8.0 * s),
                                tab_y,
                                tab_w,
                                tab_h,
                            );
                            let active = *mode == m_idx;
                            let hit = Hit::ConnectMode(m_idx);
                            let hov = self.controls.is_hovered(&hit);
                            layer.rounded(
                                tr,
                                [7.0 * s; 4],
                                color(if active { 0x3b8ec2 } else if hov { 0x31435c } else { 0x243042 }),
                                card,
                            );
                            layer.rounded(
                                Rect::new(tr.x + 1.0, tr.y + 1.0, tr.width - 2.0, tr.height - 2.0),
                                [6.0 * s; 4],
                                color(if active { 0x1b4563 } else if hov { 0x202d40 } else { 0x161e2b }),
                                card,
                            );
                            self.renderer.centered_label(
                                &mut layer,
                                m_label,
                                tr,
                                12.0 * s,
                                color(if active { 0xe6f7ff } else { 0x9ab0c9 }),
                                active,
                                true,
                                card,
                            );
                            self.hit_rects.push((hit, intersect(tr, card)));
                        }
                        let mut fy = tab_y + tab_h + 14.0 * s;
                        if *mode == 0 {
                            let label = if web_origin.is_some() {
                                "Invite link or code"
                            } else {
                                "Invite link"
                            };
                            let placeholder = if web_origin.is_some() {
                                "Paste invite link or code"
                            } else {
                                "https://server.example/invite/..."
                            };
                            self.renderer.label(
                                &mut layer,
                                label,
                                Vec2::new(card.x + pad, fy),
                                12.5 * s,
                                color(0x9fb0c7),
                                false,
                                card,
                            );
                            fy += 20.0 * s;
                            let field_rect = Rect::new(card.x + pad, fy, fw, 38.0 * s);
                            input.draw(
                                &mut self.renderer,
                                &mut layer,
                                field_rect,
                                14.0 * s,
                                app_focused && self.focus == Focus::ModalField,
                                placeholder,
                                card,
                            );
                            self.hit_rects.push((Hit::ModalField(0), field_rect));
                            fy += 46.0 * s;
                        } else {
                            self.renderer.label(
                                &mut layer,
                                "SERVER URL",
                                Vec2::new(card.x + pad, fy),
                                10.5 * s,
                                color(0x6d7d94),
                                true,
                                card,
                            );
                            fy += 16.0 * s;
                            let r1 = Rect::new(card.x + pad, fy, fw, 34.0 * s);
                            server_url.draw(
                                &mut self.renderer,
                                &mut layer,
                                r1,
                                13.0 * s,
                                app_focused && self.focus == Focus::ModalField && *focused_field == 1,
                                "https://pburke.dev/vibecord",
                                card,
                            );
                            self.hit_rects.push((Hit::ModalField(1), r1));
                            fy += 42.0 * s;

                            self.renderer.label(
                                &mut layer,
                                "HANDLE",
                                Vec2::new(card.x + pad, fy),
                                10.5 * s,
                                color(0x6d7d94),
                                true,
                                card,
                            );
                            fy += 16.0 * s;
                            let r2 = Rect::new(card.x + pad, fy, fw, 34.0 * s);
                            handle.draw(
                                &mut self.renderer,
                                &mut layer,
                                r2,
                                13.0 * s,
                                app_focused && self.focus == Focus::ModalField && *focused_field == 2,
                                "your_handle",
                                card,
                            );
                            self.hit_rects.push((Hit::ModalField(2), r2));
                            fy += 42.0 * s;

                            self.renderer.label(
                                &mut layer,
                                "PASSPHRASE",
                                Vec2::new(card.x + pad, fy),
                                10.5 * s,
                                color(0x6d7d94),
                                true,
                                card,
                            );
                            fy += 16.0 * s;
                            let r3 = Rect::new(card.x + pad, fy, fw, 34.0 * s);
                            passphrase.draw(
                                &mut self.renderer,
                                &mut layer,
                                r3,
                                13.0 * s,
                                app_focused && self.focus == Focus::ModalField && *focused_field == 3,
                                "Your passphrase",
                                card,
                            );
                            self.hit_rects.push((Hit::ModalField(3), r3));
                            fy += 42.0 * s;
                        }
                        if let Some(err) = error.as_deref() {
                            self.renderer.wrapped_text(
                                &mut layer,
                                err,
                                Vec2::new(card.x + pad, fy),
                                fw,
                                12.0 * s,
                                color(0xeb7882),
                                false,
                                card,
                            );
                        }
                        let (btn_label, can_go) = if *mode == 0 {
                            ("Continue", !input.text.trim().is_empty())
                        } else if *busy {
                            ("Signing in...", false)
                        } else {
                            (
                                "Sign In",
                                !server_url.text.trim().is_empty()
                                    && !handle.text.trim().is_empty()
                                    && !passphrase.text.trim().is_empty(),
                            )
                        };
                        self.paint_button_styled(
                            &mut layer,
                            Hit::ModalSubmit,
                            Rect::new(
                                card.x + card.width - pad - 116.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                116.0 * s,
                                34.0 * s,
                            ),
                            btn_label,
                            13.5 * s,
                            can_go,
                            true,
                            card,
                        );
                        if has_profile {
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
                    JoinStep::Rejected { message, .. } => {
                        self.renderer.label(
                            &mut layer,
                            "Invite unavailable",
                            Vec2::new(card.x + pad, card.y + pad),
                            17.0 * s,
                            color(0xeff5fc),
                            true,
                            card,
                        );
                        self.renderer.wrapped_text(
                            &mut layer,
                            message,
                            Vec2::new(card.x + pad, card.y + 56.0 * s),
                            fw,
                            13.0 * s,
                            color(0xeb7882),
                            false,
                            card,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::ModalSubmit,
                            Rect::new(
                                card.x + card.width - pad - 166.0 * s,
                                card.y + card.height - pad - 34.0 * s,
                                166.0 * s,
                                34.0 * s,
                            ),
                            "Use another invite",
                            13.0 * s,
                            true,
                            card,
                        );
                        if has_profile {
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
                },
                Modal::SetPassphrase {
                    has_existing,
                    prompted,
                    focused_field,
                    current,
                    next,
                    revoke_others,
                    error,
                    busy,
                } => {
                    let title = if *has_existing {
                        "Change Passphrase"
                    } else {
                        "Set a Passphrase"
                    };
                    self.renderer.label(
                        &mut layer,
                        title,
                        Vec2::new(card.x + pad, card.y + pad),
                        17.0 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );
                    let subtitle = if *has_existing {
                        "Use your passphrase to sign in on any device without an invite."
                    } else {
                        "You need a passphrase to sign in on another device without a new invite."
                    };
                    self.renderer.wrapped_text(
                        &mut layer,
                        subtitle,
                        Vec2::new(card.x + pad, card.y + 46.0 * s),
                        fw,
                        12.0 * s,
                        color(0x9fb0c7),
                        false,
                        card,
                    );
                    let mut py = card.y + 84.0 * s;
                    if *has_existing {
                        self.renderer.label(
                            &mut layer,
                            "CURRENT PASSPHRASE",
                            Vec2::new(card.x + pad, py),
                            10.5 * s,
                            color(0x6d7d94),
                            true,
                            card,
                        );
                        py += 16.0 * s;
                        let r0 = Rect::new(card.x + pad, py, fw, 36.0 * s);
                        current.draw(
                            &mut self.renderer,
                            &mut layer,
                            r0,
                            13.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 0,
                            "Current passphrase",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(0), r0));
                        py += 46.0 * s;
                    }
                    self.renderer.label(
                        &mut layer,
                        "NEW PASSPHRASE  (min 8 characters)",
                        Vec2::new(card.x + pad, py),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    py += 16.0 * s;
                    let next_idx = if *has_existing { 1 } else { 0 };
                    let r1 = Rect::new(card.x + pad, py, fw, 36.0 * s);
                    next.draw(
                        &mut self.renderer,
                        &mut layer,
                        r1,
                        13.5 * s,
                        app_focused && self.focus == Focus::ModalField && *focused_field == next_idx,
                        "Choose a memorable passphrase",
                        card,
                    );
                    self.hit_rects.push((Hit::ModalField(next_idx), r1));
                    py += 44.0 * s;
                    if *has_existing {
                        let tog_label = if *revoke_others {
                            "[x] Sign out other devices"
                        } else {
                            "[ ] Sign out other devices"
                        };
                        let tog_r = Rect::new(card.x + pad, py, 200.0 * s, 26.0 * s);
                        self.paint_button(
                            &mut layer,
                            Hit::ToggleRevokeOtherDevices,
                            tog_r,
                            tog_label,
                            11.5 * s,
                            *revoke_others,
                            card,
                        );
                        py += 32.0 * s;
                    }
                    if let Some(err) = error.as_deref() {
                        self.renderer.wrapped_text(
                            &mut layer,
                            err,
                            Vec2::new(card.x + pad, py),
                            fw,
                            12.0 * s,
                            color(0xeb7882),
                            false,
                            card,
                        );
                    }
                    let btn_y = card.y + card.height - pad - 34.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + pad, btn_y, 92.0 * s, 34.0 * s),
                        if *prompted { "Later" } else { "Cancel" },
                        13.0 * s,
                        false,
                        card,
                    );
                    let can_save = !*busy
                        && next.text.trim().chars().count() >= 8
                        && (!*has_existing || !current.text.trim().is_empty());
                    self.paint_button_styled(
                        &mut layer,
                        Hit::ModalSubmit,
                        Rect::new(
                            card.x + card.width - pad - 144.0 * s,
                            btn_y,
                            144.0 * s,
                            34.0 * s,
                        ),
                        if *busy {
                            "Saving..."
                        } else if *has_existing {
                            "Save Passphrase"
                        } else {
                            "Set Passphrase"
                        },
                        13.0 * s,
                        can_save,
                        true,
                        card,
                    );
                }
                Modal::Settings {
                    tab,
                    focused_field,
                    handle,
                    handle_status,
                    bio,
                    bio_status,
                    pair_info,
                    pair_status,
                    tr_base_url,
                    tr_api_key,
                    tr_model,
                    tr_target_lang,
                    tr_custom_headers,
                    tr_status,
                } => {
                    self.renderer.label(
                        &mut layer,
                        "Settings",
                        Vec2::new(card.x + pad, card.y + pad),
                        17.0 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );
                    let tab_y = card.y + 46.0 * s;
                    let tab_h = 28.0 * s;
                    let tab_w = 96.0 * s;
                    for (t_idx, t_label) in [(0u8, "General"), (1u8, "Translate")] {
                        let tr = Rect::new(
                            card.x + pad + (t_idx as f32) * (tab_w + 8.0 * s),
                            tab_y,
                            tab_w,
                            tab_h,
                        );
                        let active = *tab == t_idx;
                        let hit = Hit::SettingsTab(t_idx);
                        let hov = self.controls.is_hovered(&hit);
                        layer.rounded(
                            tr,
                            [7.0 * s; 4],
                            color(if active { 0x3b8ec2 } else if hov { 0x31435c } else { 0x243042 }),
                            card,
                        );
                        layer.rounded(
                            Rect::new(tr.x + 1.0, tr.y + 1.0, tr.width - 2.0, tr.height - 2.0),
                            [6.0 * s; 4],
                            color(if active { 0x1b4563 } else if hov { 0x202d40 } else { 0x161e2b }),
                            card,
                        );
                        self.renderer.centered_label(
                            &mut layer,
                            t_label,
                            tr,
                            12.0 * s,
                            color(if active { 0xe6f7ff } else { 0x9ab0c9 }),
                            active,
                            true,
                            card,
                        );
                        self.hit_rects.push((hit, intersect(tr, card)));
                    }
                    let mut sy = tab_y + tab_h + 14.0 * s;
                    if *tab == 0 {
                    self.renderer.label(
                        &mut layer,
                        "PROFILE PICTURE",
                        Vec2::new(card.x + pad, sy),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    sy += 18.0 * s;
                    let my_handle = self
                        .self_member
                        .as_ref()
                        .map(|m| m.handle.clone())
                        .unwrap_or_else(|| "me".into());
                    let my_avatar = self
                        .self_member
                        .as_ref()
                        .and_then(|m| m.avatar_attachment_id.clone());
                    let av_d = 48.0 * s;
                    self.paint_avatar(
                        &mut layer,
                        Rect::new(card.x + pad, sy, av_d, av_d),
                        &my_handle,
                        my_avatar.as_deref(),
                        false,
                        18.0 * s,
                        card,
                    );
                    let bx = card.x + pad + av_d + 12.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::PickAvatar,
                        Rect::new(bx, sy + 2.0 * s, 118.0 * s, 30.0 * s),
                        "Upload Avatar",
                        12.0 * s,
                        true,
                        card,
                    );
                    if my_avatar.is_some() {
                        self.paint_button(
                            &mut layer,
                            Hit::ClearAvatar,
                            Rect::new(bx + 126.0 * s, sy + 2.0 * s, 76.0 * s, 30.0 * s),
                            "Remove",
                            12.0 * s,
                            false,
                            card,
                        );
                    }
                    self.renderer.label(
                        &mut layer,
                        "Or paste (Ctrl+V) any image while Settings is open",
                        Vec2::new(bx, sy + 36.0 * s),
                        10.5 * s,
                        color(0x7d90a8),
                        false,
                        card,
                    );
                    sy += av_d + 16.0 * s;

                    self.renderer.label(
                        &mut layer,
                        "HANDLE",
                        Vec2::new(card.x + pad, sy),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    sy += 18.0 * s;
                    let save_w = 78.0 * s;
                    let field_w = (fw - save_w - 8.0 * s).max(100.0 * s);
                    let field_rect = Rect::new(card.x + pad, sy, field_w, 36.0 * s);
                    handle.draw(
                        &mut self.renderer,
                        &mut layer,
                        field_rect,
                        13.5 * s,
                        app_focused && self.focus == Focus::ModalField && *focused_field == 0,
                        "your_handle",
                        card,
                    );
                    self.hit_rects.push((Hit::ModalField(0), field_rect));
                    self.paint_button(
                        &mut layer,
                        Hit::SaveHandle,
                        Rect::new(card.x + pad + field_w + 8.0 * s, sy, save_w, 36.0 * s),
                        "Save",
                        13.0 * s,
                        true,
                        card,
                    );
                    sy += 42.0 * s;
                    if let Some(st) = handle_status.as_deref()
                        && !st.is_empty()
                    {
                        let ok = st == "Saved" || st == "Saving...";
                        self.renderer.label(
                            &mut layer,
                            st,
                            Vec2::new(card.x + pad, sy),
                            11.5 * s,
                            color(if ok { 0x7be8a8 } else { 0xeb7882 }),
                            false,
                            card,
                        );
                        sy += 18.0 * s;
                    } else {
                        sy += 8.0 * s;
                    }

                    self.renderer.label(
                        &mut layer,
                        "ABOUT ME",
                        Vec2::new(card.x + pad, sy),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    sy += 18.0 * s;
                    let bio_h = 54.0 * s;
                    let bio_rect = Rect::new(card.x + pad, sy, field_w, bio_h);
                    bio.draw(
                        &mut self.renderer,
                        &mut layer,
                        bio_rect,
                        12.5 * s,
                        app_focused && self.focus == Focus::ModalField && *focused_field == 6,
                        "Write a short bio...",
                        card,
                    );
                    self.hit_rects.push((Hit::ModalField(6), bio_rect));
                    self.paint_button(
                        &mut layer,
                        Hit::SaveBio,
                        Rect::new(card.x + pad + field_w + 8.0 * s, sy, save_w, 34.0 * s),
                        "Save",
                        13.0 * s,
                        true,
                        card,
                    );
                    sy += bio_h + 6.0 * s;
                    if let Some(st) = bio_status.as_deref()
                        && !st.is_empty()
                    {
                        let ok = st == "Saved" || st == "Saving...";
                        self.renderer.label(
                            &mut layer,
                            st,
                            Vec2::new(card.x + pad, sy),
                            11.5 * s,
                            color(if ok { 0x7be8a8 } else { 0xeb7882 }),
                            false,
                            card,
                        );
                        sy += 18.0 * s;
                    } else {
                        sy += 6.0 * s;
                    }

                    self.renderer.label(
                        &mut layer,
                        "DISPLAY SCALE  (Ctrl+ / Ctrl- / Ctrl+0)",
                        Vec2::new(card.x + pad, sy),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    sy += 20.0 * s;
                    let ui_pct = (self.store.clamped_ui_scale() * 100.0).round() as i32;
                    let chat_pct = (self.store.clamped_chat_text_scale() * 100.0).round() as i32;
                    let btn_w = 30.0 * s;
                    let btn_h = 28.0 * s;
                    let reset_w = 58.0 * s;
                    self.renderer.centered_label(
                        &mut layer,
                        &format!("UI Scale: {ui_pct}%"),
                        Rect::new(card.x + pad, sy, 148.0 * s, btn_h),
                        12.5 * s,
                        color(0xd8e5f5),
                        false,
                        false,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::AdjustUiScale(-1),
                        Rect::new(card.x + pad + 152.0 * s, sy, btn_w, btn_h),
                        "-",
                        14.0 * s,
                        false,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::AdjustUiScale(1),
                        Rect::new(card.x + pad + 188.0 * s, sy, btn_w, btn_h),
                        "+",
                        14.0 * s,
                        false,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::ResetScales,
                        Rect::new(card.x + card.width - pad - reset_w, sy, reset_w, btn_h),
                        "Reset",
                        11.5 * s,
                        false,
                        card,
                    );
                    sy += 34.0 * s;
                    self.renderer.centered_label(
                        &mut layer,
                        &format!("Chat Text: {chat_pct}%"),
                        Rect::new(card.x + pad, sy, 148.0 * s, btn_h),
                        12.5 * s,
                        color(0xd8e5f5),
                        false,
                        false,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::AdjustChatTextScale(-1),
                        Rect::new(card.x + pad + 152.0 * s, sy, btn_w, btn_h),
                        "-",
                        14.0 * s,
                        false,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::AdjustChatTextScale(1),
                        Rect::new(card.x + pad + 188.0 * s, sy, btn_w, btn_h),
                        "+",
                        14.0 * s,
                        false,
                        card,
                    );
                    sy += 42.0 * s;

                    self.renderer.label(
                        &mut layer,
                        "DEVICES",
                        Vec2::new(card.x + pad, sy),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    sy += 20.0 * s;
                    if let Some(info) = pair_info.as_ref() {
                        if let Some(ps) = pair_status.as_deref()
                            && !ps.is_empty()
                        {
                            self.renderer.label(
                                &mut layer,
                                ps,
                                Vec2::new(card.x + pad, sy),
                                12.0 * s,
                                color(0x7be8a8),
                                false,
                                card,
                            );
                            sy += 22.0 * s;
                        }
                        self.renderer.wrapped_text(
                            &mut layer,
                            &info.invite_url,
                            Vec2::new(card.x + pad, sy),
                            fw,
                            12.0 * s,
                            color(0x88c8f5),
                            true,
                            card,
                        );
                        sy += 48.0 * s;
                        self.paint_button(
                            &mut layer,
                            Hit::ModalCopyUrl,
                            Rect::new(card.x + pad, sy, 114.0 * s, 32.0 * s),
                            "Copy Link",
                            12.5 * s,
                            true,
                            card,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::ModalCopyCode,
                            Rect::new(card.x + pad + 124.0 * s, sy, 114.0 * s, 32.0 * s),
                            "Copy Code",
                            12.5 * s,
                            false,
                            card,
                        );
                    } else {
                        self.paint_button(
                            &mut layer,
                            Hit::OpenPassphraseModal,
                            Rect::new(card.x + pad, sy, 166.0 * s, 34.0 * s),
                            if self.self_has_passphrase {
                                "Change Passphrase"
                            } else {
                                "Set Passphrase"
                            },
                            12.5 * s,
                            !self.self_has_passphrase,
                            card,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::PairDevice,
                            Rect::new(card.x + pad + 174.0 * s, sy, 162.0 * s, 34.0 * s),
                            "Quick Pair Link",
                            12.5 * s,
                            false,
                            card,
                        );
                        let sub_msg = pair_status.as_deref().filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| {
                            if self.self_has_passphrase {
                                "Passphrase set — sign in on any device with handle + passphrase.".into()
                            } else {
                                "No passphrase set yet — set one to sign in on other devices.".into()
                            }
                        });
                        self.renderer.label(
                            &mut layer,
                            &sub_msg,
                            Vec2::new(card.x + pad, sy + 40.0 * s),
                            11.5 * s,
                            color(if self.self_has_passphrase { 0x7be8a8 } else { 0xe5b869 }),
                            false,
                            card,
                        );
                    }
                    } else if cfg!(target_arch = "wasm32") {
                        self.renderer.wrapped_text(
                            &mut layer,
                            "Inline translation is available in the native app only (Windows, Linux, Android).",
                            Vec2::new(card.x + pad, sy + 6.0 * s),
                            fw,
                            13.0 * s,
                            color(0x9fb0c7),
                            false,
                            card,
                        );
                    } else {
                        let tr_on = self.store.translate.enabled;
                        self.renderer.centered_label(
                            &mut layer,
                            "Inline Bilingual Translation  (Alt+T)",
                            Rect::new(card.x + pad, sy, fw - 96.0 * s, 30.0 * s),
                            13.0 * s,
                            color(0xe3edf8),
                            true,
                            false,
                            card,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::ToggleTranslate,
                            Rect::new(card.x + card.width - pad - 86.0 * s, sy, 86.0 * s, 30.0 * s),
                            if tr_on { "ON" } else { "OFF" },
                            12.5 * s,
                            tr_on,
                            card,
                        );
                        sy += 38.0 * s;

                        self.renderer.label(
                            &mut layer,
                            "API BASE URL  (OpenRouter, OpenCode, DeepSeek, Ollama...)",
                            Vec2::new(card.x + pad, sy),
                            10.0 * s,
                            color(0x6d7d94),
                            true,
                            card,
                        );
                        sy += 16.0 * s;
                        let r1 = Rect::new(card.x + pad, sy, fw, 34.0 * s);
                        tr_base_url.draw(
                            &mut self.renderer,
                            &mut layer,
                            r1,
                            12.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 1,
                            "https://openrouter.ai/api/v1",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(1), r1));
                        sy += 42.0 * s;

                        self.renderer.label(
                            &mut layer,
                            "API KEY  (stored locally on this device)",
                            Vec2::new(card.x + pad, sy),
                            10.0 * s,
                            color(0x6d7d94),
                            true,
                            card,
                        );
                        sy += 16.0 * s;
                        let r2 = Rect::new(card.x + pad, sy, fw, 34.0 * s);
                        tr_api_key.draw(
                            &mut self.renderer,
                            &mut layer,
                            r2,
                            12.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 2,
                            "sk-... (optional for local Ollama)",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(2), r2));
                        sy += 42.0 * s;

                        self.renderer.label(
                            &mut layer,
                            "MODEL SLUG",
                            Vec2::new(card.x + pad, sy),
                            10.0 * s,
                            color(0x6d7d94),
                            true,
                            card,
                        );
                        sy += 16.0 * s;
                        let r3 = Rect::new(card.x + pad, sy, fw, 34.0 * s);
                        tr_model.draw(
                            &mut self.renderer,
                            &mut layer,
                            r3,
                            12.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 3,
                            "qwen/qwen3.8-flash",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(3), r3));
                        sy += 42.0 * s;

                        self.renderer.label(
                            &mut layer,
                            "TARGET LANGUAGE",
                            Vec2::new(card.x + pad, sy),
                            10.0 * s,
                            color(0x6d7d94),
                            true,
                            card,
                        );
                        sy += 16.0 * s;
                        let r4 = Rect::new(card.x + pad, sy, fw, 34.0 * s);
                        tr_target_lang.draw(
                            &mut self.renderer,
                            &mut layer,
                            r4,
                            12.5 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 4,
                            "Simplified Chinese",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(4), r4));
                        sy += 42.0 * s;

                        self.renderer.label(
                            &mut layer,
                            "CUSTOM HEADERS  (optional: JSON object or Key: Value lines)",
                            Vec2::new(card.x + pad, sy),
                            10.0 * s,
                            color(0x6d7d94),
                            true,
                            card,
                        );
                        sy += 16.0 * s;
                        let r5 = Rect::new(card.x + pad, sy, fw, 48.0 * s);
                        tr_custom_headers.draw(
                            &mut self.renderer,
                            &mut layer,
                            r5,
                            12.0 * s,
                            app_focused && self.focus == Focus::ModalField && *focused_field == 5,
                            "{\"X-Header\": \"value\"} or Key: Value (Shift+Enter for newline)",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(5), r5));
                        sy += 56.0 * s;

                        let testing = self.translator.test_busy();
                        self.paint_button(
                            &mut layer,
                            Hit::SaveTranslate,
                            Rect::new(card.x + pad, sy, 76.0 * s, 32.0 * s),
                            "Save",
                            12.5 * s,
                            true,
                            card,
                        );
                        self.paint_button_styled(
                            &mut layer,
                            Hit::TestTranslate,
                            Rect::new(card.x + pad + 84.0 * s, sy, 80.0 * s, 32.0 * s),
                            if testing { "Testing" } else { "Test" },
                            12.5 * s,
                            !testing,
                            false,
                            card,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::ClearTranslateCache,
                            Rect::new(card.x + pad + 172.0 * s, sy, 102.0 * s, 32.0 * s),
                            "Clear Cache",
                            12.0 * s,
                            false,
                            card,
                        );
                        sy += 40.0 * s;

                        let status_line: Option<(bool, String)> = tr_status
                            .clone()
                            .or_else(|| {
                                self.translator
                                    .test_status()
                                    .map(|(ok, s)| (ok, s.to_owned()))
                            })
                            .or_else(|| {
                                self.translator
                                    .last_error()
                                    .map(|e| (false, format!("Last error: {e}")))
                            });
                        if let Some((ok, msg)) = status_line {
                            self.renderer.wrapped_text(
                                &mut layer,
                                &msg,
                                Vec2::new(card.x + pad, sy),
                                fw,
                                11.5 * s,
                                color(if ok { 0x7be8a8 } else { 0xeb7882 }),
                                false,
                                card,
                            );
                        }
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
                Modal::Feedback {
                    body,
                    attachments,
                    error,
                    busy,
                    ..
                } => {
                    self.renderer.label(
                        &mut layer,
                        "Send Feedback",
                        Vec2::new(card.x + pad, card.y + pad),
                        17.0 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );
                    self.renderer.label(
                        &mut layer,
                        "Paste a screenshot (Ctrl+V) or attach a file — goes straight to the server log.",
                        Vec2::new(card.x + pad, card.y + 46.0 * s),
                        11.5 * s,
                        color(0x8c9cb3),
                        false,
                        card,
                    );
                    let field_rect = Rect::new(card.x + pad, card.y + 72.0 * s, fw, 126.0 * s);
                    body.draw(
                        &mut self.renderer,
                        &mut layer,
                        field_rect,
                        13.5 * s,
                        app_focused && self.focus == Focus::ModalField,
                        "Write your feedback (Shift+Enter newline, Ctrl+V screenshot)...",
                        card,
                    );
                    self.hit_rects.push((Hit::ModalField(0), field_rect));
                    let mut next_y = card.y + 206.0 * s;
                    if !attachments.is_empty() {
                        let has_images = attachments.iter().any(Attachment::is_image);
                        if has_images {
                            let thumb_h = 92.0 * s;
                            let mut ix = card.x + pad;
                            for (i, att) in attachments.iter().enumerate() {
                                if !att.is_image() {
                                    continue;
                                }
                                let box_w = if let Some((iw, ih)) = self.renderer.image_size(&att.id) {
                                    ((iw as f32 / ih.max(1) as f32) * (thumb_h - 8.0 * s))
                                        .clamp(68.0 * s, fw.min(200.0 * s))
                                } else {
                                    112.0 * s
                                };
                                if ix + box_w > card.x + card.width - pad + 1.0 && ix > card.x + pad {
                                    break;
                                }
                                let frame = Rect::new(ix, next_y, box_w.min(fw), thumb_h);
                                layer.rounded(frame, [8.0 * s; 4], color(0x0f141c), card);
                                if let Some(sz) = self.renderer.image_size(&att.id) {
                                    let inner = Rect::new(
                                        frame.x + 4.0 * s,
                                        frame.y + 4.0 * s,
                                        frame.width - 8.0 * s,
                                        frame.height - 8.0 * s,
                                    );
                                    layer.image_contain(att.id.clone(), inner, sz, [5.0 * s; 4], frame);
                                } else {
                                    self.renderer.centered_label(
                                        &mut layer,
                                        &att.filename,
                                        frame,
                                        11.0 * s,
                                        color(0x8c9cb3),
                                        false,
                                        true,
                                        frame,
                                    );
                                }
                                let x_sz = 20.0 * s;
                                let x_rect = Rect::new(
                                    frame.x + frame.width - x_sz - 4.0 * s,
                                    frame.y + 4.0 * s,
                                    x_sz,
                                    x_sz,
                                );
                                layer.rounded(x_rect, [10.0 * s; 4], color(0x1b2636), card);
                                self.renderer.centered_label(
                                    &mut layer,
                                    "x",
                                    x_rect,
                                    11.0 * s,
                                    color(0xeff5fc),
                                    true,
                                    true,
                                    card,
                                );
                                self.hit_rects.push((Hit::RemovePendingAttachment(i), x_rect));
                                ix += frame.width + 8.0 * s;
                            }
                            next_y += thumb_h + 10.0 * s;
                        }
                        let mut cx = card.x + pad;
                        let mut drew_chip = false;
                        for (i, att) in attachments.iter().enumerate() {
                            if has_images && att.is_image() {
                                continue;
                            }
                            let chip_text = format!("{} [x]", att.filename);
                            let w =
                                self.renderer.measure_text(&chip_text, 11.5 * s, false).x + 14.0 * s;
                            let r = Rect::new(cx, next_y, w.min(fw), 22.0 * s);
                            layer.rounded(r, [6.0 * s; 4], color(0x203245), card);
                            self.renderer.centered_label(
                                &mut layer,
                                &chip_text,
                                r,
                                11.5 * s,
                                color(0xcfe4fa),
                                false,
                                true,
                                card,
                            );
                            self.hit_rects.push((Hit::RemovePendingAttachment(i), r));
                            cx += r.width + 6.0 * s;
                            drew_chip = true;
                            if cx > card.x + card.width - pad - 40.0 * s {
                                break;
                            }
                        }
                        if drew_chip {
                            next_y += 28.0 * s;
                        }
                    }
                    if let Some(err) = error.as_deref() {
                        self.renderer.label(
                            &mut layer,
                            err,
                            Vec2::new(card.x + pad, next_y),
                            12.0 * s,
                            color(0xeb7882),
                            false,
                            card,
                        );
                    }
                    let btn_y = card.y + card.height - pad - 34.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + pad, btn_y, 88.0 * s, 34.0 * s),
                        "Cancel",
                        13.0 * s,
                        false,
                        card,
                    );
                    if has_profile {
                        self.paint_icon_button(
                            &mut layer,
                            Hit::AttachFile,
                            Rect::new(card.x + pad + 96.0 * s, btn_y, 34.0 * s, 34.0 * s),
                            Icon::Attach,
                            18.0 * s,
                            !*busy,
                            false,
                            false,
                            false,
                            card,
                        );
                    }
                    let submit_label = if *busy { "Sending..." } else { "Send" };
                    let can_send = !*busy && (!body.text.trim().is_empty() || !attachments.is_empty());
                    self.paint_button_styled(
                        &mut layer,
                        Hit::ModalSubmit,
                        Rect::new(
                            card.x + card.width - pad - 110.0 * s,
                            btn_y,
                            110.0 * s,
                            34.0 * s,
                        ),
                        submit_label,
                        13.5 * s,
                        can_send,
                        true,
                        card,
                    );
                }
                Modal::ConfirmUpload {
                    filename,
                    bytes,
                    has_preview,
                    caption,
                    error,
                    busy,
                    ..
                } => {
                    let ch_label = self
                        .active_channel()
                        .map(|c| format!("Send to #{}", c.name))
                        .unwrap_or_else(|| "Send file".into());
                    self.renderer.label(
                        &mut layer,
                        &ch_label,
                        Vec2::new(card.x + pad, card.y + pad),
                        16.5 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );
                    let meta = format!("{}  ·  {}", filename, fmt_size(bytes.len() as u64));
                    self.renderer.label(
                        &mut layer,
                        &meta,
                        Vec2::new(card.x + pad, card.y + 48.0 * s),
                        12.0 * s,
                        color(0x9fb0c7),
                        false,
                        card,
                    );
                    let mut next_y = card.y + 72.0 * s;
                    if *has_preview
                        && let Some((iw, ih)) = self.renderer.image_size("__drop_preview__")
                    {
                        let box_h = 190.0 * s;
                        let frame = Rect::new(card.x + pad, next_y, fw, box_h);
                        layer.rounded(frame, [8.0 * s; 4], color(0x0f141c), card);
                        let sc = ((fw - 16.0 * s) / iw as f32)
                            .min((box_h - 16.0 * s) / ih as f32)
                            .min(1.0);
                        let dw = iw as f32 * sc;
                        let dh = ih as f32 * sc;
                        layer.image(
                            "__drop_preview__".into(),
                            Rect::new(
                                frame.x + (frame.width - dw) * 0.5,
                                frame.y + (frame.height - dh) * 0.5,
                                dw,
                                dh,
                            ),
                            frame,
                        );
                        next_y += box_h + 12.0 * s;
                    } else {
                        let pill = Rect::new(card.x + pad, next_y, fw, 36.0 * s);
                        layer.rounded(pill, [8.0 * s; 4], color(0x111722), card);
                        let isz = 16.0 * s;
                        layer.icon(
                            Icon::FileText,
                            0x67d4ff,
                            Rect::new(pill.x + 12.0 * s, pill.y + (pill.height - isz) * 0.5, isz, isz),
                            card,
                        );
                        self.renderer.centered_label(
                            &mut layer,
                            filename,
                            Rect::new(pill.x + 36.0 * s, pill.y, pill.width - 46.0 * s, pill.height),
                            12.5 * s,
                            color(0xdbe8f8),
                            false,
                            false,
                            card,
                        );
                        next_y += 48.0 * s;
                    }
                    let cap_rect = Rect::new(card.x + pad, next_y, fw, 64.0 * s);
                    caption.draw(
                        &mut self.renderer,
                        &mut layer,
                        cap_rect,
                        13.5 * s,
                        app_focused && self.focus == Focus::ModalField,
                        "Add a caption (optional)...",
                        card,
                    );
                    self.hit_rects.push((Hit::ModalField(0), cap_rect));
                    next_y += 72.0 * s;
                    if let Some(err) = error.as_deref() {
                        self.renderer.label(
                            &mut layer,
                            err,
                            Vec2::new(card.x + pad, next_y),
                            12.0 * s,
                            color(0xeb7882),
                            false,
                            card,
                        );
                    }
                    let btn_y = card.y + card.height - pad - 34.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + pad, btn_y, 88.0 * s, 34.0 * s),
                        "Cancel",
                        13.0 * s,
                        false,
                        card,
                    );
                    let send_label = if *busy { "Uploading..." } else { "Send" };
                    self.paint_button_styled(
                        &mut layer,
                        Hit::ModalSubmit,
                        Rect::new(
                            card.x + card.width - pad - 110.0 * s,
                            btn_y,
                            110.0 * s,
                            34.0 * s,
                        ),
                        send_label,
                        13.5 * s,
                        !*busy,
                        true,
                        card,
                    );
                }
                Modal::MemberProfile { member_id } => {
                    let member = self.members.get(member_id).cloned();
                    let is_self = self
                        .self_member
                        .as_ref()
                        .is_some_and(|m| m.id == *member_id);
                    let online = self.online_members.contains(member_id);
                    let handle_str = member
                        .as_ref()
                        .map(|m| m.handle.clone())
                        .unwrap_or_else(|| "member".into());
                    let is_bot = member
                        .as_ref()
                        .is_some_and(|m| m.kind == MemberKind::Bot);
                    let av_id = member.as_ref().and_then(|m| m.avatar_attachment_id.clone());
                    let bio_text = member
                        .as_ref()
                        .and_then(|m| m.bio.clone())
                        .unwrap_or_default();
                    let joined = member
                        .as_ref()
                        .and_then(|m| chrono::DateTime::from_timestamp(m.created_at, 0))
                        .map(|dt| dt.format("%Y-%m-%d").to_string())
                        .unwrap_or_default();

                    let av_d = 96.0 * s;
                    let av_r = Rect::new(card.x + pad, card.y + pad, av_d, av_d);
                    if let Some(ref aid) = av_id {
                        let hit = Hit::OpenProfileAvatar(aid.clone());
                        if self.controls.is_hovered(&hit) {
                            layer.rounded(
                                Rect::new(av_r.x - 2.0 * s, av_r.y - 2.0 * s, av_d + 4.0 * s, av_d + 4.0 * s),
                                [(av_d + 4.0 * s) * 0.5; 4],
                                color(0x5bbce8),
                                card,
                            );
                        }
                        self.hit_rects.push((hit, intersect(av_r, card)));
                    }
                    self.paint_avatar(
                        &mut layer,
                        av_r,
                        &handle_str,
                        av_id.as_deref(),
                        is_bot,
                        36.0 * s,
                        card,
                    );
                    let dot_d = 16.0 * s;
                    let dot_r = Rect::new(
                        av_r.x + av_d - dot_d + 1.0 * s,
                        av_r.y + av_d - dot_d + 1.0 * s,
                        dot_d,
                        dot_d,
                    );
                    let ring_pad = 3.0 * s;
                    layer.above();
                    layer.rounded(
                        Rect::new(
                            dot_r.x - ring_pad,
                            dot_r.y - ring_pad,
                            dot_d + ring_pad * 2.0,
                            dot_d + ring_pad * 2.0,
                        ),
                        [(dot_d + ring_pad * 2.0) * 0.5; 4],
                        color(0x19202b),
                        card,
                    );
                    layer.rounded(
                        dot_r,
                        [dot_d * 0.5; 4],
                        color(if online { 0x57c985 } else { 0x647388 }),
                        card,
                    );

                    let info_x = av_r.x + av_d + 16.0 * s;
                    let info_w = (card.x + card.width - pad - info_x).max(60.0);
                    let nw = self.renderer.centered_label_fit(
                        &mut layer,
                        &handle_str,
                        Rect::new(info_x, card.y + pad + 6.0 * s, info_w - if is_bot { 40.0 * s } else { 0.0 }, 24.0 * s),
                        18.5 * s,
                        color(0xeff5fc),
                        true,
                        false,
                        card,
                    );
                    if is_bot {
                        let pill = Rect::new(info_x + nw + 8.0 * s, card.y + pad + 9.0 * s, 32.0 * s, 18.0 * s);
                        layer.rounded(pill, [4.0 * s; 4], color(0x52429c), card);
                        self.renderer.centered_label(
                            &mut layer,
                            "BOT",
                            pill,
                            9.5 * s,
                            color(0xf0ebff),
                            true,
                            true,
                            card,
                        );
                    }
                    self.renderer.label(
                        &mut layer,
                        if online { "Online" } else { "Offline" },
                        Vec2::new(info_x, card.y + pad + 34.0 * s),
                        12.5 * s,
                        color(if online { 0x7be8a8 } else { 0x7d90a8 }),
                        false,
                        card,
                    );
                    if !joined.is_empty() {
                        self.renderer.label(
                            &mut layer,
                            &format!("Joined {joined}"),
                            Vec2::new(info_x, card.y + pad + 54.0 * s),
                            11.5 * s,
                            color(0x7d90a8),
                            false,
                            card,
                        );
                    }
                    if av_id.is_some() {
                        self.renderer.label(
                            &mut layer,
                            "Click avatar to view full size",
                            Vec2::new(info_x, card.y + pad + 74.0 * s),
                            10.5 * s,
                            color(0x5f748f),
                            false,
                            card,
                        );
                    }

                    let mut py = av_r.y + av_d + 18.0 * s;
                    layer.rect(Rect::new(card.x + pad, py, fw, 1.0), color(0x273245), card);
                    py += 14.0 * s;
                    self.renderer.label(
                        &mut layer,
                        "ABOUT ME",
                        Vec2::new(card.x + pad, py),
                        10.5 * s,
                        color(0x6d7d94),
                        true,
                        card,
                    );
                    py += 18.0 * s;
                    if bio_text.trim().is_empty() {
                        self.renderer.label(
                            &mut layer,
                            "No bio yet.",
                            Vec2::new(card.x + pad, py),
                            13.0 * s,
                            color(0x6e8099),
                            false,
                            card,
                        );
                    } else {
                        self.renderer.wrapped_text(
                            &mut layer,
                            bio_text.trim(),
                            Vec2::new(card.x + pad, py),
                            fw,
                            13.0 * s,
                            color(0xd8e5f5),
                            false,
                            card,
                        );
                    }

                    let btn_y = card.y + card.height - pad - 34.0 * s;
                    if is_self {
                        self.paint_button(
                            &mut layer,
                            Hit::OpenSettings,
                            Rect::new(card.x + pad, btn_y, 110.0 * s, 34.0 * s),
                            "Edit Profile",
                            12.5 * s,
                            true,
                            card,
                        );
                    }
                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + card.width - pad - 88.0 * s, btn_y, 88.0 * s, 34.0 * s),
                        "Close",
                        12.5 * s,
                        false,
                        card,
                    );
                }
                Modal::ConfirmDelete {
                    author, preview, ..
                } => {
                    self.renderer.label(
                        &mut layer,
                        "Delete Message",
                        Vec2::new(card.x + pad, card.y + pad),
                        16.5 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );
                    self.renderer.label(
                        &mut layer,
                        "Are you sure you want to delete this message?",
                        Vec2::new(card.x + pad, card.y + 46.0 * s),
                        12.5 * s,
                        color(0x9fb0c7),
                        false,
                        card,
                    );
                    let quote = Rect::new(card.x + pad, card.y + 72.0 * s, fw, 54.0 * s);
                    layer.rounded(quote, [8.0 * s; 4], color(0x111722), card);
                    self.renderer.label(
                        &mut layer,
                        &format!("@{author}"),
                        Vec2::new(quote.x + 10.0 * s, quote.y + 7.0 * s),
                        11.5 * s,
                        color(0x8fd4f8),
                        true,
                        quote,
                    );
                    self.renderer.centered_label_fit(
                        &mut layer,
                        preview,
                        Rect::new(
                            quote.x + 10.0 * s,
                            quote.y + 24.0 * s,
                            quote.width - 20.0 * s,
                            24.0 * s,
                        ),
                        12.5 * s,
                        color(0xd2dfee),
                        false,
                        false,
                        quote,
                    );
                    let btn_y = card.y + card.height - pad - 34.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + pad, btn_y, 92.0 * s, 34.0 * s),
                        "Cancel",
                        13.0 * s,
                        false,
                        card,
                    );
                    let del_rect = Rect::new(
                        card.x + card.width - pad - 108.0 * s,
                        btn_y,
                        108.0 * s,
                        34.0 * s,
                    );
                    let del_hov = self.controls.is_hovered(&Hit::ModalSubmit);
                    layer.rounded(
                        del_rect,
                        [8.0 * s; 4],
                        color(if del_hov { 0xc9424f } else { 0xa8323e }),
                        card,
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        "Delete",
                        del_rect,
                        13.5 * s,
                        color(0xfff5f6),
                        true,
                        true,
                        card,
                    );
                    self.hit_rects.push((Hit::ModalSubmit, del_rect));
                }
                Modal::AvatarCrop {
                    img_w,
                    img_h,
                    center_x,
                    center_y,
                    zoom,
                    stage_size,
                    ..
                } => {
                    self.renderer.label(
                        &mut layer,
                        "Crop Profile Picture",
                        Vec2::new(card.x + pad, card.y + pad),
                        16.5 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );
                    self.renderer.label(
                        &mut layer,
                        "Drag to position · Scroll or +/- to zoom",
                        Vec2::new(card.x + pad, card.y + 46.0 * s),
                        12.0 * s,
                        color(0x8fa3bd),
                        false,
                        card,
                    );
                    let avail_h = (card.height - 178.0 * s).max(120.0 * s);
                    let sz = (244.0 * s).min(fw).min(avail_h);
                    *stage_size = sz;
                    let stage = Rect::new(
                        card.x + (card.width - sz) * 0.5,
                        card.y + 72.0 * s,
                        sz,
                        sz,
                    );
                    let (u0, v0, u_span, v_span) =
                        avatar_crop_uv(*img_w, *img_h, *center_x, *center_y, *zoom);
                    let uv = [u0, v0, u0 + u_span, v0 + v_span];
                    layer.rounded(stage, [12.0 * s; 4], color(0x0b0f17), card);
                    layer.image_sub(
                        "__avatar_crop__".into(),
                        stage,
                        uv,
                        [12.0 * s; 4],
                        0,
                        card,
                    );
                    layer.above();
                    layer.rounded(stage, [12.0 * s; 4], color_alpha(0x080c14, 0.58), card);
                    let ring_pad = 2.0 * s;
                    let ring = Rect::new(
                        stage.x + ring_pad,
                        stage.y + ring_pad,
                        stage.width - ring_pad * 2.0,
                        stage.height - ring_pad * 2.0,
                    );
                    layer.rounded(ring, [ring.width * 0.5; 4], color(0x56b6f5), card);
                    let circ = Rect::new(
                        ring.x + ring_pad,
                        ring.y + ring_pad,
                        ring.width - ring_pad * 2.0,
                        ring.height - ring_pad * 2.0,
                    );
                    layer.image_sub(
                        "__avatar_crop__".into(),
                        circ,
                        uv,
                        [circ.width * 0.5; 4],
                        0,
                        card,
                    );
                    self.hit_rects.push((Hit::AvatarCropStage, stage));

                    let ctrl_y = stage.y + stage.height + 14.0 * s;
                    let ctrl_h = 30.0 * s;
                    let minus_r = Rect::new(stage.x, ctrl_y, 34.0 * s, ctrl_h);
                    self.paint_button(
                        &mut layer,
                        Hit::AvatarCropZoom(-1),
                        minus_r,
                        "-",
                        15.0 * s,
                        false,
                        card,
                    );
                    let plus_r = Rect::new(stage.x + 104.0 * s, ctrl_y, 34.0 * s, ctrl_h);
                    self.paint_button(
                        &mut layer,
                        Hit::AvatarCropZoom(1),
                        plus_r,
                        "+",
                        15.0 * s,
                        false,
                        card,
                    );
                    self.renderer.centered_label(
                        &mut layer,
                        &format!("{:.0}%", *zoom * 100.0),
                        Rect::new(minus_r.x + minus_r.width, ctrl_y, 70.0 * s, ctrl_h),
                        12.5 * s,
                        color(0xd8e4f2),
                        true,
                        true,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::AvatarCropZoom(0),
                        Rect::new(stage.x + stage.width - 74.0 * s, ctrl_y, 74.0 * s, ctrl_h),
                        "Reset",
                        12.5 * s,
                        false,
                        card,
                    );

                    let btn_y = card.y + card.height - pad - 34.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + pad, btn_y, 92.0 * s, 34.0 * s),
                        "Cancel",
                        13.0 * s,
                        false,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::ModalSubmit,
                        Rect::new(card.x + card.width - pad - 122.0 * s, btn_y, 122.0 * s, 34.0 * s),
                        "Save Avatar",
                        13.5 * s,
                        true,
                        card,
                    );
                }
                Modal::EmojiManager {
                    tab,
                    reaction_msg,
                    search,
                    scroll_y,
                    max_scroll,
                    editing_id,
                    name,
                    raw_bytes,
                    existing_attachment_id,
                    remove_bg,
                    bg_tolerance,
                    busy,
                    error,
                    ..
                } => {
                    let is_editing = editing_id.is_some();
                    let title = if *tab == 0 {
                        if reaction_msg.is_some() {
                            "Add Reaction"
                        } else {
                            "Emojis"
                        }
                    } else if is_editing {
                        "Edit Custom Emoji"
                    } else {
                        "Custom Emojis"
                    };
                    self.renderer.label(
                        &mut layer,
                        title,
                        Vec2::new(card.x + pad, card.y + pad),
                        17.0 * s,
                        color(0xeff5fc),
                        true,
                        card,
                    );

                    // Tab switcher: Emojis / Custom Emojis
                    let tab_h = 28.0 * s;
                    let tab_w = 110.0 * s;
                    let tab_y = card.y + pad - 2.0 * s;
                    let custom_tab_x = card.x + card.width - pad - tab_w;
                    let pick_tab_x = custom_tab_x - 84.0 * s - 6.0 * s;
                    self.paint_button(
                        &mut layer,
                        Hit::EmojiModalTab(0),
                        Rect::new(pick_tab_x, tab_y, 84.0 * s, tab_h),
                        "Emojis",
                        12.0 * s,
                        *tab == 0,
                        card,
                    );
                    self.paint_button(
                        &mut layer,
                        Hit::EmojiModalTab(1),
                        Rect::new(custom_tab_x, tab_y, tab_w, tab_h),
                        "Custom Emojis",
                        12.0 * s,
                        *tab == 1,
                        card,
                    );

                    let foot_y = card.y + card.height - pad - 32.0 * s;

                    if *tab == 0 {
                        let search_y = card.y + 58.0 * s;
                        let search_rect = Rect::new(card.x + pad, search_y, fw, 32.0 * s);
                        search.draw(
                            &mut self.renderer,
                            &mut layer,
                            search_rect,
                            13.0 * s,
                            app_focused && self.focus == Focus::ModalField,
                            "Search emojis (fire, skull, thumbsup...)",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(0), search_rect));

                        let q = search.text.trim().to_ascii_lowercase();
                        let custom_matches: Vec<(String, String)> = self
                            .custom_emojis
                            .iter()
                            .filter(|e| q.is_empty() || e.name.to_ascii_lowercase().contains(&q))
                            .map(|e| (e.name.clone(), e.attachment_id.clone()))
                            .collect();
                        let std_matches: Vec<&crate::emoji::StandardEmoji> = if q.is_empty() {
                            STANDARD_EMOJIS.iter().collect()
                        } else {
                            search_standard_emojis(&q, STANDARD_EMOJIS.len())
                        };

                        let grid_y = search_y + 42.0 * s;
                        let grid_h = (foot_y - grid_y - 10.0 * s).max(60.0 * s);
                        let grid_clip = Rect::new(card.x + pad, grid_y, fw, grid_h);
                        let gap = 4.0 * s;
                        let cols = ((fw / (40.0 * s)).floor() as usize).clamp(6, 10);
                        let cell = ((fw - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(32.0 * s);

                        let mut total_h = 0.0f32;
                        if !custom_matches.is_empty() {
                            let rows = custom_matches.len().div_ceil(cols);
                            total_h += 20.0 * s + rows as f32 * (cell + gap) + 10.0 * s;
                        }
                        if !std_matches.is_empty() {
                            let rows = std_matches.len().div_ceil(cols);
                            total_h += 20.0 * s + rows as f32 * (cell + gap) + 6.0 * s;
                        }
                        *max_scroll = (total_h - grid_h).max(0.0);
                        *scroll_y = scroll_y.clamp(0.0, *max_scroll);

                        let mut y_cur = grid_y - *scroll_y;
                        let mut hover_label: Option<String> = None;

                        if custom_matches.is_empty() && std_matches.is_empty() {
                            self.renderer.centered_label(
                                &mut layer,
                                "No matching emojis.",
                                grid_clip,
                                12.5 * s,
                                color(0x6e8098),
                                false,
                                true,
                                grid_clip,
                            );
                        } else {
                            if !custom_matches.is_empty() {
                                self.renderer.label(
                                    &mut layer,
                                    "SERVER EMOJIS",
                                    Vec2::new(grid_clip.x, y_cur + 2.0 * s),
                                    10.5 * s,
                                    color(0x7c90a8),
                                    true,
                                    grid_clip,
                                );
                                y_cur += 20.0 * s;
                                for (idx, (em_name, att_id)) in custom_matches.iter().enumerate() {
                                    let c = idx % cols;
                                    let r = idx / cols;
                                    let cr = Rect::new(
                                        grid_clip.x + c as f32 * (cell + gap),
                                        y_cur + r as f32 * (cell + gap),
                                        cell,
                                        cell,
                                    );
                                    if cr.y + cr.height >= grid_clip.y
                                        && cr.y <= grid_clip.y + grid_clip.height
                                    {
                                        let hit = Hit::InsertEmojiShortcode(em_name.clone());
                                        if self.controls.is_hovered(&hit) {
                                            layer.rounded(cr, [7.0 * s; 4], color(0x243448), grid_clip);
                                            hover_label = Some(format!(":{em_name}:"));
                                        }
                                        let inner = Rect::new(
                                            cr.x + 5.0 * s,
                                            cr.y + 5.0 * s,
                                            cr.width - 10.0 * s,
                                            cr.height - 10.0 * s,
                                        );
                                        if let Some(sz) = self.renderer.image_size(att_id) {
                                            layer.image_contain(
                                                att_id.clone(),
                                                inner,
                                                sz,
                                                [3.0 * s; 4],
                                                grid_clip,
                                            );
                                        } else {
                                            layer.rounded(inner, [4.0 * s; 4], color(0x253041), grid_clip);
                                        }
                                        self.hit_rects.push((hit, intersect(cr, grid_clip)));
                                    }
                                }
                                let rows = custom_matches.len().div_ceil(cols);
                                y_cur += rows as f32 * (cell + gap) + 10.0 * s;
                            }
                            if !std_matches.is_empty() {
                                self.renderer.label(
                                    &mut layer,
                                    "STANDARD EMOJIS",
                                    Vec2::new(grid_clip.x, y_cur + 2.0 * s),
                                    10.5 * s,
                                    color(0x7c90a8),
                                    true,
                                    grid_clip,
                                );
                                y_cur += 20.0 * s;
                                for (idx, em) in std_matches.iter().enumerate() {
                                    let c = idx % cols;
                                    let r = idx / cols;
                                    let cr = Rect::new(
                                        grid_clip.x + c as f32 * (cell + gap),
                                        y_cur + r as f32 * (cell + gap),
                                        cell,
                                        cell,
                                    );
                                    if cr.y + cr.height >= grid_clip.y
                                        && cr.y <= grid_clip.y + grid_clip.height
                                    {
                                        let hit = Hit::InsertUnicodeEmoji(em.glyph.into());
                                        if self.controls.is_hovered(&hit) {
                                            layer.rounded(cr, [7.0 * s; 4], color(0x243448), grid_clip);
                                            hover_label = Some(format!("{}  :{}:", em.glyph, em.name));
                                        }
                                        self.renderer.centered_label(
                                            &mut layer,
                                            em.glyph,
                                            cr,
                                            22.0 * s,
                                            color(0xffffff),
                                            false,
                                            true,
                                            grid_clip,
                                        );
                                        self.hit_rects.push((hit, intersect(cr, grid_clip)));
                                    }
                                }
                            }
                        }

                        if let Some(lbl) = hover_label {
                            self.renderer.centered_label(
                                &mut layer,
                                &lbl,
                                Rect::new(card.x + pad, foot_y, fw - 96.0 * s, 32.0 * s),
                                13.0 * s,
                                color(0xc9d9ec),
                                false,
                                false,
                                card,
                            );
                        }
                    } else {
                        // Create / edit custom emoji section
                        let prev_sz = 58.0 * s;
                        let prev_y = card.y + 58.0 * s;
                        let prev_rect = Rect::new(card.x + pad, prev_y, prev_sz, prev_sz);
                        layer.rounded(prev_rect, [8.0 * s; 4], color(0x283446), card);
                        let prev_in = Rect::new(
                            prev_rect.x + 1.0,
                            prev_rect.y + 1.0,
                            prev_rect.width - 2.0,
                            prev_rect.height - 2.0,
                        );
                        layer.rounded(prev_in, [7.0 * s; 4], color(0x141b26), card);
                        let cells = 6usize;
                        let cw_cell = prev_in.width / cells as f32;
                        let ch_cell = prev_in.height / cells as f32;
                        for ry in 0..cells {
                            for rx in 0..cells {
                                if (rx + ry) % 2 == 1 {
                                    layer.rect(
                                        Rect::new(
                                            prev_in.x + rx as f32 * cw_cell,
                                            prev_in.y + ry as f32 * ch_cell,
                                            cw_cell,
                                            ch_cell,
                                        ),
                                        color(0x202a39),
                                        prev_in,
                                    );
                                }
                            }
                        }
                        let preview_key = if self.renderer.image_size("__emoji_preview__").is_some() {
                            Some("__emoji_preview__".to_owned())
                        } else {
                            existing_attachment_id
                                .as_ref()
                                .filter(|id| self.renderer.image_size(id).is_some())
                                .cloned()
                        };
                        if let Some(pid) = preview_key {
                            if let Some(sz) = self.renderer.image_size(&pid) {
                                let img_box = Rect::new(
                                    prev_in.x + 4.0 * s,
                                    prev_in.y + 4.0 * s,
                                    prev_in.width - 8.0 * s,
                                    prev_in.height - 8.0 * s,
                                );
                                layer.image_contain(pid, img_box, sz, [4.0 * s; 4], card);
                            }
                        } else {
                            let isz = 22.0 * s;
                            layer.icon(
                                Icon::Image,
                                0x5c6f88,
                                Rect::new(
                                    prev_in.x + (prev_in.width - isz) * 0.5,
                                    prev_in.y + (prev_in.height - isz) * 0.5,
                                    isz,
                                    isz,
                                ),
                                card,
                            );
                        }
                        self.hit_rects.push((Hit::EmojiPickImage, prev_rect));

                        let field_x = prev_rect.x + prev_rect.width + 10.0 * s;
                        let field_w = (card.x + card.width - pad - field_x).max(120.0 * s);
                        let name_rect = Rect::new(field_x, prev_y, field_w, 32.0 * s);
                        name.draw(
                            &mut self.renderer,
                            &mut layer,
                            name_rect,
                            13.5 * s,
                            app_focused && self.focus == Focus::ModalField,
                            "emoji_name",
                            card,
                        );
                        self.hit_rects.push((Hit::ModalField(0), name_rect));

                        let has_image = raw_bytes.is_some() || existing_attachment_id.is_some();
                        let row2_y = prev_y + 38.0 * s;
                        let rm_w = 104.0 * s;
                        let pick_w = (field_w - rm_w - 8.0 * s).max(96.0 * s);
                        self.paint_button(
                            &mut layer,
                            Hit::EmojiPickImage,
                            Rect::new(field_x, row2_y, pick_w, 28.0 * s),
                            if has_image {
                                "Replace Image / GIF"
                            } else {
                                "Pick / Paste Image"
                            },
                            11.5 * s,
                            false,
                            card,
                        );
                        self.paint_button_styled(
                            &mut layer,
                            Hit::EmojiToggleRemoveBg,
                            Rect::new(field_x + pick_w + 8.0 * s, row2_y, rm_w, 28.0 * s),
                            if *remove_bg { "BG: Keyed" } else { "Remove BG" },
                            11.5 * s,
                            raw_bytes.is_some(),
                            *remove_bg,
                            card,
                        );

                        // Action + tolerance row
                        let row3_y = prev_y + 74.0 * s;
                        if *remove_bg {
                            self.renderer.centered_label(
                                &mut layer,
                                "Tolerance",
                                Rect::new(card.x + pad, row3_y, 62.0 * s, 28.0 * s),
                                11.5 * s,
                                color(0x9fb2c9),
                                false,
                                false,
                                card,
                            );
                            let minus_x = card.x + pad + 64.0 * s;
                            self.paint_button(
                                &mut layer,
                                Hit::EmojiBgTolerance(-5),
                                Rect::new(minus_x, row3_y, 28.0 * s, 28.0 * s),
                                "-",
                                13.0 * s,
                                false,
                                card,
                            );
                            let tol_lbl = format!("{}%", *bg_tolerance);
                            self.renderer.centered_label(
                                &mut layer,
                                &tol_lbl,
                                Rect::new(minus_x + 30.0 * s, row3_y, 40.0 * s, 28.0 * s),
                                11.5 * s,
                                color(0xe4edf8),
                                true,
                                true,
                                card,
                            );
                            self.paint_button(
                                &mut layer,
                                Hit::EmojiBgTolerance(5),
                                Rect::new(minus_x + 72.0 * s, row3_y, 28.0 * s, 28.0 * s),
                                "+",
                                13.0 * s,
                                false,
                                card,
                            );
                        }
                        let submit_w = 88.0 * s;
                        let submit_x = card.x + card.width - pad - submit_w;
                        let can_submit = !*busy && has_image && !name.text.trim().is_empty();
                        self.paint_button_styled(
                            &mut layer,
                            Hit::EmojiCreateSubmit,
                            Rect::new(submit_x, row3_y, submit_w, 28.0 * s),
                            if *busy {
                                "Saving..."
                            } else if is_editing {
                                "Save"
                            } else {
                                "Create"
                            },
                            12.5 * s,
                            can_submit,
                            true,
                            card,
                        );
                        if is_editing {
                            self.paint_button(
                                &mut layer,
                                Hit::EmojiCancelEdit,
                                Rect::new(submit_x - 76.0 * s, row3_y, 68.0 * s, 28.0 * s),
                                "Cancel",
                                12.0 * s,
                                false,
                                card,
                            );
                        }

                        let mut list_y = row3_y + 36.0 * s;
                        if let Some(err) = error.as_deref() {
                            self.renderer.label(
                                &mut layer,
                                err,
                                Vec2::new(card.x + pad, list_y),
                                11.5 * s,
                                color(0xeb7882),
                                false,
                                card,
                            );
                            list_y += 20.0 * s;
                        }
                        layer.rect(
                            Rect::new(card.x + pad, list_y, fw, 1.0),
                            color(0x253041),
                            card,
                        );
                        list_y += 10.0 * s;

                        let count_hdr = format!("SERVER EMOJIS ({})", self.custom_emojis.len());
                        self.renderer.label(
                            &mut layer,
                            &count_hdr,
                            Vec2::new(card.x + pad, list_y),
                            10.5 * s,
                            color(0x7c90a8),
                            true,
                            card,
                        );
                        list_y += 20.0 * s;

                        let list_h = (foot_y - list_y - 10.0 * s).max(40.0 * s);
                        let list_clip = Rect::new(card.x + pad, list_y, fw, list_h);
                        if self.custom_emojis.is_empty() {
                            self.renderer.centered_label(
                                &mut layer,
                                "No custom emojis yet.",
                                list_clip,
                                12.5 * s,
                                color(0x6e8098),
                                false,
                                true,
                                list_clip,
                            );
                        } else {
                            let my_id = self
                                .self_member
                                .as_ref()
                                .map(|m| m.id.clone())
                                .unwrap_or_default();
                            let emojis_snap = self.custom_emojis.clone();
                            let cols = 2usize;
                            let gap = 8.0 * s;
                            let col_w = (fw - gap) * 0.5;
                            let item_h = 36.0 * s;
                            for (idx, em) in emojis_snap.into_iter().enumerate() {
                                let c = idx % cols;
                                let r = idx / cols;
                                let iy = list_y + r as f32 * (item_h + 6.0 * s);
                                if iy + item_h > list_clip.y + list_clip.height {
                                    break;
                                }
                                let ix = card.x + pad + c as f32 * (col_w + gap);
                                let row_r = Rect::new(ix, iy, col_w, item_h);
                                let ins_hit = Hit::InsertEmojiShortcode(em.name.clone());
                                let hov = self.controls.is_hovered(&ins_hit);
                                let being_edited = editing_id.as_deref() == Some(em.id.as_str());
                                layer.rounded(
                                    row_r,
                                    [7.0 * s; 4],
                                    color(if being_edited {
                                        0x23384f
                                    } else if hov {
                                        0x223044
                                    } else {
                                        0x131a26
                                    }),
                                    list_clip,
                                );
                                let thumb_sz = 24.0 * s;
                                let thumb_r = Rect::new(
                                    row_r.x + 6.0 * s,
                                    row_r.y + (row_r.height - thumb_sz) * 0.5,
                                    thumb_sz,
                                    thumb_sz,
                                );
                                if let Some(sz) = self.renderer.image_size(&em.attachment_id) {
                                    layer.image_contain(
                                        em.attachment_id,
                                        thumb_r,
                                        sz,
                                        [3.0 * s; 4],
                                        list_clip,
                                    );
                                } else {
                                    layer.rounded(thumb_r, [4.0 * s; 4], color(0x253041), list_clip);
                                }
                                let mine = em.creator_id == my_id;
                                let act_w = if mine { 52.0 * s } else { 0.0 };
                                let ins_rect = Rect::new(
                                    row_r.x,
                                    row_r.y,
                                    (row_r.width - act_w).max(20.0),
                                    row_r.height,
                                );
                                let short = format!(":{}:", em.name);
                                self.renderer.centered_label_fit(
                                    &mut layer,
                                    &short,
                                    Rect::new(
                                        thumb_r.x + thumb_r.width + 6.0 * s,
                                        row_r.y,
                                        (ins_rect.width - thumb_sz - 14.0 * s).max(16.0),
                                        row_r.height,
                                    ),
                                    12.0 * s,
                                    color(0xdce8f8),
                                    false,
                                    false,
                                    intersect(ins_rect, list_clip),
                                );
                                self.hit_rects.push((ins_hit, intersect(ins_rect, list_clip)));
                                if mine {
                                    let edit_r = Rect::new(
                                        row_r.x + row_r.width - 50.0 * s,
                                        row_r.y + (row_r.height - 24.0 * s) * 0.5,
                                        24.0 * s,
                                        24.0 * s,
                                    );
                                    self.paint_icon_button(
                                        &mut layer,
                                        Hit::EditCustomEmoji(em.id.clone()),
                                        edit_r,
                                        Icon::Edit,
                                        12.5 * s,
                                        true,
                                        being_edited,
                                        false,
                                        false,
                                        list_clip,
                                    );
                                    let del_r = Rect::new(
                                        row_r.x + row_r.width - 25.0 * s,
                                        row_r.y + (row_r.height - 24.0 * s) * 0.5,
                                        24.0 * s,
                                        24.0 * s,
                                    );
                                    self.paint_icon_button(
                                        &mut layer,
                                        Hit::DeleteCustomEmoji(em.id),
                                        del_r,
                                        Icon::Trash,
                                        12.5 * s,
                                        true,
                                        false,
                                        true,
                                        false,
                                        list_clip,
                                    );
                                }
                            }
                        }
                    }

                    self.paint_button(
                        &mut layer,
                        Hit::ModalCancel,
                        Rect::new(card.x + card.width - pad - 88.0 * s, foot_y, 88.0 * s, 32.0 * s),
                        "Close",
                        12.5 * s,
                        false,
                        card,
                    );
                }
            }
            self.modal = Some(modal);
        }

        // Full-window drag-and-drop indicator overlay
        if self.drag_hover {
            layer.above();
            layer.rect(layout.screen, color_alpha(0x0b1018, 0.78), layout.screen);
            let box_w = (320.0 * s).min(layout.screen.width - 40.0 * s);
            let box_h = 120.0 * s;
            let drop_box = Rect::new(
                layout.screen.x + (layout.screen.width - box_w) * 0.5,
                layout.screen.y + (layout.screen.height - box_h) * 0.5,
                box_w,
                box_h,
            );
            layer.rounded(drop_box, [14.0 * s; 4], color(0x67d4ff), layout.screen);
            layer.rounded(
                Rect::new(
                    drop_box.x + 2.0,
                    drop_box.y + 2.0,
                    drop_box.width - 4.0,
                    drop_box.height - 4.0,
                ),
                [12.0 * s; 4],
                color(0x131c29),
                layout.screen,
            );
            self.renderer.centered_label(
                &mut layer,
                "Drop image or file to send",
                drop_box,
                16.0 * s,
                color(0xe6f6ff),
                true,
                true,
                drop_box,
            );
        }

        // Touch selection teardrops for the active text editor (composer, forum, or modal).
        if self.touch_selection_active
            && let Some(active_hit) = match self.focus {
                Focus::Composer => Some(Hit::Composer),
                Focus::ForumTitle => Some(Hit::ForumPostField(0)),
                Focus::ForumBody => Some(Hit::ForumPostField(1)),
                Focus::ModalField => Some(Hit::ModalField(modal_focused_field(&self.modal))),
                Focus::None => None,
            }
            && let Some(ed) = editor_for_hit_in(
                &active_hit,
                &mut self.modal,
                &mut self.forum_title,
                &mut self.forum_body,
                &mut self.composer,
            )
        {
            let handles = ed.selection_handles(&self.renderer.text);
            if !handles.is_empty() {
                layer.above();
                for (_is_start, caret, knob) in handles {
                    let stem_w = (2.0 * s).max(1.5);
                    layer.rect(
                        Rect::new(
                            caret.x - stem_w * 0.5,
                            caret.y,
                            stem_w,
                            caret.height + knob.height * 0.5,
                        ),
                        color(0x67d4ff),
                        layout.screen,
                    );
                    layer.rounded(knob, [knob.width * 0.5; 4], color(0x67d4ff), layout.screen);
                }
            }
        }

        // 7. Subtle toast notification pill (top-center of body)
        if self.modal.is_none() {
            if let Some((toast, _)) = self.toast.clone() {
                layer.above();
                let tw = self.renderer.measure_text(&toast, 12.0 * s, false).x + 24.0 * s;
                let th = 28.0 * s;
                let tr = Rect::new(
                    layout.body.x + (layout.body.width - tw) * 0.5,
                    layout.body.y + 10.0 * s,
                    tw,
                    th,
                );
                layer.rounded(tr, [14.0 * s; 4], color(0x28475e), layout.screen);
                let inner = Rect::new(tr.x + 1.0, tr.y + 1.0, tr.width - 2.0, tr.height - 2.0);
                layer.rounded(inner, [13.0 * s; 4], color(0x162938), layout.screen);
                self.renderer.centered_label(
                    &mut layer,
                    &toast,
                    tr,
                    12.0 * s,
                    color(0xd4ecff),
                    false,
                    true,
                    layout.screen,
                );
                self.hit_rects.push((Hit::DismissToast, tr));
            }
        }

        // 8. Always-visible small round Feedback button (top-right corner)
        if !matches!(self.modal, Some(Modal::Feedback { .. })) && self.media_viewer.is_none() {
            layer.above();
            let fb_rect = Rect::new(
                layout.screen.x + layout.screen.width - fb_d - 12.0 * s,
                layout.header.y + (layout.header.height - fb_d) * 0.5,
                fb_d,
                fb_d,
            );
            let hovered = self.controls.is_hovered(&Hit::FeedbackButton);
            let pressed = self.controls.is_pressed(&Hit::FeedbackButton);
            let border = if hovered { 0x67d4ff } else { 0x2f3d52 };
            let fill = if pressed {
                0x141d29
            } else if hovered {
                0x223146
            } else {
                0x1a2332
            };
            layer.rounded(fb_rect, [fb_d * 0.5; 4], color(border), layout.screen);
            let inner = Rect::new(
                fb_rect.x + 1.0,
                fb_rect.y + 1.0,
                fb_rect.width - 2.0,
                fb_rect.height - 2.0,
            );
            layer.rounded(inner, [fb_d * 0.5; 4], color(fill), layout.screen);
            let isz = 15.0 * s;
            layer.icon(
                Icon::Mail,
                if hovered { 0x67d4ff } else { 0xc5d4e8 },
                Rect::new(
                    fb_rect.x + (fb_rect.width - isz) * 0.5,
                    fb_rect.y + (fb_rect.height - isz) * 0.5,
                    isz,
                    isz,
                ),
                layout.screen,
            );
            self.hit_rects.push((Hit::FeedbackButton, fb_rect));
        }

        // 9. Full-screen GPU Media Viewer Overlay (Image lightbox with zoom/pan/loupe/rotate + Desktop/Android video viewer)
        if let Some(mut viewer) = self.media_viewer.take() {
            if !viewer.web_video_active
                && let Some(att) = viewer.current().cloned()
            {
                layer.above();
                let dismiss_fade = 1.0 - (viewer.touch_swipe_y / (260.0 * s)).clamp(0.0, 0.55);
                layer.rect(
                    layout.screen,
                    color_alpha(0x06090e, 0.92 * dismiss_fade),
                    layout.screen,
                );
                self.hit_rects.push((Hit::ViewerBackdrop, layout.screen));

                let compact_hud = (layout.screen.width / s) < 620.0;
                let top_h = 54.0 * s;
                let bot_h = 34.0 * s;
                let top_bar = Rect::new(layout.screen.x, layout.screen.y, layout.screen.width, top_h);
                layer.rect(top_bar, color_alpha(0x0c1119, 0.88), layout.screen);
                layer.rect(
                    Rect::new(top_bar.x, top_bar.y + top_bar.height - 1.0, top_bar.width, 1.0),
                    color(0x233042),
                    layout.screen,
                );

                let nav_pad = if viewer.items.len() > 1 && !compact_hud {
                    56.0 * s
                } else if compact_hud {
                    8.0 * s
                } else {
                    18.0 * s
                };
                let stage = Rect::new(
                    layout.screen.x + nav_pad,
                    layout.screen.y + top_h + 10.0 * s,
                    (layout.screen.width - nav_pad * 2.0).max(80.0),
                    (layout.screen.height - top_h - bot_h - 20.0 * s).max(80.0),
                );
                viewer.stage_rect = stage;

                let is_img = att.is_image();
                let img_dims = if is_img {
                    self.renderer.image_size(&att.id)
                } else {
                    None
                };

                // Right-side HUD buttons (compact on mobile/narrow so title never collides)
                let btn_sz = 30.0 * s;
                let mut rx = top_bar.x + top_bar.width - if compact_hud { 10.0 * s } else { 14.0 * s };
                let by = top_bar.y + (top_bar.height - btn_sz) * 0.5;
                let place_icon = |this: &mut Self, layer: &mut Layer, rx: &mut f32, hit: Hit, icon: Icon, active: bool| {
                    *rx -= btn_sz;
                    let r = Rect::new(*rx, by, btn_sz, btn_sz);
                    this.paint_icon_button(layer, hit, r, icon, 15.0 * s, true, active, false, false, top_bar);
                    *rx -= 6.0 * s;
                };
                place_icon(self, &mut layer, &mut rx, Hit::ViewerClose, Icon::Close, false);
                if !compact_hud {
                    place_icon(self, &mut layer, &mut rx, Hit::ViewerOpenExternal, Icon::ExternalLink, false);
                }
                place_icon(self, &mut layer, &mut rx, Hit::ViewerDownload, Icon::Download, false);
                if is_img {
                    place_icon(self, &mut layer, &mut rx, Hit::ViewerRotate, Icon::RotateCw, false);
                    if !compact_hud {
                        place_icon(
                            self,
                            &mut layer,
                            &mut rx,
                            Hit::ViewerToggleLoupe,
                            Icon::Search,
                            viewer.loupe || viewer.right_loupe,
                        );
                        place_icon(self, &mut layer, &mut rx, Hit::ViewerZoomIn, Icon::ZoomIn, false);
                    }
                    let pct = format!("{}%", (viewer.zoom * 100.0).round() as i32);
                    let pw = if compact_hud { 46.0 * s } else { 52.0 * s };
                    rx -= pw;
                    self.paint_button(
                        &mut layer,
                        Hit::ViewerZoomReset,
                        Rect::new(rx, by, pw, btn_sz),
                        &pct,
                        11.5 * s,
                        false,
                        top_bar,
                    );
                    rx -= 6.0 * s;
                    if !compact_hud {
                        place_icon(self, &mut layer, &mut rx, Hit::ViewerZoomOut, Icon::ZoomOut, false);
                    }
                }

                // Left-side filename + metadata (strictly fitted & clipped to remaining width)
                let meta_x = top_bar.x + if compact_hud { 12.0 * s } else { 16.0 * s };
                let meta_w = (rx - meta_x - 6.0 * s).max(0.0);
                if meta_w > 24.0 * s {
                    self.renderer.centered_label_fit(
                        &mut layer,
                        &att.filename,
                        Rect::new(meta_x, top_bar.y + 6.0 * s, meta_w, 22.0 * s),
                        if compact_hud { 13.0 * s } else { 14.0 * s },
                        color(0xf0f6ff),
                        true,
                        false,
                        top_bar,
                    );
                    let mut parts: Vec<String> = Vec::new();
                    if let Some((iw, ih)) = img_dims {
                        parts.push(format!("{iw}×{ih}"));
                    }
                    if let Some(dur) = self.video_durations.get(&att.id).copied().filter(|d| *d > 0.0) {
                        parts.push(fmt_duration(dur));
                    }
                    if att.size > 0 {
                        parts.push(fmt_size(att.size));
                    }
                    if viewer.items.len() > 1 {
                        parts.push(format!("{} / {}", viewer.index + 1, viewer.items.len()));
                    }
                    let sub = parts.join(" · ");
                    self.renderer.centered_label_fit(
                        &mut layer,
                        &sub,
                        Rect::new(meta_x, top_bar.y + 28.0 * s, meta_w, 18.0 * s),
                        11.0 * s,
                        color(0x8ba0ba),
                        false,
                        false,
                        top_bar,
                    );
                }

                // Center media stage
                if is_img {
                    if let Some((iw, ih)) = img_dims {
                        let (ew, eh) = if viewer.rot_turns % 2 == 1 {
                            (ih as f32, iw as f32)
                        } else {
                            (iw as f32, ih as f32)
                        };
                        let fit = (stage.width / ew).min(stage.height / eh).min(1.0);
                        let dw = ew * fit * viewer.zoom;
                        let dh = eh * fit * viewer.zoom;
                        let max_px = ((dw - stage.width) * 0.5).max(0.0);
                        let max_py = ((dh - stage.height) * 0.5).max(0.0);
                        viewer.pan.x = viewer.pan.x.clamp(-max_px, max_px);
                        viewer.pan.y = viewer.pan.y.clamp(-max_py, max_py);
                        let img_rect = Rect::new(
                            stage.x + (stage.width - dw) * 0.5 + viewer.pan.x + viewer.touch_swipe_x,
                            stage.y + (stage.height - dh) * 0.5 + viewer.pan.y + viewer.touch_swipe_y,
                            dw,
                            dh,
                        );
                        viewer.image_rect = img_rect;
                        layer.image_sub(
                            att.id.clone(),
                            img_rect,
                            [0.0, 0.0, 1.0, 1.0],
                            [0.0; 4],
                            viewer.rot_turns,
                            stage,
                        );
                        self.hit_rects.push((Hit::ViewerStage, intersect(img_rect, stage)));

                        // Circular Magnifying Glass Loupe!
                        let loupe_on = (viewer.loupe || viewer.right_loupe)
                            && contains(intersect(img_rect, stage), self.cursor);
                        if loupe_on {
                            layer.above();
                            let nx = ((self.cursor.x - img_rect.x) / img_rect.width.max(1.0)).clamp(0.0, 1.0);
                            let ny = ((self.cursor.y - img_rect.y) / img_rect.height.max(1.0)).clamp(0.0, 1.0);
                            let (u, v_coord) = match viewer.rot_turns & 3 {
                                0 => (nx, ny),
                                1 => (ny, 1.0 - nx),
                                2 => (1.0 - nx, 1.0 - ny),
                                _ => (1.0 - ny, nx),
                            };
                            let loupe_d = (186.0 * s).min(stage.width * 0.45).min(stage.height * 0.45);
                            let loupe_r = loupe_d * 0.5;
                            let extra_mag = 3.0f32;
                            let span_u = (loupe_d / (dw * extra_mag)).clamp(0.02, 0.5);
                            let span_v = (loupe_d / (dh * extra_mag)).clamp(0.02, 0.5);
                            let (su, sv) = if viewer.rot_turns % 2 == 1 {
                                (span_v, span_u)
                            } else {
                                (span_u, span_v)
                            };
                            let u0 = (u - su * 0.5).clamp(0.0, (1.0 - su).max(0.0));
                            let v0 = (v_coord - sv * 0.5).clamp(0.0, (1.0 - sv).max(0.0));
                            let lrect = Rect::new(
                                self.cursor.x - loupe_r,
                                self.cursor.y - loupe_r,
                                loupe_d,
                                loupe_d,
                            );
                            let outer = Rect::new(lrect.x - 3.0 * s, lrect.y - 3.0 * s, lrect.width + 6.0 * s, lrect.height + 6.0 * s);
                            layer.rounded(outer, [outer.width * 0.5; 4], color(0x67d4ff), layout.screen);
                            layer.rounded(lrect, [loupe_r; 4], color(0x0b1017), layout.screen);
                            layer.image_sub(
                                att.id.clone(),
                                lrect,
                                [u0, v0, (u0 + su).min(1.0), (v0 + sv).min(1.0)],
                                [loupe_r; 4],
                                viewer.rot_turns,
                                layout.screen,
                            );
                            layer.above();
                            let ch_len = 8.0 * s;
                            layer.rect(
                                Rect::new(self.cursor.x - ch_len, self.cursor.y - 0.75, ch_len * 2.0, 1.5),
                                color_alpha(0x67d4ff, 0.65),
                                layout.screen,
                            );
                            layer.rect(
                                Rect::new(self.cursor.x - 0.75, self.cursor.y - ch_len, 1.5, ch_len * 2.0),
                                color_alpha(0x67d4ff, 0.65),
                                layout.screen,
                            );
                        }
                    } else {
                        self.renderer.centered_label(
                            &mut layer,
                            "Loading image...",
                            stage,
                            14.5 * s,
                            color(0x9fb2c9),
                            false,
                            true,
                            stage,
                        );
                    }
                } else {
                    // Desktop in-app GPU video player (ffmpeg + cpal + yuv_pipeline) or poster fallback
                    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                    let desktop_vid = self.video_player.as_ref().map(|p| {
                        (
                            p.dimensions(),
                            p.position_secs(),
                            p.duration_secs(),
                            p.is_paused(),
                            p.is_muted(),
                            p.volume(),
                            p.speed(),
                            p.looping(),
                        )
                    });
                    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
                    let desktop_vid: Option<((u32, u32), f32, f32, bool, bool, f32, f32, bool)> = None;

                    if let Some(((vw, vh), pos_s, dur_s, paused, muted, vol, speed, looping)) = desktop_vid {
                        let ctrl_h = 68.0 * s;
                        let vid_area = Rect::new(
                            stage.x,
                            stage.y,
                            stage.width,
                            (stage.height - ctrl_h - 8.0 * s).max(80.0),
                        );
                        let fit = (vid_area.width / vw.max(1) as f32)
                            .min(vid_area.height / vh.max(1) as f32);
                        let dw = (vw as f32 * fit).max(1.0);
                        let dh = (vh as f32 * fit).max(1.0);
                        let vrect = Rect::new(
                            vid_area.x + (vid_area.width - dw) * 0.5,
                            vid_area.y + (vid_area.height - dh) * 0.5,
                            dw,
                            dh,
                        );
                        layer.rounded(vrect, [8.0 * s; 4], color(0x000000), vid_area);
                        if self.renderer.image_size("video:player").is_some() {
                            layer.image_rounded("video:player".into(), vrect, [8.0 * s; 4], vid_area);
                        } else {
                            let poster_key = format!("poster:{}", att.id);
                            if let Some(psz) = self.renderer.image_size(&poster_key) {
                                layer.image_cover(poster_key, vrect, psz, [8.0 * s; 4], vid_area);
                            }
                        }
                        if paused {
                            let play_d = 56.0 * s;
                            let play_r = Rect::new(
                                vrect.x + (vrect.width - play_d) * 0.5,
                                vrect.y + (vrect.height - play_d) * 0.5,
                                play_d,
                                play_d,
                            );
                            layer.rounded(play_r, [play_d * 0.5; 4], color_alpha(0x0b1018, 0.78), vid_area);
                            layer.icon(
                                Icon::Play,
                                0xffffff,
                                Rect::new(play_r.x + 16.0 * s, play_r.y + 14.0 * s, 28.0 * s, 28.0 * s),
                                vid_area,
                            );
                        }
                        self.hit_rects.push((Hit::ViewerStage, vrect));

                        // Sleek bottom video controls bar
                        let bar_w = stage.width.min(820.0 * s);
                        let bar = Rect::new(
                            stage.x + (stage.width - bar_w) * 0.5,
                            vid_area.y + vid_area.height + 8.0 * s,
                            bar_w,
                            ctrl_h,
                        );
                        layer.rounded(bar, [10.0 * s; 4], color(0x233042), layout.screen);
                        layer.rounded(
                            Rect::new(bar.x + 1.0, bar.y + 1.0, bar.width - 2.0, bar.height - 2.0),
                            [9.0 * s; 4],
                            color_alpha(0x0f151f, 0.94),
                            layout.screen,
                        );

                        // Interactive seek scrubber
                        let seek_hit_r = Rect::new(bar.x + 14.0 * s, bar.y + 6.0 * s, bar.width - 28.0 * s, 18.0 * s);
                        let track_h = 5.0 * s;
                        let track_r = Rect::new(
                            seek_hit_r.x,
                            seek_hit_r.y + (seek_hit_r.height - track_h) * 0.5,
                            seek_hit_r.width,
                            track_h,
                        );
                        layer.rounded(track_r, [track_h * 0.5; 4], color(0x253347), bar);
                        let frac = if dur_s > 0.0 { (pos_s / dur_s).clamp(0.0, 1.0) } else { 0.0 };
                        if frac > 0.0 {
                            layer.rounded(
                                Rect::new(track_r.x, track_r.y, (track_r.width * frac).max(track_h), track_h),
                                [track_h * 0.5; 4],
                                color(0x67d4ff),
                                bar,
                            );
                        }
                        let knob_d = 12.0 * s;
                        layer.rounded(
                            Rect::new(
                                track_r.x + track_r.width * frac - knob_d * 0.5,
                                track_r.y + (track_h - knob_d) * 0.5,
                                knob_d,
                                knob_d,
                            ),
                            [knob_d * 0.5; 4],
                            color(0xeef8ff),
                            bar,
                        );
                        self.video_seek_rect = track_r;
                        self.hit_rects.push((Hit::VideoSeek, seek_hit_r));

                        // Controls row
                        let row_y = bar.y + 30.0 * s;
                        let bh = 28.0 * s;
                        let mut lx = bar.x + 12.0 * s;
                        self.paint_button(
                            &mut layer,
                            Hit::VideoPlayPause,
                            Rect::new(lx, row_y, 64.0 * s, bh),
                            if paused { "Play" } else { "Pause" },
                            12.0 * s,
                            true,
                            bar,
                        );
                        lx += 72.0 * s;
                        let tstr = format!("{} / {}", fmt_duration(pos_s), fmt_duration(dur_s));
                        self.renderer.centered_label(
                            &mut layer,
                            &tstr,
                            Rect::new(lx, row_y, 112.0 * s, bh),
                            11.5 * s,
                            color(0xb8cae0),
                            false,
                            false,
                            bar,
                        );
                        lx += 116.0 * s;
                        self.paint_button(
                            &mut layer,
                            Hit::VideoMute,
                            Rect::new(lx, row_y, 60.0 * s, bh),
                            if muted { "Unmute" } else { "Mute" },
                            11.5 * s,
                            false,
                            bar,
                        );
                        lx += 66.0 * s;
                        self.paint_button(
                            &mut layer,
                            Hit::VideoVolDown,
                            Rect::new(lx, row_y, 26.0 * s, bh),
                            "-",
                            13.0 * s,
                            false,
                            bar,
                        );
                        lx += 30.0 * s;
                        let vpct = if muted { 0 } else { (vol * 100.0).round() as i32 };
                        self.renderer.centered_label(
                            &mut layer,
                            &format!("{vpct}%"),
                            Rect::new(lx, row_y, 40.0 * s, bh),
                            11.0 * s,
                            color(0x9fb3cb),
                            false,
                            true,
                            bar,
                        );
                        lx += 44.0 * s;
                        self.paint_button(
                            &mut layer,
                            Hit::VideoVolUp,
                            Rect::new(lx, row_y, 26.0 * s, bh),
                            "+",
                            13.0 * s,
                            false,
                            bar,
                        );

                        let loop_w = 56.0 * s;
                        let spd_w = 54.0 * s;
                        let loop_x = bar.x + bar.width - 12.0 * s - loop_w;
                        self.paint_button(
                            &mut layer,
                            Hit::VideoLoop,
                            Rect::new(loop_x, row_y, loop_w, bh),
                            "Loop",
                            11.5 * s,
                            looping,
                            bar,
                        );
                        let spd_label = if (speed - speed.round()).abs() < 0.01 {
                            format!("{}x", speed.round() as i32)
                        } else {
                            format!("{speed:.2}x")
                        };
                        self.paint_button(
                            &mut layer,
                            Hit::VideoSpeed,
                            Rect::new(loop_x - 8.0 * s - spd_w, row_y, spd_w, bh),
                            &spd_label,
                            11.5 * s,
                            false,
                            bar,
                        );
                    } else {
                        // Fallback Video Viewer Modal card (Android or desktop without ffmpeg)
                        let cw = stage.width.min(640.0 * s);
                        let ch = (cw * 9.0 / 16.0).min(stage.height - 64.0 * s).max(160.0 * s);
                        let card = Rect::new(
                            stage.x + (stage.width - cw) * 0.5,
                            stage.y + (stage.height - ch - 48.0 * s) * 0.5,
                            cw,
                            ch,
                        );
                        layer.rounded(card, [12.0 * s; 4], color(0x2d3e54), stage);
                        let inner = Rect::new(card.x + 1.0, card.y + 1.0, card.width - 2.0, card.height - 2.0);
                        let poster_key = format!("poster:{}", att.id);
                        if let Some(psz) = self.renderer.image_size(&poster_key) {
                            layer.image_cover(poster_key, inner, psz, [11.0 * s; 4], stage);
                        } else {
                            layer.rounded(inner, [11.0 * s; 4], color(0x0d121a), stage);
                        }
                        let play_d = 64.0 * s;
                        let play_r = Rect::new(
                            inner.x + (inner.width - play_d) * 0.5,
                            inner.y + (inner.height - play_d) * 0.5,
                            play_d,
                            play_d,
                        );
                        layer.rounded(play_r, [play_d * 0.5; 4], color_alpha(0x14537a, 0.90), stage);
                        layer.icon(
                            Icon::Play,
                            0xffffff,
                            Rect::new(play_r.x + 18.0 * s, play_r.y + 16.0 * s, 32.0 * s, 32.0 * s),
                            stage,
                        );
                        self.hit_rects.push((Hit::ViewerStage, card));

                        let btn_y = card.y + card.height + 14.0 * s;
                        let open_w = 186.0 * s;
                        let dl_w = 110.0 * s;
                        let total_bw = open_w + dl_w + 10.0 * s;
                        let bx = stage.x + (stage.width - total_bw) * 0.5;
                        self.paint_button(
                            &mut layer,
                            Hit::ViewerOpenExternal,
                            Rect::new(bx, btn_y, open_w, 34.0 * s),
                            "Play in System Player",
                            12.5 * s,
                            true,
                            layout.screen,
                        );
                        self.paint_button(
                            &mut layer,
                            Hit::ViewerDownload,
                            Rect::new(bx + open_w + 10.0 * s, btn_y, dl_w, 34.0 * s),
                            "Save As...",
                            12.5 * s,
                            false,
                            layout.screen,
                        );
                    }
                }

                // Gallery Prev / Next buttons (hide while zoomed in on compact/touch so image stays unobstructed)
                if viewer.items.len() > 1 && (!compact_hud || viewer.zoom <= 1.05) {
                    let nav_d = if compact_hud { 34.0 * s } else { 38.0 * s };
                    let ny = stage.y + (stage.height - nav_d) * 0.5;
                    self.paint_icon_button(
                        &mut layer,
                        Hit::ViewerPrev,
                        Rect::new(layout.screen.x + 10.0 * s, ny, nav_d, nav_d),
                        Icon::ChevronLeft,
                        20.0 * s,
                        true,
                        false,
                        false,
                        true,
                        layout.screen,
                    );
                    self.paint_icon_button(
                        &mut layer,
                        Hit::ViewerNext,
                        Rect::new(layout.screen.x + layout.screen.width - nav_d - 10.0 * s, ny, nav_d, nav_d),
                        Icon::ChevronRight,
                        20.0 * s,
                        true,
                        false,
                        false,
                        true,
                        layout.screen,
                    );
                }

                // Bottom hint strip (fitted & clipped; touch-friendly on mobile)
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                let has_desktop_vid = self.video_player.is_some();
                #[cfg(any(target_arch = "wasm32", target_os = "android"))]
                let has_desktop_vid = false;
                let touch_hint = self.last_input_touch || compact_hud;
                let hint = if is_img {
                    if touch_hint {
                        if viewer.items.len() > 1 {
                            "Pinch or double-tap to zoom  ·  Drag to pan  ·  Swipe to browse"
                        } else {
                            "Pinch or double-tap to zoom  ·  Drag to pan  ·  Pull down to close"
                        }
                    } else {
                        "Click or scroll to zoom  ·  Drag to pan  ·  Right-click or M: magnifying glass  ·  R: rotate  ·  ←/→ browse  ·  Esc close"
                    }
                } else if has_desktop_vid {
                    "Space/K: play/pause  ·  ←/→: ±5s  ·  J/L: ±10s  ·  M: mute  ·  ↑/↓: volume  ·  Shift+←/→: browse  ·  Esc close"
                } else if touch_hint {
                    "Tap video to play  ·  Pull down to close"
                } else {
                    "Click video to play in system player  ·  ←/→ browse  ·  Esc close"
                };
                self.renderer.centered_label_fit(
                    &mut layer,
                    hint,
                    Rect::new(
                        layout.screen.x + 12.0 * s,
                        layout.screen.y + layout.screen.height - bot_h,
                        (layout.screen.width - 24.0 * s).max(0.0),
                        bot_h,
                    ),
                    11.0 * s,
                    color(0x7c90a8),
                    false,
                    true,
                    layout.screen,
                );
            }
            self.media_viewer = Some(viewer);
        }

        self.renderer.submit(ctx, view, color(0x11151c), &layer);

        #[cfg(target_os = "android")]
        {
            if let Some((focus_key, multiline)) = self.focus_input_state() {
                if self.android_last_focus_key != focus_key {
                    self.android_last_focus_key = focus_key;
                    self.android_input_id = self.android_input_id.wrapping_add(1).max(1);
                    self.android_input_revision = self.android_input_revision.wrapping_add(1).max(1);
                }
                let has_stream = self.active_stream_key().is_some();
                let is_forum = self
                    .active_channel()
                    .is_some_and(|c| c.kind == ChannelKind::Forum);
                if let Some(ed) = active_input_in(
                    self.focus,
                    &mut self.modal,
                    self.forum_compose_open,
                    self.active_thread_id.is_none(),
                    is_forum,
                    &mut self.forum_title,
                    &mut self.forum_body,
                    has_stream,
                    &mut self.composer,
                ) && let Some(r) = ed.ime_rect(&self.renderer.text)
                {
                    self.android_caret_rect = r;
                }
                let caret = self.android_caret_rect;
                let _ = ctx.set_text_input(TextInputConfig {
                    id: self.android_input_id,
                    revision: self.android_input_revision,
                    caret_rect: PhysicalRect::new(caret.x, caret.y, caret.width, caret.height),
                    options: TextInputOptions {
                        multiline,
                        secure: false,
                    },
                });
                if std::mem::take(&mut self.android_keyboard_request) {
                    let _ = ctx.show_keyboard();
                }
                if std::mem::take(&mut self.android_text_menu_request) {
                    let _ = ctx.show_text_menu();
                }
            } else {
                self.android_last_focus_key = 0;
                self.android_keyboard_request = false;
                self.android_text_menu_request = false;
                let _ = ctx.clear_text_input();
            }
        }
    }

    #[cfg(target_os = "android")]
    fn viewport_changed(&mut self, ctx: &mut Ctx, _viewport: MobileViewport) {
        ctx.request_redraw();
    }

    #[cfg(target_os = "android")]
    fn text_input_request(
        &mut self,
        ctx: &mut Ctx,
        session_id: TextInputSessionId,
        request: TextInputRequest,
    ) -> TextInputResponse {
        if session_id.into_raw() != self.android_input_id {
            return match request {
                TextInputRequest::Apply(_) => {
                    TextInputResponse::Applied(TextInputApplyResult::StaleSession)
                }
                _ => TextInputResponse::Unsupported,
            };
        }
        let in_composer = self.modal.is_none() && self.focus == Focus::Composer;
        let Some(field) = self.active_input_mut() else {
            return TextInputResponse::Unsupported;
        };
        let to_platform_state = |ed: &Editor| {
            let (text_len, anchor, focus, composition) = ed.utf16_state();
            PlatformTextInputState {
                text_len,
                selection: TextSelection::new(anchor, focus),
                composition,
            }
        };
        let current = to_platform_state(field);
        match request {
            TextInputRequest::State => TextInputResponse::State(current),
            TextInputRequest::Read { range } => field
                .0
                .read_utf16(range)
                .map(|(actual, text)| {
                    TextInputResponse::Text(TextSnapshot {
                        range: actual,
                        text,
                        state: current,
                    })
                })
                .unwrap_or(TextInputResponse::Unsupported),
            TextInputRequest::Apply(TextInputEdit {
                replacement,
                selection,
                composition,
            }) => {
                let rep = replacement
                    .as_ref()
                    .map(|r| (r.range.clone(), r.text.as_str()));
                if !field.apply_utf16_edit(rep, selection.anchor, selection.focus, composition) {
                    return TextInputResponse::Applied(TextInputApplyResult::Rejected(current));
                }
                let state = to_platform_state(field);
                if selection.anchor == selection.focus {
                    self.touch_selection_active = false;
                }
                self.android_input_revision = self.android_input_revision.wrapping_add(1).max(1);
                if in_composer {
                    self.maybe_send_typing();
                }
                ctx.request_redraw();
                TextInputResponse::Applied(TextInputApplyResult::Applied(state))
            }
            TextInputRequest::RectForRange { .. } => TextInputResponse::Rect(None),
            TextInputRequest::IndexForPoint { .. } => TextInputResponse::Index(None),
            _ => TextInputResponse::Unsupported,
        }
    }
}

fn modal_focused_field(modal: &Option<Modal>) -> usize {
    match modal {
        Some(Modal::Settings { focused_field, .. })
        | Some(Modal::SetPassphrase { focused_field, .. })
        | Some(Modal::ConnectInvite(JoinStep::EnterInvite { focused_field, .. }))
        | Some(Modal::ConnectInvite(JoinStep::ChooseHandle { focused_field, .. })) => {
            *focused_field
        }
        _ => 0,
    }
}

fn set_modal_focused_field(modal: &mut Option<Modal>, idx: usize) {
    match modal {
        Some(Modal::Settings { focused_field, .. })
        | Some(Modal::SetPassphrase { focused_field, .. })
        | Some(Modal::ConnectInvite(JoinStep::EnterInvite { focused_field, .. }))
        | Some(Modal::ConnectInvite(JoinStep::ChooseHandle { focused_field, .. })) => {
            *focused_field = idx;
        }
        _ => {}
    }
}

fn active_input_in<'a>(
    focus: Focus,
    modal: &'a mut Option<Modal>,
    forum_compose_open: bool,
    no_active_thread: bool,
    is_forum_channel: bool,
    forum_title: &'a mut Editor,
    forum_body: &'a mut Editor,
    has_stream: bool,
    composer: &'a mut Editor,
) -> Option<&'a mut Editor> {
    if let Some(m) = modal {
        if focus != Focus::ModalField {
            return None;
        }
        return match m {
            Modal::ConnectInvite(JoinStep::EnterInvite {
                mode,
                focused_field,
                input,
                server_url,
                handle,
                passphrase,
                ..
            }) => {
                if *mode == 0 {
                    Some(input)
                } else {
                    match *focused_field {
                        1 => Some(server_url),
                        2 => Some(handle),
                        3 => Some(passphrase),
                        _ => Some(server_url),
                    }
                }
            }
            Modal::ConnectInvite(JoinStep::ChooseHandle {
                focused_field,
                handle,
                passphrase,
                ..
            }) => match *focused_field {
                1 => Some(passphrase),
                _ => Some(handle),
            },
            Modal::ConnectInvite(JoinStep::ResetPassphrase { passphrase, .. }) => Some(passphrase),
            Modal::ConnectInvite(_) => None,
            Modal::SetPassphrase {
                has_existing,
                focused_field,
                current,
                next,
                ..
            } => {
                if *has_existing && *focused_field == 0 {
                    Some(current)
                } else {
                    Some(next)
                }
            }
            Modal::Feedback { body, .. } => Some(body),
            Modal::ConfirmUpload { caption, .. } => Some(caption),
            Modal::ConfirmDelete { .. }
            | Modal::AvatarCrop { .. }
            | Modal::MemberProfile { .. } => None,
            Modal::Settings {
                focused_field,
                handle,
                bio,
                tr_base_url,
                tr_api_key,
                tr_model,
                tr_target_lang,
                tr_custom_headers,
                ..
            } => match *focused_field {
                0 => Some(handle),
                1 => Some(tr_base_url),
                2 => Some(tr_api_key),
                3 => Some(tr_model),
                4 => Some(tr_target_lang),
                5 => Some(tr_custom_headers),
                6 => Some(bio),
                _ => Some(handle),
            },
            Modal::EmojiManager { tab, search, name, .. } => {
                if *tab == 0 {
                    Some(search)
                } else {
                    Some(name)
                }
            }
        };
    }
    if forum_compose_open && no_active_thread && is_forum_channel {
        return match focus {
            Focus::ForumTitle => Some(forum_title),
            Focus::ForumBody => Some(forum_body),
            _ => None,
        };
    }
    if focus == Focus::Composer && has_stream {
        Some(composer)
    } else {
        None
    }
}

fn editor_for_hit_in<'a>(
    hit: &Hit,
    modal: &'a mut Option<Modal>,
    forum_title: &'a mut Editor,
    forum_body: &'a mut Editor,
    composer: &'a mut Editor,
) -> Option<&'a mut Editor> {
    match hit {
        Hit::Composer => Some(composer),
        Hit::ForumPostField(0) => Some(forum_title),
        Hit::ForumPostField(1) => Some(forum_body),
        Hit::ModalField(idx) => match modal.as_mut()? {
            Modal::ConnectInvite(JoinStep::EnterInvite {
                mode,
                input,
                server_url,
                handle,
                passphrase,
                ..
            }) => {
                if *mode == 0 {
                    Some(input)
                } else {
                    match *idx {
                        1 => Some(server_url),
                        2 => Some(handle),
                        3 => Some(passphrase),
                        _ => Some(server_url),
                    }
                }
            }
            Modal::ConnectInvite(JoinStep::ChooseHandle {
                handle, passphrase, ..
            }) => match *idx {
                1 => Some(passphrase),
                _ => Some(handle),
            },
            Modal::ConnectInvite(JoinStep::ResetPassphrase { passphrase, .. }) => Some(passphrase),
            Modal::SetPassphrase {
                has_existing,
                current,
                next,
                ..
            } => {
                if *has_existing && *idx == 0 {
                    Some(current)
                } else {
                    Some(next)
                }
            }
            Modal::Settings {
                handle,
                bio,
                tr_base_url,
                tr_api_key,
                tr_model,
                tr_target_lang,
                tr_custom_headers,
                ..
            } => match *idx {
                0 => Some(handle),
                1 => Some(tr_base_url),
                2 => Some(tr_api_key),
                3 => Some(tr_model),
                4 => Some(tr_target_lang),
                5 => Some(tr_custom_headers),
                6 => Some(bio),
                _ => Some(handle),
            },
            Modal::Feedback { body, .. } => Some(body),
            Modal::ConfirmUpload { caption, .. } => Some(caption),
            Modal::ConfirmDelete { .. }
            | Modal::AvatarCrop { .. }
            | Modal::MemberProfile { .. } => None,
            Modal::EmojiManager { tab, search, name, .. } => {
                if *tab == 0 {
                    Some(search)
                } else {
                    Some(name)
                }
            }
            _ => None,
        },
        _ => None,
    }
}

fn now_secs() -> f64 {
    Utc::now().timestamp_millis() as f64 / 1000.0
}

fn is_emoji_only_message(body: &str, custom_emojis: &[CustomEmoji]) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut count = 0usize;
    while i < bytes.len() {
        let rest = &trimmed[i..];
        let first_ch = rest.chars().next().unwrap();
        if first_ch.is_whitespace() {
            i += first_ch.len_utf8();
            continue;
        }
        if bytes[i] == b'<' {
            if let Some(rel_end) = trimmed[i..].find('>') {
                let tok = &trimmed[i..=i + rel_end];
                if let Some((em_name, em_id)) = parse_custom_emoji_token(tok)
                    && custom_emojis
                        .iter()
                        .any(|e| e.id == em_id || e.name.eq_ignore_ascii_case(em_name))
                {
                    count += 1;
                    if count > 6 {
                        return false;
                    }
                    i += rel_end + 1;
                    continue;
                }
            }
            return false;
        }
        if bytes[i] == b':' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len()
                && end - start < 32
                && (bytes[end].is_ascii_alphanumeric()
                    || bytes[end] == b'_'
                    || bytes[end] == b'-'
                    || bytes[end] == b'+')
            {
                end += 1;
            }
            if end - start >= 1
                && end < bytes.len()
                && bytes[end] == b':'
                && (custom_emojis
                    .iter()
                    .any(|e| e.name.eq_ignore_ascii_case(&trimmed[start..end]))
                    || lookup_standard_emoji(&trimmed[start..end]).is_some())
            {
                count += 1;
                if count > 6 {
                    return false;
                }
                i = end + 1;
                continue;
            }
            return false;
        }
        let g = rest.graphemes(true).next().unwrap();
        let has_emoji = g.chars().any(|c| {
            let u = c as u32;
            (0x1F000..=0x1FAFF).contains(&u)
                || (0x2600..=0x27BF).contains(&u)
                || (0x2300..=0x23FF).contains(&u)
                || c == '\u{FE0F}'
                || c == '\u{200D}'
        });
        if !has_emoji || g.chars().any(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
        count += 1;
        if count > 6 {
            return false;
        }
        i += g.len();
    }
    count > 0
}

fn is_text_previewable(att: &Attachment) -> bool {
    if att.is_image() || att.size == 0 || att.size > 128 * 1024 {
        return false;
    }
    let mime = att.mime.to_ascii_lowercase();
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json"
                | "application/toml"
                | "application/xml"
                | "application/javascript"
                | "application/x-sh"
        )
    {
        return true;
    }
    let ext = att
        .filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "txt" | "md" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "json" | "toml" | "yaml"
            | "yml" | "sh" | "bash" | "c" | "cpp" | "h" | "hpp" | "go" | "java" | "html" | "css"
            | "sql" | "log" | "cfg" | "ini" | "conf" | "xml" | "csv" | "diff" | "patch"
    )
}

fn preview_excerpt(text: &str, max_lines: usize) -> (String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        return (text.trim_end_matches(['\r', '\n']).to_owned(), 0);
    }
    let extra = lines.len() - max_lines;
    (lines[..max_lines].join("\n"), extra)
}

fn fmt_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn client_device_label() -> &'static str {
    if cfg!(target_arch = "wasm32") {
        "web-client"
    } else if cfg!(target_os = "android") {
        "android-client"
    } else {
        "desktop-client"
    }
}

fn parse_invite_input(raw: &str, default_origin: Option<&str>) -> Result<(String, String), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Paste an invite link or code");
    }
    if let Some((base, rest)) = trimmed.split_once("#invite=") {
        let code = rest
            .split(['&', '?', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or("")
            .trim();
        let url = base.trim().trim_end_matches('/');
        if code.is_empty() {
            return Err("Invite link is missing a code");
        }
        let server_url = if !url.is_empty() {
            url.to_owned()
        } else if let Some(origin) = default_origin {
            origin.trim_end_matches('/').to_owned()
        } else {
            return Err("Invite link is missing the server URL");
        };
        return Ok((server_url, code.to_owned()));
    }
    if let Some((base, rest)) = trimmed.rsplit_once("/invite/") {
        let code = rest
            .split(['/', '?', '#', '&', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or("")
            .trim();
        let url = base.trim().trim_end_matches('/');
        if code.is_empty() {
            return Err("Invite link is missing a code");
        }
        let server_url = if !url.is_empty() {
            url.to_owned()
        } else if let Some(origin) = default_origin {
            origin.trim_end_matches('/').to_owned()
        } else {
            return Err("Invite link is missing the server URL");
        };
        return Ok((server_url, code.to_owned()));
    }
    if let Some(origin) = default_origin {
        if trimmed.contains("://") {
            return Err("Invite link must be .../invite/<code>");
        }
        return Ok((origin.trim_end_matches('/').to_owned(), trimmed.to_owned()));
    }
    Err("Paste the full invite link (https://.../invite/...)")
}

fn fmt_ts(unix: i64) -> String {
    Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_default()
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn parse_file_uri(uri: &str) -> Option<std::path::PathBuf> {
    let trimmed = uri.trim();
    let rest = trimmed
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| trimmed.strip_prefix("file://").map(str::to_owned))?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    #[cfg(windows)]
    let decoded = decoded.strip_prefix('/').unwrap_or(&decoded).to_owned();
    Some(std::path::PathBuf::from(decoded))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn fmt_duration(secs: f32) -> String {
    let total = secs.max(0.0).round() as u32;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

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
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "ogv" => "video/ogg",
        "mkv" => "video/x-matroska",
        "txt" | "md" | "rs" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn process_emoji_image(
    raw: &[u8],
    remove_bg: bool,
    tolerance: u8,
) -> Result<(Vec<u8>, &'static str, &'static str), String> {
    // Animated GIF path: preserve animation while downscaling cleanly and keying corners.
    if raw.starts_with(b"GIF87a") || raw.starts_with(b"GIF89a") {
        if let Ok((sw, sh, frames)) = crate::img::decode_gif(raw, 240, 48 * 1024 * 1024) {
            if frames.len() > 1 {
                const MAX_GIF_DIM: u32 = 160;
                const MAX_GIF_FRAMES: usize = 90;
                let stride = (frames.len() + MAX_GIF_FRAMES - 1) / MAX_GIF_FRAMES;
                let (tw, th) = if sw > MAX_GIF_DIM || sh > MAX_GIF_DIM {
                    let scale = (MAX_GIF_DIM as f32 / sw.max(sh) as f32).min(1.0);
                    (
                        ((sw as f32 * scale).round() as u32).max(1),
                        ((sh as f32 * scale).round() as u32).max(1),
                    )
                } else {
                    (sw, sh)
                };
                let mut bg_rgb = None;
                if remove_bg {
                    let f0 = &frames[0].rgba;
                    let mut sum = [0u32; 3];
                    let mut cnt = 0u32;
                    for (cx, cy) in [
                        (0, 0),
                        (sw.saturating_sub(1), 0),
                        (0, sh.saturating_sub(1)),
                        (sw.saturating_sub(1), sh.saturating_sub(1)),
                    ] {
                        let i = (cy as usize * sw as usize + cx as usize) * 4;
                        if f0[i + 3] > 200 {
                            sum[0] += f0[i] as u32;
                            sum[1] += f0[i + 1] as u32;
                            sum[2] += f0[i + 2] as u32;
                            cnt += 1;
                        }
                    }
                    if cnt > 0 {
                        bg_rgb = Some([
                            (sum[0] / cnt) as u8,
                            (sum[1] / cnt) as u8,
                            (sum[2] / cnt) as u8,
                        ]);
                    }
                }
                let mut out_frames = Vec::with_capacity((frames.len() + stride - 1) / stride);
                for (idx, frame) in frames.into_iter().enumerate() {
                    if idx % stride != 0 {
                        continue;
                    }
                    let mut buf = if tw != sw || th != sh {
                        crate::img::resize_rgba(
                            sw,
                            sh,
                            &frame.rgba,
                            tw,
                            th,
                            crate::img::Filter::Lanczos3,
                        )
                    } else {
                        frame.rgba
                    };
                    if remove_bg {
                        remove_corner_bg(tw, th, &mut buf, bg_rgb, tolerance);
                    }
                    out_frames.push(crate::img::GifFrame {
                        rgba: buf,
                        delay_ms: frame.delay_ms.saturating_mul(stride as u32),
                    });
                }
                let out = crate::img::encode_gif(tw, th, &out_frames, 10)?;
                return Ok((out, "emoji.gif", "image/gif"));
            }
        }
    }

    let decoded = crate::img::decode_rgba(raw)?;
    const MAX_STATIC_DIM: u32 = 256;
    let (sw, sh) = (decoded.width, decoded.height);
    let (tw, th, mut rgba) = if sw > MAX_STATIC_DIM || sh > MAX_STATIC_DIM {
        let scale = (MAX_STATIC_DIM as f32 / sw.max(sh) as f32).min(1.0);
        let tw = ((sw as f32 * scale).round() as u32).max(1);
        let th = ((sh as f32 * scale).round() as u32).max(1);
        let resized = crate::img::resize_rgba(
            sw,
            sh,
            &decoded.data,
            tw,
            th,
            crate::img::Filter::Lanczos3,
        );
        (tw, th, resized)
    } else {
        (sw, sh, decoded.data)
    };
    if remove_bg {
        remove_corner_bg(tw, th, &mut rgba, None, tolerance);
    }
    let out = crate::img::encode_png(tw, th, &rgba)?;
    Ok((out, "emoji.png", "image/png"))
}

fn remove_corner_bg(w: u32, h: u32, rgba: &mut [u8], fixed_bg: Option<[u8; 3]>, tolerance: u8) {
    if w == 0 || h == 0 {
        return;
    }
    let px_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = (y as usize * w as usize + x as usize) * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    let bg = if let Some(c) = fixed_bg {
        c
    } else {
        let mut sum = [0u32; 3];
        let mut cnt = 0u32;
        for (cx, cy) in [
            (0, 0),
            (w - 1, 0),
            (0, h - 1),
            (w - 1, h - 1),
        ] {
            let p = px_at(rgba, cx, cy);
            if p[3] > 200 {
                sum[0] += p[0] as u32;
                sum[1] += p[1] as u32;
                sum[2] += p[2] as u32;
                cnt += 1;
            }
        }
        if cnt == 0 {
            return;
        }
        [
            (sum[0] / cnt) as u8,
            (sum[1] / cnt) as u8,
            (sum[2] / cnt) as u8,
        ]
    };

    let tol_f = (tolerance as f32 * 2.55).max(4.0);
    let dist_of = |p: [u8; 4]| -> f32 {
        let dr = p[0] as f32 - bg[0] as f32;
        let dg = p[1] as f32 - bg[1] as f32;
        let db = p[2] as f32 - bg[2] as f32;
        (dr * dr + dg * dg + db * db).sqrt()
    };

    let mut visited = vec![false; (w * h) as usize];
    let mut queue = std::collections::VecDeque::new();
    let push_seed = |x: u32,
                     y: u32,
                     rgba: &[u8],
                     visited: &mut [bool],
                     queue: &mut std::collections::VecDeque<(u32, u32)>| {
        let idx = (y * w + x) as usize;
        if visited[idx] {
            return;
        }
        let p = px_at(rgba, x, y);
        if p[3] < 16 || dist_of(p) <= tol_f {
            visited[idx] = true;
            queue.push_back((x, y));
        }
    };
    for x in 0..w {
        push_seed(x, 0, rgba, &mut visited, &mut queue);
        push_seed(x, h - 1, rgba, &mut visited, &mut queue);
    }
    for y in 0..h {
        push_seed(0, y, rgba, &mut visited, &mut queue);
        push_seed(w - 1, y, rgba, &mut visited, &mut queue);
    }

    while let Some((x, y)) = queue.pop_front() {
        rgba[(y as usize * w as usize + x as usize) * 4 + 3] = 0;
        let nbrs = [
            (x.wrapping_sub(1), y, x > 0),
            (x + 1, y, x + 1 < w),
            (x, y.wrapping_sub(1), y > 0),
            (x, y + 1, y + 1 < h),
        ];
        for (nx, ny, ok) in nbrs {
            if !ok {
                continue;
            }
            let nidx = (ny * w + nx) as usize;
            if visited[nidx] {
                continue;
            }
            let p = px_at(rgba, nx, ny);
            if p[3] < 16 || dist_of(p) <= tol_f {
                visited[nidx] = true;
                queue.push_back((nx, ny));
            }
        }
    }

    // Soft anti-aliased feather + color de-fringe on the 1-pixel rim bordering removed BG.
    let feather_hi = tol_f * 1.75;
    let feather_lo = tol_f * 0.85;
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            if visited[idx] {
                continue;
            }
            let mut touches_bg = false;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx >= 0 && nx < w as i32 && ny >= 0 && ny < h as i32 {
                        if visited[(ny as u32 * w + nx as u32) as usize] {
                            touches_bg = true;
                            break;
                        }
                    }
                }
                if touches_bg {
                    break;
                }
            }
            if !touches_bg {
                continue;
            }
            let i = idx * 4;
            let p = [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]];
            let d = dist_of(p);
            if d < feather_hi {
                let t = ((d - feather_lo) / (feather_hi - feather_lo).max(1.0)).clamp(0.0, 1.0);
                rgba[i + 3] = (p[3] as f32 * t).round() as u8;
                if t > 0.15 && t < 0.98 {
                    for c in 0..3 {
                        let fg = (p[c] as f32 - (1.0 - t) * bg[c] as f32) / t;
                        rgba[i + c] = fg.clamp(0.0, 255.0).round() as u8;
                    }
                }
            }
        }
    }
}

fn avatar_crop_uv(img_w: u32, img_h: u32, center_x: f32, center_y: f32, zoom: f32) -> (f32, f32, f32, f32) {
    let w = img_w.max(1) as f32;
    let h = img_h.max(1) as f32;
    let side = w.min(h) / zoom.clamp(1.0, 5.0);
    let u_span = (side / w).clamp(0.01, 1.0);
    let v_span = (side / h).clamp(0.01, 1.0);
    let cx = center_x.clamp(u_span * 0.5, 1.0 - u_span * 0.5);
    let cy = center_y.clamp(v_span * 0.5, 1.0 - v_span * 0.5);
    (cx - u_span * 0.5, cy - v_span * 0.5, u_span, v_span)
}

fn crop_avatar_png(
    raw_rgba: &[u8],
    img_w: u32,
    img_h: u32,
    center_x: f32,
    center_y: f32,
    zoom: f32,
) -> Result<Vec<u8>, String> {
    if img_w == 0 || img_h == 0 || raw_rgba.len() < (img_w as usize * img_h as usize * 4) {
        return Err("Invalid image buffer".into());
    }
    let (u0, v0, u_span, v_span) = avatar_crop_uv(img_w, img_h, center_x, center_y, zoom);
    let x0 = (u0 * img_w as f32).round().clamp(0.0, (img_w - 1) as f32) as u32;
    let y0 = (v0 * img_h as f32).round().clamp(0.0, (img_h - 1) as f32) as u32;
    let cw = ((u_span * img_w as f32).round() as u32).clamp(1, img_w - x0);
    let ch = ((v_span * img_h as f32).round() as u32).clamp(1, img_h - y0);
    let mut cropped = vec![0u8; cw as usize * ch as usize * 4];
    for row in 0..ch as usize {
        let src_start = ((y0 as usize + row) * img_w as usize + x0 as usize) * 4;
        let dst_start = row * cw as usize * 4;
        cropped[dst_start..dst_start + cw as usize * 4]
            .copy_from_slice(&raw_rgba[src_start..src_start + cw as usize * 4]);
    }
    let out_dim = 256u32;
    let resized = crate::img::resize_rgba(
        cw,
        ch,
        &cropped,
        out_dim,
        out_dim,
        crate::img::Filter::Lanczos3,
    );
    crate::img::encode_png(out_dim, out_dim, &resized)
}

#[cfg(all(test, not(any(target_arch = "wasm32", target_os = "android"))))]
mod tests {
    use super::*;

    #[test]
    fn crop_avatar_png_extracts_selected_quadrant() {
        let mut src = vec![0u8; 400 * 200 * 4];
        for y in 0..200 {
            for x in 0..400 {
                let i = (y * 400 + x) * 4;
                if x < 200 {
                    src[i..i + 4].copy_from_slice(&[220, 40, 40, 255]);
                } else {
                    src[i..i + 4].copy_from_slice(&[40, 80, 220, 255]);
                }
            }
        }
        let png = crop_avatar_png(&src, 400, 200, 0.75, 0.5, 1.0).unwrap();
        let dec = crate::img::decode_rgba(&png).unwrap();
        assert_eq!((dec.width, dec.height), (256, 256));
        let mid = (128 * 256 + 128) * 4;
        assert!(dec.data[mid + 2] > 180 && dec.data[mid] < 80);
    }

    #[test]
    fn parse_file_uri_decodes_spaces_and_unicode() {
        let p = parse_file_uri("file:///tmp/my%20meme%20%231.png").unwrap();
        assert_eq!(p.to_string_lossy(), "/tmp/my meme #1.png");
        assert!(parse_file_uri("https://example.com/a.png").is_none());
    }

    #[test]
    fn process_emoji_image_resamples_and_removes_corner_bg() {
        let mut src = vec![255u8; 600 * 400 * 4];
        for y in 120..280 {
            for x in 180..420 {
                let i = (y * 600 + x) * 4;
                src[i..i + 4].copy_from_slice(&[20, 180, 240, 255]);
            }
        }
        let raw = crate::img::encode_png(600, 400, &src).unwrap();

        let (out, filename, mime) = process_emoji_image(&raw, true, 18).unwrap();
        assert_eq!(filename, "emoji.png");
        assert_eq!(mime, "image/png");
        let decoded = crate::img::decode_rgba(&out).unwrap();
        assert_eq!(decoded.width, 256);
        assert!(decoded.height <= 256);
        assert_eq!(decoded.data[3], 0);
        let mid = ((decoded.height / 2) as usize * decoded.width as usize + 128) * 4;
        assert_eq!(decoded.data[mid + 3], 255);
    }

    #[test]
    fn parse_invite_input_accepts_path_and_legacy_hash() {
        assert_eq!(
            parse_invite_input("https://pburke.dev/vibecord/invite/AbC123_-xy", None).unwrap(),
            ("https://pburke.dev/vibecord".into(), "AbC123_-xy".into())
        );
        assert_eq!(
            parse_invite_input("https://pburke.dev/vibecord/#invite=legacy99", None).unwrap(),
            ("https://pburke.dev/vibecord".into(), "legacy99".into())
        );
        assert_eq!(
            parse_invite_input("shortCode", Some("https://pburke.dev/vibecord/")).unwrap(),
            ("https://pburke.dev/vibecord".into(), "shortCode".into())
        );
        assert!(parse_invite_input("https://pburke.dev/vibecord/invite/", None).is_err());
    }
}
