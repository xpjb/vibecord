use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberKind {
    User,
    Bot,
}

impl MemberKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bot => "bot",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Self::User),
            "bot" => Some(Self::Bot),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Text,
    Forum,
    Voice,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Forum => "forum",
            Self::Voice => "voice",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "text" => Some(Self::Text),
            "forum" => Some(Self::Forum),
            "voice" => Some(Self::Voice),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub handle: String,
    pub kind: MemberKind,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_attachment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub kind: ChannelKind,
    pub topic: String,
    pub position: i64,
    pub created_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    pub channel_id: String,
    pub title: String,
    pub author_id: String,
    pub created_at: i64,
    pub last_message_at: i64,
    pub message_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_attachment_id: Option<String>,
    #[serde(default)]
    pub excerpt: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        if matches!(
            self.mime.as_str(),
            "image/png"
                | "image/jpeg"
                | "image/webp"
                | "image/gif"
                | "image/avif"
                | "image/bmp"
        ) {
            return true;
        }
        matches!(
            self.filename
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "bmp"
        )
    }

    pub fn is_video(&self) -> bool {
        if matches!(
            self.mime.as_str(),
            "video/mp4"
                | "video/webm"
                | "video/quicktime"
                | "video/ogg"
                | "video/x-matroska"
        ) {
            return true;
        }
        matches!(
            self.filename
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "mp4" | "webm" | "mov" | "m4v" | "ogv" | "mkv"
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReactionGroup {
    pub emoji: String,
    pub member_ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CustomEmoji {
    pub id: String,
    pub name: String,
    pub attachment_id: String,
    pub creator_id: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    pub seq: i64,
    pub author_id: String,
    pub body: String,
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub reactions: Vec<ReactionGroup>,
    pub created_at: i64,
    pub edited_at: Option<i64>,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RtcSessionDesc {
    #[serde(rename = "type")]
    pub kind: String,
    pub sdp: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RtcIceCandidate {
    pub candidate: String,
    #[serde(rename = "sdpMid", default, skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    #[serde(
        rename = "sdpMLineIndex",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sdp_m_line_index: Option<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RtcSignalPayload {
    Sdp { sdp: RtcSessionDesc },
    Candidate { candidate: RtcIceCandidate },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VoiceParticipant {
    pub channel_id: String,
    pub member_id: String,
    pub device_id: String,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteKind {
    #[default]
    Join,
    Recovery,
    Pair,
}

impl InviteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Recovery => "recovery",
            Self::Pair => "pair",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "join" => Some(Self::Join),
            "recovery" => Some(Self::Recovery),
            "pair" => Some(Self::Pair),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InspectInviteRequest {
    pub code: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InspectInviteResponse {
    pub server_name: String,
    pub is_pair: bool,
    #[serde(default)]
    pub kind: InviteKind,
    pub member_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses_remaining: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RedeemInviteRequest {
    pub code: String,
    pub handle: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
    pub device_label: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub handle: String,
    pub passphrase: String,
    pub device_label: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetPassphraseRequest {
    #[serde(default)]
    pub current_passphrase: Option<String>,
    pub new_passphrase: String,
    #[serde(default)]
    pub revoke_other_devices: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RedeemInviteResponse {
    pub member: Member,
    pub device_id: String,
    pub access_token: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairDeviceRequest {
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairDeviceResponse {
    pub code: String,
    pub invite_url: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UploadAttachmentResponse {
    pub attachment: Attachment,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub label: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    pub server_name: String,
    pub public_url: String,
    #[serde(default)]
    pub auth_modes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SubmitFeedbackRequest {
    pub body: String,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub attachment_ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeedbackEntry {
    pub id: String,
    pub member_id: Option<String>,
    pub handle: String,
    pub body: String,
    pub context: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub created_at: i64,
    #[serde(default)]
    pub done_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminStatus {
    #[serde(default)]
    pub server_name: String,
    pub public_url: String,
    pub online_members: usize,
    pub total_members: usize,
    pub total_channels: usize,
    pub total_threads: i64,
    pub total_messages: i64,
    pub blob_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminCreateInviteRequest {
    pub kind: MemberKind,
    #[serde(default)]
    pub invite_kind: Option<InviteKind>,
    pub label: String,
    pub target_member_id: Option<String>,
    #[serde(default)]
    pub max_uses: Option<u32>,
    pub ttl_hours: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminCreateInviteResponse {
    pub id: String,
    pub code: String,
    pub invite_url: String,
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub max_uses: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminInviteSummary {
    pub id: String,
    pub kind: MemberKind,
    #[serde(default)]
    pub invite_kind: InviteKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub target_member_id: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub max_uses: Option<u32>,
    #[serde(default)]
    pub use_count: u32,
    pub redeemed_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminDeviceSummary {
    pub id: String,
    pub member_id: String,
    pub label: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminMemberSummary {
    pub member: Member,
    pub online: bool,
    #[serde(default)]
    pub has_passphrase: bool,
    pub revoked_at: Option<i64>,
    pub devices: Vec<AdminDeviceSummary>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminCreateChannelRequest {
    pub name: String,
    pub kind: ChannelKind,
    pub topic: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdminReorderChannelsRequest {
    pub channel_ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Auth {
        token: String,
    },
    Subscribe {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        before_seq: Option<i64>,
        #[serde(default)]
        after_seq: Option<i64>,
        #[serde(default)]
        limit: Option<u32>,
    },
    MarkRead {
        channel_id: String,
        seq: i64,
    },
    ListThreads {
        channel_id: String,
    },
    CreateThread {
        channel_id: String,
        title: String,
        body: String,
        #[serde(default)]
        attachment_ids: Vec<String>,
        #[serde(default)]
        thumbnail_attachment_id: Option<String>,
        #[serde(default)]
        client_nonce: Option<String>,
    },
    SendMessage {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        reply_to: Option<String>,
        body: String,
        #[serde(default)]
        attachment_ids: Vec<String>,
        #[serde(default)]
        client_nonce: Option<String>,
    },
    EditMessage {
        message_id: String,
        body: String,
    },
    DeleteMessage {
        message_id: String,
    },
    ToggleReaction {
        message_id: String,
        emoji: String,
    },
    Typing {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    Ping,
    VoiceJoin {
        channel_id: String,
    },
    VoiceLeave,
    VoiceState {
        muted: bool,
        deafened: bool,
        streaming: bool,
    },
    RtcSignal {
        to_device_id: String,
        payload: RtcSignalPayload,
    },
    UpdateHandle {
        handle: String,
    },
    UpdateAvatar {
        #[serde(default)]
        attachment_id: Option<String>,
    },
    UpdateBio {
        bio: String,
    },
    TogglePinMessage {
        message_id: String,
    },
    SetThreadPinned {
        thread_id: String,
        pinned: bool,
    },
    UpdateThreadThumbnail {
        thread_id: String,
        #[serde(default)]
        thumbnail_attachment_id: Option<String>,
    },
    CreateEmoji {
        name: String,
        attachment_id: String,
    },
    UpdateEmoji {
        emoji_id: String,
        name: String,
        attachment_id: String,
    },
    DeleteEmoji {
        emoji_id: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    Hello {
        #[serde(default = "default_protocol_version")]
        protocol_version: u32,
        #[serde(default)]
        server_name: String,
        member: Member,
        device_id: String,
        channels: Vec<Channel>,
        members: Vec<Member>,
        online_member_ids: Vec<String>,
        #[serde(default)]
        voice_participants: Vec<VoiceParticipant>,
        #[serde(default)]
        ice_servers: Vec<IceServer>,
        #[serde(default)]
        recent_threads: Vec<Thread>,
        #[serde(default)]
        pinned_thread_ids: Vec<String>,
        #[serde(default)]
        custom_emojis: Vec<CustomEmoji>,
        #[serde(default)]
        read_states: HashMap<String, i64>,
        #[serde(default)]
        has_passphrase: bool,
    },
    ReadStateUpdated {
        channel_id: String,
        seq: i64,
    },
    History {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        messages: Vec<Message>,
        has_more: bool,
        #[serde(default)]
        pinned_messages: Vec<Message>,
    },
    Threads {
        channel_id: String,
        threads: Vec<Thread>,
    },
    ThreadCreated {
        thread: Thread,
        first_message: Message,
        #[serde(default)]
        client_nonce: Option<String>,
    },
    ThreadUpdated {
        thread: Thread,
    },
    PinnedThreadsUpdated {
        thread_ids: Vec<String>,
    },
    MessageCreated {
        message: Message,
        #[serde(default)]
        client_nonce: Option<String>,
    },
    MessageUpdated {
        message: Message,
    },
    MessageDeleted {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        message_id: String,
    },
    ReactionUpdated {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        message_id: String,
        reactions: Vec<ReactionGroup>,
    },
    ChannelCreated {
        channel: Channel,
    },
    ChannelDeleted {
        channel_id: String,
    },
    ChannelsReordered {
        channels: Vec<Channel>,
    },
    Presence {
        member_id: String,
        online: bool,
    },
    Typing {
        channel_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        member_id: String,
    },
    MemberJoined {
        member: Member,
    },
    MemberUpdated {
        member: Member,
    },
    MemberRevoked {
        member_id: String,
    },
    EmojiCreated {
        emoji: CustomEmoji,
    },
    EmojiUpdated {
        emoji: CustomEmoji,
    },
    EmojiDeleted {
        emoji_id: String,
    },
    VoiceUpdated {
        participants: Vec<VoiceParticipant>,
    },
    RtcSignal {
        from_device_id: String,
        from_member_id: String,
        payload: RtcSignalPayload,
    },
    Pong,
    Error {
        code: String,
        message: String,
    },
}

pub fn normalize_handle(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || trimmed.len() > 32 {
        return Err("handle must be 2 to 32 characters");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err("handle may use letters, digits, '_', '-', and '.'");
    }
    Ok(trimmed.to_owned())
}

pub fn normalize_channel_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().trim_start_matches('#').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err("channel name must be 1 to 32 characters");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err("channel name may use lowercase letters, digits, '-' and '_'");
    }
    Ok(trimmed)
}

pub fn normalize_emoji_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().trim_matches(':').to_ascii_lowercase();
    if trimmed.len() < 2 || trimmed.len() > 32 {
        return Err("emoji name must be 2 to 32 characters");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err("emoji name may use letters, digits, '_' and '-'");
    }
    Ok(trimmed)
}

/// Parses a Discord-style custom emoji token `<:name:id>` or `<a:name:id>`, returning `(name, id)`.
pub fn parse_custom_emoji_token(raw: &str) -> Option<(&str, &str)> {
    let inner = raw.strip_prefix('<')?.strip_suffix('>')?;
    let rest = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))?;
    let (name, id) = rest.split_once(':')?;
    if name.len() < 2
        || name.len() > 32
        || id.is_empty()
        || id.len() > 64
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some((name, id))
}

pub fn normalize_reaction(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return Err("invalid reaction");
    }
    if let Some((name, id)) = parse_custom_emoji_token(trimmed) {
        let norm = normalize_emoji_name(name)?;
        let prefix = if trimmed.starts_with("<a:") { "<a:" } else { "<:" };
        return Ok(format!("{prefix}{norm}:{id}>"));
    }
    if trimmed.len() >= 3 && trimmed.starts_with(':') && trimmed.ends_with(':') {
        let name = normalize_emoji_name(trimmed)?;
        return Ok(format!(":{name}:"));
    }
    if trimmed.len() > 40 {
        return Err("invalid reaction");
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_frames_round_trip() {
        let frames = [
            ClientFrame::Auth {
                token: "tok".into(),
            },
            ClientFrame::CreateThread {
                channel_id: "ch1".into(),
                title: "Welcome".into(),
                body: "Hello **forum**".into(),
                attachment_ids: vec!["att1".into()],
                thumbnail_attachment_id: Some("att1".into()),
                client_nonce: Some("n1".into()),
            },
            ClientFrame::SendMessage {
                channel_id: "ch1".into(),
                thread_id: Some("th1".into()),
                reply_to: Some("m0".into()),
                body: "Reply".into(),
                attachment_ids: vec![],
                client_nonce: None,
            },
            ClientFrame::ToggleReaction {
                message_id: "m1".into(),
                emoji: "+1".into(),
            },
            ClientFrame::VoiceState {
                muted: false,
                deafened: false,
                streaming: true,
            },
        ];
        for frame in frames {
            let json = serde_json::to_string(&frame).unwrap();
            let decoded: ClientFrame = serde_json::from_str(&json).unwrap();
            assert_eq!(frame, decoded);
        }
    }

    #[test]
    fn validation_rules() {
        assert_eq!(normalize_handle("  alice_01 ").unwrap(), "alice_01");
        assert!(normalize_handle("a").is_err());
        assert!(normalize_handle("bad space").is_err());
        assert_eq!(normalize_channel_name(" #Dev-Chat ").unwrap(), "dev-chat");
        assert!(normalize_channel_name("bad name").is_err());
    }
}
