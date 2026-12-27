use sanscale::{Rect, Vec2};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Hit {
    ServerTab(usize),
    AddServer,
    SidebarToggle,
    Channel(String),
    VoiceChannel(String),
    VoiceMute,
    VoiceDeafen,
    VoiceShare,
    VoiceLeave,
    WatchStream { channel_id: String, device_id: String },
    ToggleStreamStage,
    CloseStreamStage,
    Thread(String),
    SidebarThread { channel_id: String, thread_id: String },
    TogglePinThread(String),
    ForumNewPostToggle,
    ForumPostField(usize),
    ForumPostPickThumbnail,
    ForumPostClearThumbnail,
    ForumPostAttach,
    ForumPostRemoveAttachment(usize),
    ForumPostSubmit,
    ForumPostCancel,
    BackToForum,
    TogglePinnedDrawer,
    JumpPinnedMessage(String),
    OpenSettings,
    SettingsTab(u8),
    SaveHandle,
    SaveBio,
    OpenMemberProfile(String),
    OpenProfileAvatar(String),
    ToggleTranslate,
    SaveTranslate,
    TestTranslate,
    ClearTranslateCache,
    PickAvatar,
    ClearAvatar,
    AvatarCropStage,
    AvatarCropZoom(i8),
    AdjustUiScale(i8),
    AdjustChatTextScale(i8),
    ResetScales,
    PairDevice,
    OpenPassphraseModal,
    ToggleRevokeOtherDevices,
    ConnectMode(u8),
    FeedbackButton,
    DismissToast,
    ConnStatus,
    Reconnect,
    CheckUpdate,
    TriggerUpdate,
    CopySelection,
    MessageBubble(String),
    ReplyMessage(String),
    EditMessage(String),
    DeleteMessage(String),
    PinMessage(String),
    CopyMessage(String),
    OpenReactionPicker(String),
    ToggleReaction { message_id: String, emoji: String },
    OpenEmojiPicker(Option<String>),
    OpenEmojiManager,
    EmojiModalTab(u8),
    EmojiPickImage,
    EmojiCreateSubmit,
    EmojiCancelEdit,
    EmojiToggleRemoveBg,
    EmojiBgTolerance(i8),
    EditCustomEmoji(String),
    DeleteCustomEmoji(String),
    InsertEmojiShortcode(String),
    InsertUnicodeEmoji(String),
    InsertMention(String),
    OpenAttachment(String),
    DownloadAttachment(String),
    CopyFilePreview(String),
    ToggleFilePreview(String),
    CancelReplyOrEdit,
    Composer,
    AttachFile,
    SendMessage,
    RemovePendingAttachment(usize),
    ViewerBackdrop,
    ViewerStage,
    ViewerClose,
    ViewerPrev,
    ViewerNext,
    ViewerZoomIn,
    ViewerZoomOut,
    ViewerZoomReset,
    ViewerToggleLoupe,
    ViewerRotate,
    ViewerDownload,
    ViewerOpenExternal,
    VideoPlayPause,
    VideoMute,
    VideoLoop,
    VideoSpeed,
    VideoVolDown,
    VideoVolUp,
    VideoSeek,
    ModalBackdrop,
    ModalCard,
    ModalField(usize),
    ModalSubmit,
    ModalCancel,
    ModalCopyUrl,
    ModalCopyCode,
}

#[derive(Default)]
pub struct Controls {
    pub hovered: Option<Hit>,
    pub pressed: Option<Hit>,
}

impl Controls {
    pub fn move_pointer(&mut self, hit: Option<Hit>) {
        self.hovered = hit;
    }

    pub fn press(&mut self, hit: Option<Hit>) {
        self.pressed = hit;
    }

    pub fn release(&mut self, hit: Option<Hit>) -> Option<Hit> {
        let activated = if self.pressed.is_some() && self.pressed == hit {
            self.pressed.clone()
        } else {
            None
        };
        self.pressed = None;
        activated
    }

    pub fn is_hovered(&self, target: &Hit) -> bool {
        self.hovered.as_ref() == Some(target)
    }

    pub fn is_pressed(&self, target: &Hit) -> bool {
        self.pressed.as_ref() == Some(target)
    }
}

pub struct Layout {
    pub screen: Rect,
    pub scale: f32,
    pub compact: bool,
    pub rail: Rect,
    pub sidebar: Rect,
    pub header: Rect,
    pub body: Rect,
    pub composer: Rect,
}

impl Layout {
    pub fn compute(
        viewport: Rect,
        scale: f32,
        show_rail: bool,
        sidebar_open: bool,
        composer_height: f32,
    ) -> Self {
        let s = scale.clamp(0.5, 4.0);
        let vx = viewport.x;
        let vy = viewport.y;
        let w = viewport.width.max(1.0);
        let h = viewport.height.max(1.0);
        let screen = Rect::new(vx, vy, w, h);
        let compact = (w / s) < 760.0;

        let rail_w = if show_rail && !compact { 54.0 * s } else { 0.0 };
        let side_w = if compact {
            if sidebar_open { (260.0 * s).min(w * 0.82) } else { 0.0 }
        } else {
            (236.0 * s).min((w - rail_w) * 0.35)
        };

        let header_h = 48.0 * s;
        let comp_h = if composer_height <= 0.0 {
            0.0
        } else {
            composer_height.clamp(56.0 * s, 180.0 * s)
        };

        let rail = Rect::new(vx, vy, rail_w, h);
        let sidebar = Rect::new(vx + rail_w, vy, side_w, h);
        let main_x = if compact { vx } else { vx + rail_w + side_w };
        let main_w = (vx + w - main_x).max(1.0);

        let header = Rect::new(main_x, vy, main_w, header_h);
        let composer = Rect::new(main_x, (vy + h - comp_h).max(vy + header_h), main_w, comp_h);
        let body = Rect::new(
            main_x,
            vy + header_h,
            main_w,
            (composer.y - (vy + header_h)).max(1.0),
        );

        Self {
            screen,
            scale: s,
            compact,
            rail,
            sidebar,
            header,
            body,
            composer,
        }
    }
}

pub fn hit_test(hits: &[(Hit, Rect)], point: Vec2) -> Option<Hit> {
    for (hit, rect) in hits.iter().rev() {
        if crate::render::contains(*rect, point) {
            return Some(hit.clone());
        }
    }
    None
}
