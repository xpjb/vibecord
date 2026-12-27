use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;
use vibecord_proto::{
    AdminDeviceSummary, AdminInviteSummary, AdminMemberSummary, Attachment, Channel, ChannelKind,
    CustomEmoji, DeviceInfo, FeedbackEntry, InviteKind, Member, MemberKind, Message, ReactionGroup,
    Thread, normalize_channel_name, normalize_emoji_name, normalize_handle, normalize_reaction,
};

#[derive(Debug)]
pub enum StoreError {
    BadRequest(&'static str, String),
    Unauthorized(&'static str, String),
    Forbidden(&'static str, String),
    NotFound(&'static str, String),
    Conflict(&'static str, String),
    TooManyRequests(&'static str, String),
    Internal(String),
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(err.to_string())
    }
}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Internal(err.to_string())
    }
}

pub struct CreatedInvite {
    pub id: String,
    pub code: String,
    pub expires_at: Option<i64>,
    pub max_uses: Option<u32>,
}

pub struct InspectedInvite {
    pub kind: InviteKind,
    pub member_handle: Option<String>,
    pub expires_at: Option<i64>,
    pub uses_remaining: Option<u32>,
}

pub struct RedeemedInvite {
    pub member: Member,
    pub device_id: String,
    pub access_token: String,
    pub created_member: bool,
    pub revoked_device_ids: Vec<String>,
}

pub struct StoredAttachment {
    pub meta: Attachment,
    pub path: PathBuf,
}

pub struct StatusCounts {
    pub total_members: usize,
    pub total_channels: usize,
    pub total_threads: i64,
    pub total_messages: i64,
    pub blob_bytes: u64,
}

pub struct Store {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
    blob_dir: PathBuf,
}

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(data_dir)?;
        let blob_dir = data_dir.join("blobs");
        fs::create_dir_all(&blob_dir)?;

        let legacy_db = data_dir.join("vibenet.db");
        let db_path = if legacy_db.exists() {
            legacy_db
        } else {
            data_dir.join("vibecord.db")
        };
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000i64)?;

        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS members (
                id TEXT PRIMARY KEY,
                handle TEXT NOT NULL UNIQUE COLLATE NOCASE,
                kind TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                revoked_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS devices (
                id TEXT PRIMARY KEY,
                member_id TEXT NOT NULL REFERENCES members(id),
                label TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                created_at INTEGER NOT NULL,
                last_seen_at INTEGER,
                revoked_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS invites (
                id TEXT PRIMARY KEY,
                code_hash TEXT NOT NULL UNIQUE,
                kind TEXT NOT NULL,
                label TEXT NOT NULL,
                target_member_id TEXT REFERENCES members(id),
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                redeemed_at INTEGER,
                revoked_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS channels (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                kind TEXT NOT NULL,
                topic TEXT NOT NULL,
                position INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY,
                channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                author_id TEXT NOT NULL REFERENCES members(id),
                created_at INTEGER NOT NULL,
                last_message_at INTEGER NOT NULL,
                message_count INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_threads_channel ON threads(channel_id, last_message_at DESC);
            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                thread_id TEXT REFERENCES threads(id) ON DELETE CASCADE,
                reply_to_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
                seq INTEGER NOT NULL,
                author_id TEXT NOT NULL REFERENCES members(id),
                body TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                edited_at INTEGER,
                deleted_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_messages_stream ON messages(channel_id, thread_id, seq);
            CREATE TABLE IF NOT EXISTS reactions (
                message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                member_id TEXT NOT NULL REFERENCES members(id),
                emoji TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (message_id, member_id, emoji)
            );
            CREATE INDEX IF NOT EXISTS idx_reactions_msg ON reactions(message_id);
            CREATE TABLE IF NOT EXISTS attachments (
                id TEXT PRIMARY KEY,
                message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
                uploader_id TEXT NOT NULL REFERENCES members(id),
                filename TEXT NOT NULL,
                mime TEXT NOT NULL,
                size INTEGER NOT NULL,
                blake3_hex TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_attachments_msg ON attachments(message_id);
            CREATE TABLE IF NOT EXISTS feedback (
                id TEXT PRIMARY KEY,
                member_id TEXT REFERENCES members(id) ON DELETE SET NULL,
                handle TEXT NOT NULL,
                body TEXT NOT NULL,
                context TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS custom_emojis (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                attachment_id TEXT NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
                creator_id TEXT NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS read_states (
                member_id TEXT NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                last_read_seq INTEGER NOT NULL,
                PRIMARY KEY (member_id, channel_id)
            );
            ",
        )?;

        let _ = conn.execute(
            "ALTER TABLE messages ADD COLUMN reply_to_id TEXT REFERENCES messages(id) ON DELETE SET NULL",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE feedback ADD COLUMN attachment_ids_json TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE feedback ADD COLUMN done_at INTEGER",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE members ADD COLUMN avatar_attachment_id TEXT",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE members ADD COLUMN bio TEXT",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE threads ADD COLUMN thumbnail_attachment_id TEXT",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE messages ADD COLUMN pinned_at INTEGER",
            [],
        );
        let _ = conn.execute("ALTER TABLE members ADD COLUMN password_hash TEXT", []);
        let _ = conn.execute(
            "ALTER TABLE invites ADD COLUMN use_count INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE invites ADD COLUMN invite_kind TEXT NOT NULL DEFAULT 'join'",
            [],
        );
        let _ = conn.execute("ALTER TABLE invites ADD COLUMN display_code TEXT", []);
        if conn
            .execute("ALTER TABLE invites ADD COLUMN max_uses INTEGER", [])
            .is_ok()
        {
            let _ = conn.execute(
                "UPDATE invites SET max_uses = 1, use_count = CASE WHEN redeemed_at IS NOT NULL THEN 1 ELSE 0 END",
                [],
            );
            let _ = conn.execute(
                "UPDATE invites SET invite_kind = 'pair' WHERE target_member_id IS NOT NULL",
                [],
            );
        }
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS member_pinned_threads (
                member_id TEXT NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                pinned_at INTEGER NOT NULL,
                PRIMARY KEY (member_id, thread_id)
            );
            ",
        )?;

        let channel_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM channels", [], |r| r.get(0))?;
        if channel_count == 0 {
            let now = Utc::now().timestamp();
            conn.execute(
                "INSERT INTO channels (id, name, kind, topic, position, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![Uuid::new_v4().to_string(), "general", "text", "General chat", 0i64, now],
            )?;
            conn.execute(
                "INSERT INTO channels (id, name, kind, topic, position, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![Uuid::new_v4().to_string(), "forum", "forum", "Threaded discussions", 1i64, now],
            )?;
            conn.execute(
                "INSERT INTO channels (id, name, kind, topic, position, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![Uuid::new_v4().to_string(), "lounge", "voice", "Voice and screen-share lounge", 2i64, now],
            )?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: data_dir.to_path_buf(),
            blob_dir,
        })
    }

    pub fn create_invite(
        &self,
        kind: MemberKind,
        invite_kind: InviteKind,
        label: &str,
        target_member_id: Option<&str>,
        max_uses: Option<u32>,
        ttl_secs: Option<i64>,
    ) -> Result<CreatedInvite, StoreError> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().timestamp();
        let effective_kind = if target_member_id.is_some() && invite_kind == InviteKind::Join {
            InviteKind::Pair
        } else {
            invite_kind
        };
        if matches!(effective_kind, InviteKind::Recovery | InviteKind::Pair)
            && target_member_id.is_none()
        {
            return Err(StoreError::BadRequest(
                "missing_target_member",
                "recovery and pair links require a target member".into(),
            ));
        }
        let effective_max_uses = if matches!(effective_kind, InviteKind::Recovery | InviteKind::Pair)
        {
            Some(1)
        } else {
            max_uses.filter(|&m| m > 0)
        };
        let expires_at = ttl_secs.map(|s| now + s.clamp(60, 365 * 86400));
        let expires_at_db = expires_at.unwrap_or(0);
        if let Some(member_id) = target_member_id {
            let exists: Option<Option<i64>> = conn
                .query_row(
                    "SELECT revoked_at FROM members WHERE id = ?1",
                    params![member_id],
                    |r| r.get(0),
                )
                .optional()?;
            match exists {
                None => return Err(StoreError::NotFound("member_not_found", "member not found".into())),
                Some(Some(_)) => return Err(StoreError::BadRequest("member_revoked", "cannot target a revoked member".into())),
                Some(None) => {}
            }
        }
        let id = Uuid::new_v4().to_string();
        let code = if effective_kind == InviteKind::Join {
            mint_secret()[..12].to_owned()
        } else {
            mint_secret()
        };
        let display_code = (effective_kind == InviteKind::Join).then_some(code.as_str());
        let code_hash = hash_secret(&code);
        conn.execute(
            "INSERT INTO invites (id, code_hash, kind, invite_kind, label, display_code, target_member_id, max_uses, use_count, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10)",
            params![
                id,
                code_hash,
                kind.as_str(),
                effective_kind.as_str(),
                label.trim(),
                display_code,
                target_member_id,
                effective_max_uses.map(|m| m as i64),
                now,
                expires_at_db,
            ],
        )?;
        Ok(CreatedInvite {
            id,
            code,
            expires_at,
            max_uses: effective_max_uses,
        })
    }

    pub fn list_invites(&self) -> Result<Vec<AdminInviteSummary>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, kind, invite_kind, label, display_code, target_member_id, created_at, expires_at, max_uses, use_count, redeemed_at, revoked_at
             FROM invites ORDER BY created_at DESC LIMIT 200",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind_str: String = r.get(1)?;
            let inv_kind_str: String = r.get(2)?;
            let target_member_id: Option<String> = r.get(5)?;
            let expires_raw: i64 = r.get(7)?;
            let max_uses_raw: Option<i64> = r.get(8)?;
            let use_count_raw: i64 = r.get(9)?;
            let invite_kind = InviteKind::from_str(&inv_kind_str).unwrap_or_else(|| {
                if target_member_id.is_some() {
                    InviteKind::Pair
                } else {
                    InviteKind::Join
                }
            });
            Ok(AdminInviteSummary {
                id: r.get(0)?,
                kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                invite_kind,
                label: r.get(3)?,
                code: r.get(4)?,
                target_member_id,
                created_at: r.get(6)?,
                expires_at: (expires_raw > 0).then_some(expires_raw),
                max_uses: max_uses_raw.and_then(|v| (v > 0).then_some(v as u32)),
                use_count: use_count_raw.max(0) as u32,
                redeemed_at: r.get(10)?,
                revoked_at: r.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn revoke_invite(&self, invite_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().timestamp();
        let updated = conn.execute(
            "UPDATE invites SET revoked_at = COALESCE(revoked_at, ?1) WHERE id = ?2",
            params![now, invite_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("invite_not_found", "invite not found".into()));
        }
        Ok(())
    }

    pub fn inspect_invite(&self, code: &str) -> Result<InspectedInvite, StoreError> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().timestamp();
        let code_hash = hash_secret(code.trim());
        let invite: Option<(String, Option<String>, i64, Option<i64>, i64, Option<i64>, Option<i64>)> = conn
            .query_row(
                "SELECT invite_kind, target_member_id, expires_at, max_uses, use_count, redeemed_at, revoked_at
                 FROM invites WHERE code_hash = ?1",
                params![code_hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        let (inv_kind_str, target_member_id, expires_raw, max_uses_raw, use_count_raw, redeemed_at, revoked_at) =
            invite.ok_or_else(|| {
                StoreError::Unauthorized("invalid_invite", "invite code is invalid".into())
            })?;
        if revoked_at.is_some() {
            return Err(StoreError::Unauthorized("invite_revoked", "invite has been revoked".into()));
        }
        let max_uses = max_uses_raw.and_then(|v| (v > 0).then_some(v as u32));
        let use_count = use_count_raw.max(0) as u32;
        if let Some(limit) = max_uses {
            if use_count >= limit {
                return Err(StoreError::Unauthorized("invite_used", "invite has reached its usage limit".into()));
            }
        } else if redeemed_at.is_some() && target_member_id.is_some() {
            return Err(StoreError::Unauthorized("invite_used", "invite has already been redeemed".into()));
        }
        let expires_at = (expires_raw > 0).then_some(expires_raw);
        if expires_at.is_some_and(|exp| exp < now) {
            return Err(StoreError::Unauthorized("invite_expired", "invite has expired".into()));
        }
        let kind = InviteKind::from_str(&inv_kind_str).unwrap_or_else(|| {
            if target_member_id.is_some() {
                InviteKind::Pair
            } else {
                InviteKind::Join
            }
        });
        let uses_remaining = max_uses.map(|limit| limit.saturating_sub(use_count));
        if let Some(member_id) = target_member_id {
            let row: Option<(String, Option<i64>)> = conn
                .query_row(
                    "SELECT handle, revoked_at FROM members WHERE id = ?1",
                    params![member_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (handle, m_revoked) =
                row.ok_or_else(|| StoreError::NotFound("member_not_found", "target member missing".into()))?;
            if m_revoked.is_some() {
                return Err(StoreError::Forbidden("member_revoked", "member is revoked".into()));
            }
            Ok(InspectedInvite {
                kind,
                member_handle: Some(handle),
                expires_at,
                uses_remaining,
            })
        } else {
            Ok(InspectedInvite {
                kind,
                member_handle: None,
                expires_at,
                uses_remaining,
            })
        }
    }

    pub fn redeem_invite(
        &self,
        code: &str,
        handle: Option<&str>,
        passphrase: Option<&str>,
        device_label: &str,
    ) -> Result<RedeemedInvite, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();
        let code_hash = hash_secret(code.trim());

        let invite: Option<(
            String,
            String,
            String,
            Option<String>,
            i64,
            Option<i64>,
            i64,
            Option<i64>,
            Option<i64>,
        )> = tx
            .query_row(
                "SELECT id, kind, invite_kind, target_member_id, expires_at, max_uses, use_count, redeemed_at, revoked_at
                 FROM invites WHERE code_hash = ?1",
                params![code_hash],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()?;

        let (
            invite_id,
            kind_str,
            inv_kind_str,
            target_member_id,
            expires_raw,
            max_uses_raw,
            use_count_raw,
            redeemed_at,
            revoked_at,
        ) = invite.ok_or_else(|| {
            StoreError::Unauthorized("invalid_invite", "invite code is invalid".into())
        })?;

        if revoked_at.is_some() {
            return Err(StoreError::Unauthorized("invite_revoked", "invite has been revoked".into()));
        }
        let max_uses = max_uses_raw.and_then(|v| (v > 0).then_some(v as u32));
        let use_count = use_count_raw.max(0) as u32;
        if let Some(limit) = max_uses {
            if use_count >= limit {
                return Err(StoreError::Unauthorized("invite_used", "invite has reached its usage limit".into()));
            }
        } else if redeemed_at.is_some() && target_member_id.is_some() {
            return Err(StoreError::Unauthorized("invite_used", "invite has already been redeemed".into()));
        }
        if expires_raw > 0 && expires_raw < now {
            return Err(StoreError::Unauthorized("invite_expired", "invite has expired".into()));
        }

        let invite_kind = InviteKind::from_str(&inv_kind_str).unwrap_or_else(|| {
            if target_member_id.is_some() {
                InviteKind::Pair
            } else {
                InviteKind::Join
            }
        });

        let mut revoked_device_ids = Vec::new();
        let (member, created_member) = if let Some(member_id) = target_member_id {
            let row: Option<(String, String, String, i64, Option<i64>, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT id, handle, kind, created_at, revoked_at, avatar_attachment_id, bio FROM members WHERE id = ?1",
                    params![member_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                )
                .optional()?;
            let (id, handle, mk, created_at, m_revoked, avatar_attachment_id, bio) =
                row.ok_or_else(|| StoreError::NotFound("member_not_found", "target member missing".into()))?;
            if m_revoked.is_some() {
                return Err(StoreError::Forbidden("member_revoked", "member is revoked".into()));
            }
            if invite_kind == InviteKind::Recovery {
                let raw_pass = passphrase.map(str::trim).unwrap_or("");
                if raw_pass.is_empty() {
                    return Err(StoreError::BadRequest(
                        "passphrase_required",
                        "recovery link requires setting a new passphrase (min 8 characters)".into(),
                    ));
                }
                let hash = hash_passphrase(raw_pass)?;
                tx.execute(
                    "UPDATE members SET password_hash = ?1 WHERE id = ?2",
                    params![hash, id],
                )?;
                let mut d_stmt = tx.prepare(
                    "SELECT id FROM devices WHERE member_id = ?1 AND revoked_at IS NULL",
                )?;
                let old_ids: Vec<String> = d_stmt
                    .query_map(params![id], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                drop(d_stmt);
                tx.execute(
                    "UPDATE devices SET revoked_at = COALESCE(revoked_at, ?1) WHERE member_id = ?2",
                    params![now, id],
                )?;
                revoked_device_ids = old_ids;
            }
            (
                Member {
                    id,
                    handle,
                    kind: MemberKind::from_str(&mk).unwrap_or(MemberKind::User),
                    created_at,
                    avatar_attachment_id,
                    bio,
                },
                false,
            )
        } else {
            let raw_handle = handle.unwrap_or("");
            let normalized = normalize_handle(raw_handle)
                .map_err(|msg| StoreError::BadRequest("invalid_handle", msg.into()))?;
            let taken: Option<String> = tx
                .query_row(
                    "SELECT id FROM members WHERE handle = ?1",
                    params![normalized],
                    |r| r.get(0),
                )
                .optional()?;
            if taken.is_some() {
                return Err(StoreError::Conflict("handle_taken", "handle is already in use".into()));
            }
            let password_hash = match passphrase.map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw_pass) => Some(hash_passphrase(raw_pass)?),
                None => None,
            };
            let kind = MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User);
            let id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO members (id, handle, kind, created_at, password_hash) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, normalized, kind.as_str(), now, password_hash],
            )?;
            (
                Member {
                    id,
                    handle: normalized,
                    kind,
                    created_at: now,
                    avatar_attachment_id: None,
                    bio: None,
                },
                true,
            )
        };

        let device_id = Uuid::new_v4().to_string();
        let access_token = mint_secret();
        let token_hash = hash_secret(&access_token);
        let label = {
            let trimmed = device_label.trim();
            if trimmed.is_empty() {
                "device"
            } else {
                &trimmed[..trimmed.len().min(64)]
            }
        };

        tx.execute(
            "INSERT INTO devices (id, member_id, label, token_hash, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![device_id, member.id, label, token_hash, now],
        )?;
        let next_uses = use_count.saturating_add(1);
        let mark_redeemed = max_uses.is_some_and(|limit| next_uses >= limit);
        if mark_redeemed {
            tx.execute(
                "UPDATE invites SET use_count = ?1, redeemed_at = ?2 WHERE id = ?3",
                params![next_uses as i64, now, invite_id],
            )?;
        } else {
            tx.execute(
                "UPDATE invites SET use_count = ?1 WHERE id = ?2",
                params![next_uses as i64, invite_id],
            )?;
        }
        tx.commit()?;

        Ok(RedeemedInvite {
            member,
            device_id,
            access_token,
            created_member,
            revoked_device_ids,
        })
    }

    pub fn login_with_passphrase(
        &self,
        handle: &str,
        passphrase: &str,
        device_label: &str,
    ) -> Result<RedeemedInvite, StoreError> {
        let normalized = handle.trim().trim_start_matches('@');
        if normalized.is_empty() || passphrase.trim().is_empty() {
            return Err(StoreError::Unauthorized(
                "invalid_credentials",
                "invalid handle or passphrase".into(),
            ));
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(
            String,
            String,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
        )> = conn
            .query_row(
                "SELECT id, handle, kind, created_at, avatar_attachment_id, bio, revoked_at, password_hash
                 FROM members WHERE handle = ?1",
                params![normalized],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, handle, kind_str, created_at, avatar_attachment_id, bio, revoked_at, password_hash)) =
            row
        else {
            return Err(StoreError::Unauthorized(
                "invalid_credentials",
                "invalid handle or passphrase".into(),
            ));
        };
        if revoked_at.is_some() {
            return Err(StoreError::Forbidden(
                "member_revoked",
                "member is revoked".into(),
            ));
        }
        let Some(stored_hash) = password_hash.as_deref() else {
            return Err(StoreError::Unauthorized(
                "no_passphrase",
                "no passphrase set on this account yet — set one in Settings or use a recovery link".into(),
            ));
        };
        if !verify_passphrase(passphrase.trim(), stored_hash) {
            return Err(StoreError::Unauthorized(
                "invalid_credentials",
                "invalid handle or passphrase".into(),
            ));
        }
        let now = Utc::now().timestamp();
        let device_id = Uuid::new_v4().to_string();
        let access_token = mint_secret();
        let token_hash = hash_secret(&access_token);
        let label = {
            let trimmed = device_label.trim();
            if trimmed.is_empty() {
                "device"
            } else {
                &trimmed[..trimmed.len().min(64)]
            }
        };
        conn.execute(
            "INSERT INTO devices (id, member_id, label, token_hash, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![device_id, id, label, token_hash, now],
        )?;
        Ok(RedeemedInvite {
            member: Member {
                id,
                handle,
                kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                created_at,
                avatar_attachment_id,
                bio,
            },
            device_id,
            access_token,
            created_member: false,
            revoked_device_ids: Vec::new(),
        })
    }

    pub fn has_passphrase(&self, member_id: &str) -> Result<bool, StoreError> {
        let conn = self.conn.lock().unwrap();
        let hash: Option<Option<String>> = conn
            .query_row(
                "SELECT password_hash FROM members WHERE id = ?1",
                params![member_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(hash.flatten().is_some())
    }

    pub fn set_passphrase(
        &self,
        member_id: &str,
        current_device_id: &str,
        current_passphrase: Option<&str>,
        new_passphrase: &str,
        revoke_other_devices: bool,
    ) -> Result<Vec<String>, StoreError> {
        let new_pass = new_passphrase.trim();
        let new_hash = hash_passphrase(new_pass)?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let existing_hash: Option<Option<String>> = tx
            .query_row(
                "SELECT password_hash FROM members WHERE id = ?1 AND revoked_at IS NULL",
                params![member_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(existing_hash) = existing_hash else {
            return Err(StoreError::NotFound("member_not_found", "member not found".into()));
        };
        if let Some(stored) = existing_hash.as_deref() {
            let cur = current_passphrase.map(str::trim).unwrap_or("");
            if cur.is_empty() || !verify_passphrase(cur, stored) {
                return Err(StoreError::Unauthorized(
                    "invalid_passphrase",
                    "current passphrase is incorrect".into(),
                ));
            }
        }
        tx.execute(
            "UPDATE members SET password_hash = ?1 WHERE id = ?2",
            params![new_hash, member_id],
        )?;
        let mut revoked_ids = Vec::new();
        if revoke_other_devices {
            let now = Utc::now().timestamp();
            let mut stmt = tx.prepare(
                "SELECT id FROM devices WHERE member_id = ?1 AND id != ?2 AND revoked_at IS NULL",
            )?;
            revoked_ids = stmt
                .query_map(params![member_id, current_device_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            drop(stmt);
            tx.execute(
                "UPDATE devices SET revoked_at = COALESCE(revoked_at, ?1) WHERE member_id = ?2 AND id != ?3",
                params![now, member_id, current_device_id],
            )?;
        }
        tx.commit()?;
        Ok(revoked_ids)
    }

    pub fn authenticate_token(&self, token: &str) -> Result<(Member, String), StoreError> {
        let conn = self.conn.lock().unwrap();
        let token_hash = hash_secret(token.trim());
        let row: Option<(String, String, String, String, i64, Option<String>, Option<String>, Option<i64>, Option<i64>)> = conn
            .query_row(
                "SELECT d.id, m.id, m.handle, m.kind, m.created_at, m.avatar_attachment_id, m.bio, d.revoked_at, m.revoked_at
                 FROM devices d JOIN members m ON m.id = d.member_id
                 WHERE d.token_hash = ?1",
                params![token_hash],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()?;

        let (device_id, member_id, handle, kind_str, created_at, avatar_attachment_id, bio, d_revoked, m_revoked) = row
            .ok_or_else(|| StoreError::Unauthorized("invalid_token", "invalid bearer token".into()))?;
        if d_revoked.is_some() || m_revoked.is_some() {
            return Err(StoreError::Unauthorized("token_revoked", "access has been revoked".into()));
        }
        let now = Utc::now().timestamp();
        let _ = conn.execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2",
            params![now, device_id],
        );
        Ok((
            Member {
                id: member_id,
                handle,
                kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                created_at,
                avatar_attachment_id,
                bio,
            },
            device_id,
        ))
    }

    pub fn list_active_members(&self) -> Result<Vec<Member>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, handle, kind, created_at, avatar_attachment_id, bio FROM members WHERE revoked_at IS NULL ORDER BY handle ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind_str: String = r.get(2)?;
            Ok(Member {
                id: r.get(0)?,
                handle: r.get(1)?,
                kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                created_at: r.get(3)?,
                avatar_attachment_id: r.get(4)?,
                bio: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_members_admin(&self, online_ids: &[String]) -> Result<Vec<AdminMemberSummary>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut m_stmt = conn.prepare(
            "SELECT id, handle, kind, created_at, avatar_attachment_id, bio, revoked_at, password_hash FROM members ORDER BY created_at ASC",
        )?;
        let member_rows = m_stmt.query_map([], |r| {
            let kind_str: String = r.get(2)?;
            Ok((
                Member {
                    id: r.get(0)?,
                    handle: r.get(1)?,
                    kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                    created_at: r.get(3)?,
                    avatar_attachment_id: r.get(4)?,
                    bio: r.get(5)?,
                },
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<String>>(7)?.is_some(),
            ))
        })?;

        let mut d_stmt = conn.prepare(
            "SELECT id, member_id, label, created_at, last_seen_at, revoked_at FROM devices ORDER BY created_at ASC",
        )?;
        let device_rows = d_stmt.query_map([], |r| {
            Ok(AdminDeviceSummary {
                id: r.get(0)?,
                member_id: r.get(1)?,
                label: r.get(2)?,
                created_at: r.get(3)?,
                last_seen_at: r.get(4)?,
                revoked_at: r.get(5)?,
            })
        })?;

        let mut devices_all = Vec::new();
        for d in device_rows {
            devices_all.push(d?);
        }

        let mut out = Vec::new();
        for m in member_rows {
            let (member, revoked_at, has_passphrase) = m?;
            let online = online_ids.iter().any(|id| id == &member.id);
            let devices = devices_all
                .iter()
                .filter(|d| d.member_id == member.id)
                .cloned()
                .collect();
            out.push(AdminMemberSummary {
                member,
                online,
                has_passphrase,
                revoked_at,
                devices,
            });
        }
        Ok(out)
    }

    pub fn update_member_handle(
        &self,
        member_id: &str,
        raw_handle: &str,
    ) -> Result<Member, StoreError> {
        let handle = normalize_handle(raw_handle)
            .map_err(|msg| StoreError::BadRequest("invalid_handle", msg.into()))?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let taken: Option<String> = tx
            .query_row(
                "SELECT id FROM members WHERE LOWER(handle) = LOWER(?1) AND id != ?2 AND revoked_at IS NULL",
                params![handle, member_id],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(StoreError::Conflict(
                "handle_taken",
                format!("handle '{handle}' is already in use"),
            ));
        }
        let updated = tx.execute(
            "UPDATE members SET handle = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![handle, member_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("member_not_found", "member not found".into()));
        }
        let member: Member = tx.query_row(
            "SELECT id, handle, kind, created_at, avatar_attachment_id, bio FROM members WHERE id = ?1",
            params![member_id],
            |r| {
                let kind_str: String = r.get(2)?;
                Ok(Member {
                    id: r.get(0)?,
                    handle: r.get(1)?,
                    kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                    created_at: r.get(3)?,
                    avatar_attachment_id: r.get(4)?,
                    bio: r.get(5)?,
                })
            },
        )?;
        tx.commit()?;
        Ok(member)
    }

    pub fn update_member_avatar(
        &self,
        member_id: &str,
        attachment_id: Option<&str>,
    ) -> Result<Member, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if let Some(att_id) = attachment_id {
            let row: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT uploader_id, filename, mime FROM attachments WHERE id = ?1",
                    params![att_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (uploader_id, filename, mime) = row.ok_or_else(|| {
                StoreError::BadRequest("invalid_attachment", "avatar attachment not found".into())
            })?;
            if uploader_id != member_id {
                return Err(StoreError::Forbidden(
                    "attachment_unavailable",
                    "avatar must be uploaded by the member".into(),
                ));
            }
            let att = Attachment {
                id: att_id.to_owned(),
                filename,
                mime,
                size: 0,
            };
            if !att.is_image() {
                return Err(StoreError::BadRequest(
                    "invalid_avatar",
                    "avatar must be an image file".into(),
                ));
            }
        }
        let updated = tx.execute(
            "UPDATE members SET avatar_attachment_id = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![attachment_id, member_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("member_not_found", "member not found".into()));
        }
        let member: Member = tx.query_row(
            "SELECT id, handle, kind, created_at, avatar_attachment_id, bio FROM members WHERE id = ?1",
            params![member_id],
            |r| {
                let kind_str: String = r.get(2)?;
                Ok(Member {
                    id: r.get(0)?,
                    handle: r.get(1)?,
                    kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                    created_at: r.get(3)?,
                    avatar_attachment_id: r.get(4)?,
                    bio: r.get(5)?,
                })
            },
        )?;
        tx.commit()?;
        Ok(member)
    }

    pub fn update_member_bio(&self, member_id: &str, raw_bio: &str) -> Result<Member, StoreError> {
        let trimmed = raw_bio.trim();
        if trimmed.chars().count() > 500 {
            return Err(StoreError::BadRequest(
                "bio_too_long",
                "bio must be 500 characters or fewer".into(),
            ));
        }
        let stored: Option<&str> = (!trimmed.is_empty()).then_some(trimmed);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE members SET bio = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![stored, member_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("member_not_found", "member not found".into()));
        }
        let member: Member = tx.query_row(
            "SELECT id, handle, kind, created_at, avatar_attachment_id, bio FROM members WHERE id = ?1",
            params![member_id],
            |r| {
                let kind_str: String = r.get(2)?;
                Ok(Member {
                    id: r.get(0)?,
                    handle: r.get(1)?,
                    kind: MemberKind::from_str(&kind_str).unwrap_or(MemberKind::User),
                    created_at: r.get(3)?,
                    avatar_attachment_id: r.get(4)?,
                    bio: r.get(5)?,
                })
            },
        )?;
        tx.commit()?;
        Ok(member)
    }

    pub fn revoke_member(&self, member_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().timestamp();
        let updated = conn.execute(
            "UPDATE members SET revoked_at = COALESCE(revoked_at, ?1) WHERE id = ?2",
            params![now, member_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("member_not_found", "member not found".into()));
        }
        conn.execute(
            "UPDATE devices SET revoked_at = COALESCE(revoked_at, ?1) WHERE member_id = ?2",
            params![now, member_id],
        )?;
        Ok(())
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().timestamp();
        let updated = conn.execute(
            "UPDATE devices SET revoked_at = COALESCE(revoked_at, ?1) WHERE id = ?2",
            params![now, device_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("device_not_found", "device not found".into()));
        }
        Ok(())
    }

    pub fn list_member_devices(
        &self,
        member_id: &str,
        current_device_id: &str,
    ) -> Result<Vec<DeviceInfo>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, label, created_at, last_seen_at
             FROM devices
             WHERE member_id = ?1 AND revoked_at IS NULL
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![member_id], |r| {
            let id: String = r.get(0)?;
            Ok(DeviceInfo {
                current: id == current_device_id,
                id,
                label: r.get(1)?,
                created_at: r.get(2)?,
                last_seen_at: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn revoke_own_device(&self, member_id: &str, device_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().timestamp();
        let updated = conn.execute(
            "UPDATE devices SET revoked_at = COALESCE(revoked_at, ?1)
             WHERE id = ?2 AND member_id = ?3 AND revoked_at IS NULL",
            params![now, device_id, member_id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound("device_not_found", "device not found".into()));
        }
        Ok(())
    }

    pub fn reorder_channels(&self, channel_ids: &[String]) -> Result<Vec<Channel>, StoreError> {
        {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            for (pos, id) in channel_ids.iter().enumerate() {
                tx.execute(
                    "UPDATE channels SET position = ?1 WHERE id = ?2",
                    params![pos as i64, id],
                )?;
            }
            tx.commit()?;
        }
        self.list_channels()
    }

    pub fn list_channels(&self) -> Result<Vec<Channel>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, kind, topic, position, created_at FROM channels ORDER BY position ASC, created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind_str: String = r.get(2)?;
            Ok(Channel {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: ChannelKind::from_str(&kind_str).unwrap_or(ChannelKind::Text),
                topic: r.get(3)?,
                position: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn create_channel(
        &self,
        raw_name: &str,
        kind: ChannelKind,
        topic: Option<&str>,
    ) -> Result<Channel, StoreError> {
        let name = normalize_channel_name(raw_name)
            .map_err(|msg| StoreError::BadRequest("invalid_channel_name", msg.into()))?;
        let conn = self.conn.lock().unwrap();
        let taken: Option<String> = conn
            .query_row(
                "SELECT id FROM channels WHERE name = ?1",
                params![name],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(StoreError::Conflict("channel_exists", "channel name already exists".into()));
        }
        let max_pos: i64 = conn.query_row(
            "SELECT COALESCE(MAX(position), -1) FROM channels",
            [],
            |r| r.get(0),
        )?;
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let topic_clean = topic.unwrap_or("").trim();
        let topic_str = &topic_clean[..topic_clean.len().min(200)];
        conn.execute(
            "INSERT INTO channels (id, name, kind, topic, position, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, name, kind.as_str(), topic_str, max_pos + 1, now],
        )?;
        Ok(Channel {
            id,
            name,
            kind,
            topic: topic_str.to_owned(),
            position: max_pos + 1,
            created_at: now,
        })
    }

    pub fn delete_channel(&self, channel_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        let deleted = conn.execute("DELETE FROM channels WHERE id = ?1", params![channel_id])?;
        if deleted == 0 {
            return Err(StoreError::NotFound("channel_not_found", "channel not found".into()));
        }
        Ok(())
    }

    pub fn is_voice_channel(&self, channel_id: &str) -> Result<bool, StoreError> {
        let conn = self.conn.lock().unwrap();
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM channels WHERE id = ?1",
                params![channel_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(kind.as_deref().and_then(ChannelKind::from_str) == Some(ChannelKind::Voice))
    }

    pub fn list_threads(&self, channel_id: &str) -> Result<Vec<Thread>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM channels WHERE id = ?1",
                params![channel_id],
                |r| r.get(0),
            )
            .optional()?;
        match kind.as_deref().and_then(ChannelKind::from_str) {
            None => return Err(StoreError::NotFound("channel_not_found", "channel not found".into())),
            Some(ChannelKind::Text | ChannelKind::Voice) => {
                return Err(StoreError::BadRequest("not_a_forum", "channel is not a forum".into()));
            }
            Some(ChannelKind::Forum) => {}
        }

        let mut stmt = conn.prepare(
            "SELECT t.id, t.channel_id, t.title, t.author_id, t.created_at, t.last_message_at, t.message_count, t.thumbnail_attachment_id,
                    COALESCE((SELECT body FROM messages m WHERE m.thread_id = t.id AND m.deleted_at IS NULL ORDER BY m.seq ASC LIMIT 1), '')
             FROM threads t WHERE t.channel_id = ?1 ORDER BY t.last_message_at DESC",
        )?;
        let rows = stmt.query_map(params![channel_id], |r| {
            let body: String = r.get(8)?;
            Ok(Thread {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                title: r.get(2)?,
                author_id: r.get(3)?,
                created_at: r.get(4)?,
                last_message_at: r.get(5)?,
                message_count: r.get(6)?,
                thumbnail_attachment_id: r.get(7)?,
                excerpt: make_excerpt(&body),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_recent_threads(&self, limit: u32) -> Result<Vec<Thread>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let lim = i64::from(limit.clamp(1, 50));
        let mut stmt = conn.prepare(
            "SELECT t.id, t.channel_id, t.title, t.author_id, t.created_at, t.last_message_at, t.message_count, t.thumbnail_attachment_id,
                    COALESCE((SELECT body FROM messages m WHERE m.thread_id = t.id AND m.deleted_at IS NULL ORDER BY m.seq ASC LIMIT 1), '')
             FROM threads t ORDER BY t.last_message_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![lim], |r| {
            let body: String = r.get(8)?;
            Ok(Thread {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                title: r.get(2)?,
                author_id: r.get(3)?,
                created_at: r.get(4)?,
                last_message_at: r.get(5)?,
                message_count: r.get(6)?,
                thumbnail_attachment_id: r.get(7)?,
                excerpt: make_excerpt(&body),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn mark_read(&self, member_id: &str, channel_id: &str, seq: i64) -> Result<i64, StoreError> {
        let conn = self.conn.lock().unwrap();
        let seq = seq.max(0);
        conn.execute(
            "INSERT INTO read_states (member_id, channel_id, last_read_seq)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(member_id, channel_id) DO UPDATE SET last_read_seq = MAX(last_read_seq, excluded.last_read_seq)",
            params![member_id, channel_id, seq],
        )?;
        let stored: i64 = conn.query_row(
            "SELECT last_read_seq FROM read_states WHERE member_id = ?1 AND channel_id = ?2",
            params![member_id, channel_id],
            |r| r.get(0),
        )?;
        Ok(stored)
    }

    pub fn list_read_states(&self, member_id: &str) -> Result<std::collections::HashMap<String, i64>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT channel_id, last_read_seq FROM read_states WHERE member_id = ?1",
        )?;
        let rows = stmt.query_map(params![member_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (ch, seq) = row?;
            out.insert(ch, seq);
        }
        Ok(out)
    }

    pub fn list_pinned_thread_ids(&self, member_id: &str) -> Result<Vec<String>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT thread_id FROM member_pinned_threads WHERE member_id = ?1 ORDER BY pinned_at DESC",
        )?;
        let rows = stmt.query_map(params![member_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn set_thread_pinned(
        &self,
        member_id: &str,
        thread_id: &str,
        pinned: bool,
    ) -> Result<Vec<String>, StoreError> {
        {
            let conn = self.conn.lock().unwrap();
            let exists: Option<String> = conn
                .query_row(
                    "SELECT id FROM threads WHERE id = ?1",
                    params![thread_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::NotFound("thread_not_found", "thread not found".into()));
            }
            if pinned {
                let now = Utc::now().timestamp();
                conn.execute(
                    "INSERT INTO member_pinned_threads (member_id, thread_id, pinned_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(member_id, thread_id) DO UPDATE SET pinned_at = excluded.pinned_at",
                    params![member_id, thread_id, now],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM member_pinned_threads WHERE member_id = ?1 AND thread_id = ?2",
                    params![member_id, thread_id],
                )?;
            }
        }
        self.list_pinned_thread_ids(member_id)
    }

    pub fn update_thread_thumbnail(
        &self,
        thread_id: &str,
        member_id: &str,
        thumbnail_attachment_id: Option<&str>,
    ) -> Result<Thread, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let row: Option<(String, String, String, i64, i64, i64)> = tx
            .query_row(
                "SELECT channel_id, title, author_id, created_at, last_message_at, message_count FROM threads WHERE id = ?1",
                params![thread_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let (channel_id, title, author_id, created_at, last_message_at, message_count) =
            row.ok_or_else(|| StoreError::NotFound("thread_not_found", "thread not found".into()))?;
        if author_id != member_id {
            return Err(StoreError::Forbidden(
                "not_author",
                "only the post author can update its thumbnail".into(),
            ));
        }
        if let Some(att_id) = thumbnail_attachment_id {
            let att_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT filename, mime FROM attachments WHERE id = ?1",
                    params![att_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (filename, mime) = att_row.ok_or_else(|| {
                StoreError::BadRequest("invalid_attachment", "thumbnail attachment not found".into())
            })?;
            let att = Attachment {
                id: att_id.to_owned(),
                filename,
                mime,
                size: 0,
            };
            if !att.is_image() {
                return Err(StoreError::BadRequest(
                    "invalid_thumbnail",
                    "thumbnail must be an image file".into(),
                ));
            }
        }
        tx.execute(
            "UPDATE threads SET thumbnail_attachment_id = ?1 WHERE id = ?2",
            params![thumbnail_attachment_id, thread_id],
        )?;
        let body: String = tx
            .query_row(
                "SELECT body FROM messages WHERE thread_id = ?1 AND deleted_at IS NULL ORDER BY seq ASC LIMIT 1",
                params![thread_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        tx.commit()?;
        Ok(Thread {
            id: thread_id.to_owned(),
            channel_id,
            title,
            author_id,
            created_at,
            last_message_at,
            message_count,
            thumbnail_attachment_id: thumbnail_attachment_id.map(str::to_owned),
            excerpt: make_excerpt(&body),
        })
    }

    pub fn create_thread(
        &self,
        channel_id: &str,
        author_id: &str,
        title: &str,
        body: &str,
        attachment_ids: &[String],
        thumbnail_attachment_id: Option<&str>,
    ) -> Result<(Thread, Message), StoreError> {
        let title = title.trim();
        if title.is_empty() || title.len() > 140 {
            return Err(StoreError::BadRequest("invalid_title", "thread title must be 1 to 140 chars".into()));
        }
        if body.trim().is_empty() && attachment_ids.is_empty() && thumbnail_attachment_id.is_none() {
            return Err(StoreError::BadRequest("empty_message", "opening post cannot be empty".into()));
        }
        if body.len() > 32 * 1024 {
            return Err(StoreError::BadRequest("message_too_long", "message exceeds 32 KiB".into()));
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM channels WHERE id = ?1",
                params![channel_id],
                |r| r.get(0),
            )
            .optional()?;
        match kind.as_deref().and_then(ChannelKind::from_str) {
            None => return Err(StoreError::NotFound("channel_not_found", "channel not found".into())),
            Some(ChannelKind::Text | ChannelKind::Voice) => {
                return Err(StoreError::BadRequest("not_a_forum", "threads can only be created in forum channels".into()));
            }
            Some(ChannelKind::Forum) => {}
        }

        let validated_thumb = if let Some(tid) = thumbnail_attachment_id {
            let row: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT uploader_id, filename, mime FROM attachments WHERE id = ?1",
                    params![tid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (owner, filename, mime) = row.ok_or_else(|| {
                StoreError::BadRequest("invalid_attachment", "thumbnail attachment not found".into())
            })?;
            if owner != author_id {
                return Err(StoreError::Forbidden(
                    "attachment_unavailable",
                    "thumbnail must be uploaded by the author".into(),
                ));
            }
            let att = Attachment {
                id: tid.to_owned(),
                filename,
                mime,
                size: 0,
            };
            if !att.is_image() {
                return Err(StoreError::BadRequest(
                    "invalid_thumbnail",
                    "thumbnail must be an image file".into(),
                ));
            }
            Some(tid.to_owned())
        } else {
            None
        };

        let now = Utc::now().timestamp();
        let thread_id = Uuid::new_v4().to_string();
        let msg_id = Uuid::new_v4().to_string();

        tx.execute(
            "INSERT INTO threads (id, channel_id, title, author_id, created_at, last_message_at, message_count, thumbnail_attachment_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, 1, ?6)",
            params![thread_id, channel_id, title, author_id, now, validated_thumb],
        )?;
        tx.execute(
            "INSERT INTO messages (id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at)
             VALUES (?1, ?2, ?3, NULL, 1, ?4, ?5, ?6)",
            params![msg_id, channel_id, thread_id, author_id, body, now],
        )?;
        let attachments = link_attachments(&tx, &msg_id, author_id, attachment_ids)?;
        let final_thumb = validated_thumb.or_else(|| {
            attachments.iter().find(|a| a.is_image()).map(|a| a.id.clone())
        });
        if final_thumb.is_some() && thumbnail_attachment_id.is_none() {
            tx.execute(
                "UPDATE threads SET thumbnail_attachment_id = ?1 WHERE id = ?2",
                params![final_thumb, thread_id],
            )?;
        }
        tx.commit()?;

        let thread = Thread {
            id: thread_id.clone(),
            channel_id: channel_id.to_owned(),
            title: title.to_owned(),
            author_id: author_id.to_owned(),
            created_at: now,
            last_message_at: now,
            message_count: 1,
            thumbnail_attachment_id: final_thumb,
            excerpt: make_excerpt(body),
        };
        let message = Message {
            id: msg_id,
            channel_id: channel_id.to_owned(),
            thread_id: Some(thread_id),
            reply_to: None,
            seq: 1,
            author_id: author_id.to_owned(),
            body: body.to_owned(),
            attachments,
            reactions: Vec::new(),
            created_at: now,
            edited_at: None,
            pinned: false,
        };
        Ok((thread, message))
    }

    pub fn list_messages(
        &self,
        channel_id: &str,
        thread_id: Option<&str>,
        before_seq: Option<i64>,
        after_seq: Option<i64>,
        limit: u32,
    ) -> Result<(Vec<Message>, bool), StoreError> {
        let conn = self.conn.lock().unwrap();
        let fetch_limit = i64::from(limit.clamp(1, 200)) + 1;

        let mut rows_raw: Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            i64,
            String,
            String,
            i64,
            Option<i64>,
            Option<i64>,
        )> = Vec::new();
        let forward = after_seq.is_some();
        match (thread_id, before_seq, after_seq) {
            (None, _, Some(after)) => {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, pinned_at
                     FROM messages
                     WHERE channel_id = ?1 AND thread_id IS NULL AND deleted_at IS NULL AND seq > ?2
                     ORDER BY seq ASC LIMIT ?3",
                )?;
                let iter = stmt.query_map(params![channel_id, after, fetch_limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
                })?;
                for row in iter {
                    rows_raw.push(row?);
                }
            }
            (Some(tid), _, Some(after)) => {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, pinned_at
                     FROM messages
                     WHERE channel_id = ?1 AND thread_id = ?2 AND deleted_at IS NULL AND seq > ?3
                     ORDER BY seq ASC LIMIT ?4",
                )?;
                let iter = stmt.query_map(params![channel_id, tid, after, fetch_limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
                })?;
                for row in iter {
                    rows_raw.push(row?);
                }
            }
            (None, None, None) => {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, pinned_at
                     FROM messages
                     WHERE channel_id = ?1 AND thread_id IS NULL AND deleted_at IS NULL
                     ORDER BY seq DESC LIMIT ?2",
                )?;
                let iter = stmt.query_map(params![channel_id, fetch_limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
                })?;
                for row in iter {
                    rows_raw.push(row?);
                }
            }
            (None, Some(before), None) => {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, pinned_at
                     FROM messages
                     WHERE channel_id = ?1 AND thread_id IS NULL AND deleted_at IS NULL AND seq < ?2
                     ORDER BY seq DESC LIMIT ?3",
                )?;
                let iter = stmt.query_map(params![channel_id, before, fetch_limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
                })?;
                for row in iter {
                    rows_raw.push(row?);
                }
            }
            (Some(tid), None, None) => {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, pinned_at
                     FROM messages
                     WHERE channel_id = ?1 AND thread_id = ?2 AND deleted_at IS NULL
                     ORDER BY seq DESC LIMIT ?3",
                )?;
                let iter = stmt.query_map(params![channel_id, tid, fetch_limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
                })?;
                for row in iter {
                    rows_raw.push(row?);
                }
            }
            (Some(tid), Some(before), None) => {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, pinned_at
                     FROM messages
                     WHERE channel_id = ?1 AND thread_id = ?2 AND deleted_at IS NULL AND seq < ?3
                     ORDER BY seq DESC LIMIT ?4",
                )?;
                let iter = stmt.query_map(params![channel_id, tid, before, fetch_limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
                })?;
                for row in iter {
                    rows_raw.push(row?);
                }
            }
        }

        let has_more = rows_raw.len() as i64 == fetch_limit;
        if has_more {
            rows_raw.pop();
        }
        if !forward {
            rows_raw.reverse();
        }

        let mut messages = Vec::with_capacity(rows_raw.len());
        for (id, ch_id, th_id, reply_to, seq, author_id, body, created_at, edited_at, pinned_at) in rows_raw {
            let attachments = load_message_attachments(&conn, &id)?;
            let reactions = load_reactions(&conn, &id)?;
            messages.push(Message {
                id,
                channel_id: ch_id,
                thread_id: th_id,
                reply_to,
                seq,
                author_id,
                body,
                attachments,
                reactions,
                created_at,
                edited_at,
                pinned: pinned_at.is_some(),
            });
        }

        Ok((messages, has_more))
    }

    pub fn list_pinned_messages(
        &self,
        channel_id: &str,
        thread_id: Option<&str>,
    ) -> Result<Vec<Message>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut rows_raw: Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            i64,
            String,
            String,
            i64,
            Option<i64>,
        )> = Vec::new();
        if let Some(tid) = thread_id {
            let mut stmt = conn.prepare(
                "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at
                 FROM messages
                 WHERE channel_id = ?1 AND thread_id = ?2 AND deleted_at IS NULL AND pinned_at IS NOT NULL
                 ORDER BY pinned_at DESC LIMIT 50",
            )?;
            for row in stmt.query_map(params![channel_id, tid], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
            })? {
                rows_raw.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at
                 FROM messages
                 WHERE channel_id = ?1 AND thread_id IS NULL AND deleted_at IS NULL AND pinned_at IS NOT NULL
                 ORDER BY pinned_at DESC LIMIT 50",
            )?;
            for row in stmt.query_map(params![channel_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
            })? {
                rows_raw.push(row?);
            }
        }
        let mut out = Vec::with_capacity(rows_raw.len());
        for (id, ch_id, th_id, reply_to, seq, author_id, body, created_at, edited_at) in rows_raw {
            let attachments = load_message_attachments(&conn, &id)?;
            let reactions = load_reactions(&conn, &id)?;
            out.push(Message {
                id,
                channel_id: ch_id,
                thread_id: th_id,
                reply_to,
                seq,
                author_id,
                body,
                attachments,
                reactions,
                created_at,
                edited_at,
                pinned: true,
            });
        }
        Ok(out)
    }

    pub fn toggle_pin_message(&self, message_id: &str) -> Result<Message, StoreError> {
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, Option<String>, Option<String>, i64, String, String, i64, Option<i64>, Option<i64>, Option<i64>)> = conn
            .query_row(
                "SELECT channel_id, thread_id, reply_to_id, seq, author_id, body, created_at, edited_at, deleted_at, pinned_at
                 FROM messages WHERE id = ?1",
                params![message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
            )
            .optional()?;
        let (channel_id, thread_id, reply_to, seq, author_id, body, created_at, edited_at, deleted_at, pinned_at) =
            row.ok_or_else(|| StoreError::NotFound("message_not_found", "message not found".into()))?;
        if deleted_at.is_some() {
            return Err(StoreError::NotFound("message_deleted", "message was deleted".into()));
        }
        let next_pinned = if pinned_at.is_some() {
            conn.execute("UPDATE messages SET pinned_at = NULL WHERE id = ?1", params![message_id])?;
            false
        } else {
            let now = Utc::now().timestamp();
            conn.execute("UPDATE messages SET pinned_at = ?1 WHERE id = ?2", params![now, message_id])?;
            true
        };
        let attachments = load_message_attachments(&conn, message_id)?;
        let reactions = load_reactions(&conn, message_id)?;
        Ok(Message {
            id: message_id.to_owned(),
            channel_id,
            thread_id,
            reply_to,
            seq,
            author_id,
            body,
            attachments,
            reactions,
            created_at,
            edited_at,
            pinned: next_pinned,
        })
    }

    pub fn create_message(
        &self,
        channel_id: &str,
        thread_id: Option<&str>,
        reply_to: Option<&str>,
        author_id: &str,
        body: &str,
        attachment_ids: &[String],
    ) -> Result<Message, StoreError> {
        if body.trim().is_empty() && attachment_ids.is_empty() {
            return Err(StoreError::BadRequest("empty_message", "message cannot be empty".into()));
        }
        if body.len() > 32 * 1024 {
            return Err(StoreError::BadRequest("message_too_long", "message exceeds 32 KiB".into()));
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let ch_kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM channels WHERE id = ?1",
                params![channel_id],
                |r| r.get(0),
            )
            .optional()?;
        match (ch_kind.as_deref().and_then(ChannelKind::from_str), thread_id) {
            (None, _) => return Err(StoreError::NotFound("channel_not_found", "channel not found".into())),
            (Some(ChannelKind::Voice), _) => {
                return Err(StoreError::BadRequest("voice_channel", "voice channels do not accept text messages".into()));
            }
            (Some(ChannelKind::Text), Some(_)) => {
                return Err(StoreError::BadRequest("invalid_thread", "text channels do not have threads".into()));
            }
            (Some(ChannelKind::Forum), None) => {
                return Err(StoreError::BadRequest("thread_required", "forum messages must target a thread".into()));
            }
            (Some(ChannelKind::Forum), Some(tid)) => {
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT id FROM threads WHERE id = ?1 AND channel_id = ?2",
                        params![tid, channel_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists.is_none() {
                    return Err(StoreError::NotFound("thread_not_found", "thread not found".into()));
                }
            }
            (Some(ChannelKind::Text), None) => {}
        }

        let clean_reply = if let Some(rid) = reply_to {
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM messages WHERE id = ?1 AND channel_id = ?2 AND deleted_at IS NULL",
                    params![rid, channel_id],
                    |r| r.get(0),
                )
                .optional()?;
            exists
        } else {
            None
        };

        let next_seq: i64 = match thread_id {
            None => tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE channel_id = ?1 AND thread_id IS NULL",
                params![channel_id],
                |r| r.get(0),
            )?,
            Some(tid) => tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE channel_id = ?1 AND thread_id = ?2",
                params![channel_id, tid],
                |r| r.get(0),
            )?,
        };

        let now = Utc::now().timestamp();
        let msg_id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO messages (id, channel_id, thread_id, reply_to_id, seq, author_id, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![msg_id, channel_id, thread_id, clean_reply, next_seq, author_id, body, now],
        )?;
        if let Some(tid) = thread_id {
            tx.execute(
                "UPDATE threads SET last_message_at = ?1, message_count = message_count + 1 WHERE id = ?2",
                params![now, tid],
            )?;
        }
        let attachments = link_attachments(&tx, &msg_id, author_id, attachment_ids)?;
        tx.commit()?;

        Ok(Message {
            id: msg_id,
            channel_id: channel_id.to_owned(),
            thread_id: thread_id.map(str::to_owned),
            reply_to: clean_reply,
            seq: next_seq,
            author_id: author_id.to_owned(),
            body: body.to_owned(),
            attachments,
            reactions: Vec::new(),
            created_at: now,
            edited_at: None,
            pinned: false,
        })
    }

    pub fn edit_message(
        &self,
        message_id: &str,
        author_id: &str,
        body: &str,
    ) -> Result<Message, StoreError> {
        if body.trim().is_empty() {
            return Err(StoreError::BadRequest("empty_message", "edited message cannot be empty".into()));
        }
        if body.len() > 32 * 1024 {
            return Err(StoreError::BadRequest("message_too_long", "message exceeds 32 KiB".into()));
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, Option<String>, Option<String>, i64, String, i64, Option<i64>, Option<i64>)> = conn
            .query_row(
                "SELECT channel_id, thread_id, reply_to_id, seq, author_id, created_at, deleted_at, pinned_at FROM messages WHERE id = ?1",
                params![message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
            .optional()?;
        let (channel_id, thread_id, reply_to, seq, owner_id, created_at, deleted_at, pinned_at) =
            row.ok_or_else(|| StoreError::NotFound("message_not_found", "message not found".into()))?;
        if deleted_at.is_some() {
            return Err(StoreError::NotFound("message_deleted", "message was deleted".into()));
        }
        if owner_id != author_id {
            return Err(StoreError::Forbidden("not_author", "only the author can edit a message".into()));
        }
        let now = Utc::now().timestamp();
        conn.execute(
            "UPDATE messages SET body = ?1, edited_at = ?2 WHERE id = ?3",
            params![body, now, message_id],
        )?;
        let attachments = load_message_attachments(&conn, message_id)?;
        let reactions = load_reactions(&conn, message_id)?;
        Ok(Message {
            id: message_id.to_owned(),
            channel_id,
            thread_id,
            reply_to,
            seq,
            author_id: owner_id,
            body: body.to_owned(),
            attachments,
            reactions,
            created_at,
            edited_at: Some(now),
            pinned: pinned_at.is_some(),
        })
    }

    pub fn toggle_reaction(
        &self,
        message_id: &str,
        member_id: &str,
        raw_emoji: &str,
    ) -> Result<(String, Option<String>, Vec<ReactionGroup>), StoreError> {
        let mut emoji = normalize_reaction(raw_emoji)
            .map_err(|msg| StoreError::BadRequest("invalid_emoji", msg.into()))?;
        let conn = self.conn.lock().unwrap();
        // Canonicalize :name: custom emoji reactions to <:name:id> when the emoji exists.
        if let Some(short) = emoji.strip_prefix(':').and_then(|s| s.strip_suffix(':')) {
            if let Ok(Some(eid)) = conn
                .query_row(
                    "SELECT id FROM custom_emojis WHERE name = ?1",
                    params![short],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            {
                emoji = format!("<:{short}:{eid}>");
            }
        }
        let row: Option<(String, Option<String>, Option<i64>)> = conn
            .query_row(
                "SELECT channel_id, thread_id, deleted_at FROM messages WHERE id = ?1",
                params![message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (channel_id, thread_id, deleted_at) =
            row.ok_or_else(|| StoreError::NotFound("message_not_found", "message not found".into()))?;
        if deleted_at.is_some() {
            return Err(StoreError::NotFound("message_deleted", "message was deleted".into()));
        }
        let deleted = conn.execute(
            "DELETE FROM reactions WHERE message_id = ?1 AND member_id = ?2 AND emoji = ?3",
            params![message_id, member_id, emoji],
        )?;
        if deleted == 0 {
            let now = Utc::now().timestamp();
            conn.execute(
                "INSERT INTO reactions (message_id, member_id, emoji, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![message_id, member_id, emoji, now],
            )?;
        }
        let reactions = load_reactions(&conn, message_id)?;
        Ok((channel_id, thread_id, reactions))
    }

    pub fn delete_message(
        &self,
        message_id: &str,
        author_id: &str,
    ) -> Result<(String, Option<String>), StoreError> {
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, Option<String>, String, Option<i64>)> = conn
            .query_row(
                "SELECT channel_id, thread_id, author_id, deleted_at FROM messages WHERE id = ?1",
                params![message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (channel_id, thread_id, owner_id, deleted_at) =
            row.ok_or_else(|| StoreError::NotFound("message_not_found", "message not found".into()))?;
        if deleted_at.is_some() {
            return Err(StoreError::NotFound("message_deleted", "message already deleted".into()));
        }
        if owner_id != author_id {
            return Err(StoreError::Forbidden("not_author", "only the author can delete a message".into()));
        }
        let now = Utc::now().timestamp();
        conn.execute(
            "UPDATE messages SET deleted_at = ?1 WHERE id = ?2",
            params![now, message_id],
        )?;
        if let Some(ref tid) = thread_id {
            let _ = conn.execute(
                "UPDATE threads SET message_count = MAX(0, message_count - 1) WHERE id = ?1",
                params![tid],
            );
        }
        Ok((channel_id, thread_id))
    }

    pub fn save_attachment(
        &self,
        uploader_id: &str,
        filename: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<Attachment, StoreError> {
        if bytes.is_empty() {
            return Err(StoreError::BadRequest("empty_file", "attachment is empty".into()));
        }
        if bytes.len() > vibecord_proto::MAX_ATTACHMENT_BYTES {
            return Err(StoreError::BadRequest(
                "file_too_large",
                format!(
                    "File too large ({:.1} MiB) — max upload size is {} MiB",
                    bytes.len() as f64 / (1024.0 * 1024.0),
                    vibecord_proto::MAX_ATTACHMENT_BYTES / (1024 * 1024),
                ),
            ));
        }
        let blake3_hex = blake3::hash(bytes).to_hex().to_string();
        let blob_path = self.blob_dir.join(&blake3_hex);
        if !blob_path.exists() {
            let tmp_path = self.blob_dir.join(format!(".tmp-{}", Uuid::new_v4()));
            fs::write(&tmp_path, bytes)?;
            if fs::rename(&tmp_path, &blob_path).is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
        }
        let clean_name: String = filename
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("file")
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        let clean_name = if clean_name.is_empty() {
            "file".into()
        } else {
            clean_name
        };
        let clean_mime = if mime.trim().is_empty() {
            "application/octet-stream"
        } else {
            mime.trim()
        };
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let size = bytes.len() as u64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO attachments (id, uploader_id, filename, mime, size, blake3_hex, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, uploader_id, clean_name, clean_mime, size as i64, blake3_hex, now],
        )?;
        Ok(Attachment {
            id,
            filename: clean_name,
            mime: clean_mime.to_owned(),
            size,
        })
    }

    pub fn get_attachment(&self, attachment_id: &str) -> Result<StoredAttachment, StoreError> {
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, String, String, i64, String)> = conn
            .query_row(
                "SELECT id, filename, mime, size, blake3_hex FROM attachments WHERE id = ?1",
                params![attachment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (id, filename, mime, size, blake3_hex) = row
            .ok_or_else(|| StoreError::NotFound("attachment_not_found", "attachment not found".into()))?;
        Ok(StoredAttachment {
            meta: Attachment {
                id,
                filename,
                mime,
                size: size.max(0) as u64,
            },
            path: self.blob_dir.join(blake3_hex),
        })
    }

    pub fn status_counts(&self) -> Result<StatusCounts, StoreError> {
        let conn = self.conn.lock().unwrap();
        let total_members: i64 = conn.query_row(
            "SELECT COUNT(*) FROM members WHERE revoked_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        let total_channels: i64 =
            conn.query_row("SELECT COUNT(*) FROM channels", [], |r| r.get(0))?;
        let total_threads: i64 =
            conn.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
        let total_messages: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE deleted_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        drop(conn);

        let mut blob_bytes = 0u64;
        if let Ok(entries) = fs::read_dir(&self.blob_dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        blob_bytes = blob_bytes.saturating_add(meta.len());
                    }
                }
            }
        }
        Ok(StatusCounts {
            total_members: total_members.max(0) as usize,
            total_channels: total_channels.max(0) as usize,
            total_threads,
            total_messages,
            blob_bytes,
        })
    }

    pub fn save_feedback(
        &self,
        member: Option<&Member>,
        body: &str,
        context: Option<&str>,
        attachment_ids: &[String],
    ) -> Result<FeedbackEntry, StoreError> {
        let body = body.trim();
        if body.is_empty() && attachment_ids.is_empty() {
            return Err(StoreError::BadRequest("empty_feedback", "feedback cannot be empty".into()));
        }
        if body.len() > 4096 {
            return Err(StoreError::BadRequest("feedback_too_long", "feedback exceeds 4 KiB".into()));
        }
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let member_id = member.map(|m| m.id.clone());
        let handle = member
            .map(|m| m.handle.clone())
            .unwrap_or_else(|| "guest".into());
        let ctx_clean: String = context
            .unwrap_or("")
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();

        let conn = self.conn.lock().unwrap();
        let mut attachments = Vec::new();
        let mut valid_ids = Vec::new();
        if let Some(m) = member {
            for att_id in attachment_ids.iter().take(6) {
                let row: Option<(String, String, String, i64, String)> = conn
                    .query_row(
                        "SELECT id, filename, mime, size, uploader_id FROM attachments WHERE id = ?1",
                        params![att_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                if let Some((aid, filename, mime, size, uploader_id)) = row
                    && uploader_id == m.id
                {
                    valid_ids.push(aid.clone());
                    attachments.push(Attachment {
                        id: aid,
                        filename,
                        mime,
                        size: size.max(0) as u64,
                    });
                }
            }
        }
        if body.is_empty() && attachments.is_empty() {
            return Err(StoreError::BadRequest("empty_feedback", "feedback cannot be empty".into()));
        }
        let att_json = serde_json::to_string(&valid_ids).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "INSERT INTO feedback (id, member_id, handle, body, context, attachment_ids_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, member_id, handle, body, ctx_clean, att_json, now],
        )?;
        drop(conn);

        let entry = FeedbackEntry {
            id,
            member_id,
            handle,
            body: body.to_owned(),
            context: ctx_clean,
            attachments,
            created_at: now,
            done_at: None,
        };
        if let Ok(line) = serde_json::to_string(&entry) {
            use std::io::Write;
            if let Ok(mut f) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.data_dir.join("feedback.log"))
            {
                let _ = writeln!(f, "{line}");
            }
        }
        log::info!(
            "[feedback] from=@{} ctx={:?} attachments={} body={:?}",
            entry.handle,
            entry.context,
            entry.attachments.len(),
            entry.body
        );
        Ok(entry)
    }

    pub fn list_feedback(&self) -> Result<Vec<FeedbackEntry>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, member_id, handle, body, context, attachment_ids_json, created_at, done_at \
             FROM feedback ORDER BY (done_at IS NOT NULL) ASC, created_at DESC LIMIT 200",
        )?;
        let raw_rows: Vec<(
            String,
            Option<String>,
            String,
            String,
            String,
            String,
            i64,
            Option<i64>,
        )> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, Option<String>>(5)?.unwrap_or_else(|| "[]".into()),
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::with_capacity(raw_rows.len());
        for (id, member_id, handle, body, context, att_json, created_at, done_at) in raw_rows {
            let ids: Vec<String> = serde_json::from_str(&att_json).unwrap_or_default();
            let mut attachments = Vec::new();
            for aid in ids {
                if let Some((filename, mime, size)) = conn
                    .query_row(
                        "SELECT filename, mime, size FROM attachments WHERE id = ?1",
                        params![aid],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
                    )
                    .optional()?
                {
                    attachments.push(Attachment {
                        id: aid,
                        filename,
                        mime,
                        size: size.max(0) as u64,
                    });
                }
            }
            out.push(FeedbackEntry {
                id,
                member_id,
                handle,
                body,
                context,
                attachments,
                created_at,
                done_at,
            });
        }
        Ok(out)
    }

    pub fn set_feedback_done(&self, id: &str, done: bool) -> Result<Option<i64>, StoreError> {
        let done_at = done.then(|| Utc::now().timestamp());
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "UPDATE feedback SET done_at = ?1 WHERE id = ?2",
            params![done_at, id],
        )?;
        if affected == 0 {
            return Err(StoreError::NotFound(
                "feedback_not_found",
                "feedback item not found".into(),
            ));
        }
        Ok(done_at)
    }

    pub fn list_custom_emojis(&self) -> Result<Vec<CustomEmoji>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, attachment_id, creator_id, created_at \
             FROM custom_emojis ORDER BY name ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CustomEmoji {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    attachment_id: r.get(2)?,
                    creator_id: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_custom_emoji(
        &self,
        creator_id: &str,
        raw_name: &str,
        attachment_id: &str,
    ) -> Result<CustomEmoji, StoreError> {
        let name = normalize_emoji_name(raw_name)
            .map_err(|msg| StoreError::BadRequest("invalid_emoji_name", msg.into()))?;
        let conn = self.conn.lock().unwrap();
        let att: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT filename, mime, size FROM attachments WHERE id = ?1",
                params![attachment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((filename, mime, size)) = att else {
            return Err(StoreError::NotFound(
                "attachment_not_found",
                "emoji image attachment not found".into(),
            ));
        };
        let is_img = mime.starts_with("image/")
            || matches!(
                filename
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "bmp"
            );
        if !is_img {
            return Err(StoreError::BadRequest(
                "invalid_emoji_image",
                "custom emoji must be an image or GIF".into(),
            ));
        }
        if size > 8 * 1024 * 1024 {
            return Err(StoreError::BadRequest(
                "emoji_too_large",
                "custom emoji image exceeds 8 MiB".into(),
            ));
        }
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM custom_emojis WHERE name = ?1",
                params![name],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if exists {
            return Err(StoreError::Conflict(
                "emoji_exists",
                format!(":{name}: already exists"),
            ));
        }
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        conn.execute(
            "INSERT INTO custom_emojis (id, name, attachment_id, creator_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, name, attachment_id, creator_id, now],
        )?;
        Ok(CustomEmoji {
            id,
            name,
            attachment_id: attachment_id.to_owned(),
            creator_id: creator_id.to_owned(),
            created_at: now,
        })
    }

    pub fn update_custom_emoji(
        &self,
        emoji_id: &str,
        requester_id: &str,
        raw_name: &str,
        attachment_id: &str,
    ) -> Result<CustomEmoji, StoreError> {
        let name = normalize_emoji_name(raw_name)
            .map_err(|msg| StoreError::BadRequest("invalid_emoji_name", msg.into()))?;
        let conn = self.conn.lock().unwrap();
        let existing: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT name, creator_id, created_at FROM custom_emojis WHERE id = ?1",
                params![emoji_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((old_name, creator_id, created_at)) = existing else {
            return Err(StoreError::NotFound(
                "emoji_not_found",
                "custom emoji not found".into(),
            ));
        };
        if creator_id != requester_id {
            return Err(StoreError::Forbidden(
                "not_emoji_creator",
                "only the creator can edit this custom emoji".into(),
            ));
        }
        let att: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT filename, mime, size FROM attachments WHERE id = ?1",
                params![attachment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((filename, mime, size)) = att else {
            return Err(StoreError::NotFound(
                "attachment_not_found",
                "emoji image attachment not found".into(),
            ));
        };
        let is_img = mime.starts_with("image/")
            || matches!(
                filename
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "bmp"
            );
        if !is_img {
            return Err(StoreError::BadRequest(
                "invalid_emoji_image",
                "custom emoji must be an image or GIF".into(),
            ));
        }
        if size > 8 * 1024 * 1024 {
            return Err(StoreError::BadRequest(
                "emoji_too_large",
                "custom emoji image exceeds 8 MiB".into(),
            ));
        }
        if name != old_name {
            let taken: bool = conn
                .query_row(
                    "SELECT 1 FROM custom_emojis WHERE name = ?1 AND id != ?2",
                    params![name, emoji_id],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if taken {
                return Err(StoreError::Conflict(
                    "emoji_exists",
                    format!(":{name}: already exists"),
                ));
            }
        }
        conn.execute(
            "UPDATE custom_emojis SET name = ?1, attachment_id = ?2 WHERE id = ?3",
            params![name, attachment_id, emoji_id],
        )?;
        if name != old_name {
            let old_tag = format!(":{old_name}:");
            let new_tag = format!(":{name}:");
            let _ = conn.execute(
                "UPDATE OR IGNORE reactions SET emoji = ?1 WHERE emoji = ?2",
                params![new_tag, old_tag],
            );
            let old_tok = format!("<:{old_name}:{emoji_id}>");
            let new_tok = format!("<:{name}:{emoji_id}>");
            let _ = conn.execute(
                "UPDATE OR IGNORE reactions SET emoji = ?1 WHERE emoji = ?2",
                params![new_tok, old_tok],
            );
        }
        Ok(CustomEmoji {
            id: emoji_id.to_owned(),
            name,
            attachment_id: attachment_id.to_owned(),
            creator_id,
            created_at,
        })
    }

    pub fn delete_custom_emoji(
        &self,
        emoji_id: &str,
        requester_id: &str,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        let creator_id: Option<String> = conn
            .query_row(
                "SELECT creator_id FROM custom_emojis WHERE id = ?1",
                params![emoji_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(creator_id) = creator_id else {
            return Err(StoreError::NotFound(
                "emoji_not_found",
                "custom emoji not found".into(),
            ));
        };
        if creator_id != requester_id {
            return Err(StoreError::Forbidden(
                "not_emoji_creator",
                "only the creator can delete this custom emoji".into(),
            ));
        }
        conn.execute("DELETE FROM custom_emojis WHERE id = ?1", params![emoji_id])?;
        Ok(())
    }
}

fn make_excerpt(body: &str) -> String {
    let flat: String = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = flat.chars();
    let snippet: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() {
        format!("{snippet}...")
    } else {
        snippet
    }
}

fn load_message_attachments(conn: &Connection, message_id: &str) -> Result<Vec<Attachment>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, filename, mime, size FROM attachments WHERE message_id = ?1 ORDER BY created_at ASC",
    )?;
    let mut out = Vec::new();
    for att in stmt.query_map(params![message_id], |r| {
        Ok(Attachment {
            id: r.get(0)?,
            filename: r.get(1)?,
            mime: r.get(2)?,
            size: r.get::<_, i64>(3)?.max(0) as u64,
        })
    })? {
        out.push(att?);
    }
    Ok(out)
}

fn load_reactions(conn: &Connection, message_id: &str) -> Result<Vec<ReactionGroup>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT emoji, member_id FROM reactions WHERE message_id = ?1 ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map(params![message_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut groups: Vec<ReactionGroup> = Vec::new();
    for row in rows {
        let (emoji, member_id) = row?;
        if let Some(g) = groups.iter_mut().find(|g| g.emoji == emoji) {
            g.member_ids.push(member_id);
        } else {
            groups.push(ReactionGroup {
                emoji,
                member_ids: vec![member_id],
            });
        }
    }
    Ok(groups)
}

fn link_attachments(
    tx: &rusqlite::Transaction<'_>,
    message_id: &str,
    uploader_id: &str,
    attachment_ids: &[String],
) -> Result<Vec<Attachment>, StoreError> {
    let mut out = Vec::new();
    for att_id in attachment_ids.iter().take(10) {
        let row: Option<(String, String, i64, String, Option<String>)> = tx
            .query_row(
                "SELECT filename, mime, size, uploader_id, message_id FROM attachments WHERE id = ?1",
                params![att_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (filename, mime, size, owner, existing_msg) = row.ok_or_else(|| {
            StoreError::BadRequest("invalid_attachment", format!("unknown attachment {att_id}"))
        })?;
        if owner != uploader_id || existing_msg.is_some() {
            return Err(StoreError::Forbidden(
                "attachment_unavailable",
                "attachment cannot be attached to this message".into(),
            ));
        }
        tx.execute(
            "UPDATE attachments SET message_id = ?1 WHERE id = ?2",
            params![message_id, att_id],
        )?;
        out.push(Attachment {
            id: att_id.clone(),
            filename,
            mime,
            size: size.max(0) as u64,
        });
    }
    Ok(out)
}

fn mint_secret() -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let mut out = String::with_capacity(43);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

fn hash_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn hash_passphrase(passphrase: &str) -> Result<String, StoreError> {
    if passphrase.chars().count() < 8 {
        return Err(StoreError::BadRequest(
            "weak_passphrase",
            "passphrase must be at least 8 characters".into(),
        ));
    }
    if passphrase.len() > 256 {
        return Err(StoreError::BadRequest(
            "passphrase_too_long",
            "passphrase must be at most 256 bytes".into(),
        ));
    }
    let salt = SaltString::encode_b64(Uuid::new_v4().as_bytes())
        .map_err(|e| StoreError::Internal(format!("salt error: {e}")))?;
    Argon2::default()
        .hash_password(passphrase.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| StoreError::Internal(format!("hash error: {e}")))
}

fn verify_passphrase(passphrase: &str, stored_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(stored_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(passphrase.as_bytes(), &parsed)
        .is_ok()
}
