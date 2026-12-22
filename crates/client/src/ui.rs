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
    ToggleStreamStage,
    CloseStreamStage,
    Thread(String),
    ForumNewPostToggle,
    ForumPostField(usize),
    ForumPostSubmit,
    ForumPostCancel,
    BackToForum,
    OpenSettings,
    SaveHandle,
    PairDevice,
    OpenReleases,
    FeedbackButton,
    MessageBubble(String),
    ReplyMessage(String),
    EditMessage(String),
    DeleteMessage(String),
    CopyMessage(String),
    ToggleReaction { message_id: String, emoji: String },
    CancelReplyOrEdit,
    Composer,
    AttachFile,
    SendMessage,
    RemovePendingAttachment(usize),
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

#[derive(Clone, Debug, Default)]
pub struct TextInput {
    pub text: String,
    pub cursor: usize,
    pub multiline: bool,
}

impl TextInput {
    pub fn single(initial: impl Into<String>) -> Self {
        let text = initial.into();
        let cursor = text.len();
        Self {
            text,
            cursor,
            multiline: false,
        }
    }

    pub fn multi() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            multiline: true,
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn set(&mut self, s: impl Into<String>) {
        self.text = s.into();
        self.cursor = self.text.len();
    }

    pub fn insert(&mut self, s: &str) {
        let filtered: String = if self.multiline {
            s.chars()
                .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                .collect()
        } else {
            s.chars().filter(|c| !c.is_control()).collect()
        };
        if filtered.is_empty() {
            return;
        }
        let idx = self.cursor.min(self.text.len());
        self.text.insert_str(idx, &filtered);
        self.cursor = idx + filtered.len();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 || self.text.is_empty() {
            return;
        }
        let idx = self.cursor.min(self.text.len());
        if let Some((prev, _)) = self.text[..idx].char_indices().next_back() {
            self.text.drain(prev..idx);
            self.cursor = prev;
        }
    }

    pub fn delete(&mut self) {
        let idx = self.cursor.min(self.text.len());
        if idx >= self.text.len() {
            return;
        }
        if let Some(ch) = self.text[idx..].chars().next() {
            self.text.drain(idx..idx + ch.len_utf8());
        }
    }

    pub fn move_left(&mut self) {
        let idx = self.cursor.min(self.text.len());
        if let Some((prev, _)) = self.text[..idx].char_indices().next_back() {
            self.cursor = prev;
        }
    }

    pub fn move_right(&mut self) {
        let idx = self.cursor.min(self.text.len());
        if let Some(ch) = self.text[idx..].chars().next() {
            self.cursor = idx + ch.len_utf8();
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.len();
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
        let s = scale.max(1.0);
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
