use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::mpsc;
use vibecord_proto::{ServerFrame, VoiceParticipant};

#[derive(Clone)]
pub enum Outbound {
    Frame(ServerFrame),
    Binary(Vec<u8>),
}

struct Session {
    member_id: String,
    device_id: String,
    tx: mpsc::UnboundedSender<Outbound>,
    voice: Option<VoiceParticipant>,
    last_keyframe: Option<Vec<u8>>,
}

pub struct Hub {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<u64, Session>>,
}

impl Hub {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn register(
        &self,
        member_id: String,
        device_id: String,
    ) -> (u64, mpsc::UnboundedReceiver<Outbound>, bool) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        let mut sessions = self.sessions.lock().unwrap();
        let was_online = sessions.values().any(|s| s.member_id == member_id);
        sessions.insert(
            id,
            Session {
                member_id,
                device_id,
                tx,
                voice: None,
                last_keyframe: None,
            },
        );
        (id, rx, !was_online)
    }

    pub fn unregister(&self, session_id: u64) -> Option<(String, bool, bool)> {
        let mut sessions = self.sessions.lock().unwrap();
        let removed = sessions.remove(&session_id)?;
        let still_online = sessions.values().any(|s| s.member_id == removed.member_id);
        Some((removed.member_id, !still_online, removed.voice.is_some()))
    }

    pub fn broadcast(&self, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        let msg = Outbound::Frame(frame);
        for session in sessions.values() {
            let _ = session.tx.send(msg.clone());
        }
    }

    pub fn send_to(&self, session_id: u64, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get(&session_id) {
            let _ = session.tx.send(Outbound::Frame(frame));
        }
    }

    pub fn send_to_device(&self, device_id: &str, frame: ServerFrame) -> bool {
        let sessions = self.sessions.lock().unwrap();
        let msg = Outbound::Frame(frame);
        let mut sent = false;
        for session in sessions.values() {
            if session.device_id == device_id {
                let _ = session.tx.send(msg.clone());
                sent = true;
            }
        }
        sent
    }

    pub fn send_to_member(&self, member_id: &str, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        let msg = Outbound::Frame(frame);
        for session in sessions.values() {
            if session.member_id == member_id {
                let _ = session.tx.send(msg.clone());
            }
        }
    }

    pub fn broadcast_except(&self, skip_session_id: u64, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        let msg = Outbound::Frame(frame);
        for (id, session) in sessions.iter() {
            if *id != skip_session_id {
                let _ = session.tx.send(msg.clone());
            }
        }
    }

    /// Relays a binary screen-share frame from `sender_session_id` to all other
    /// sessions currently in the same voice channel, caching H.264 keyframes for instant join.
    pub fn relay_voice_binary(&self, sender_session_id: u64, payload: Vec<u8>) {
        let mut sessions = self.sessions.lock().unwrap();
        let (channel_id, device_id) = match sessions.get(&sender_session_id) {
            Some(s) => match &s.voice {
                Some(v) => (v.channel_id.clone(), s.device_id.clone()),
                None => return,
            },
            None => return,
        };
        let dev_bytes = device_id.as_bytes();
        let (packet, is_keyframe) = if payload.len() >= 3 && payload[0] == 0x02 {
            // H.264 Annex-B: client sends [0x02][flags][annex_b]; server tags with device_id:
            // [0x02][flags][dev_id_len: u16 BE][dev_id UTF-8][annex_b]
            let flags = payload[1];
            let mut pkt = Vec::with_capacity(4 + dev_bytes.len() + payload.len() - 2);
            pkt.push(0x02);
            pkt.push(flags);
            pkt.extend_from_slice(&(dev_bytes.len() as u16).to_be_bytes());
            pkt.extend_from_slice(dev_bytes);
            pkt.extend_from_slice(&payload[2..]);
            (pkt, (flags & 1) != 0)
        } else {
            // Legacy JPEG: [0x01][dev_id_len: u16 BE][dev_id UTF-8][jpeg]
            let mut pkt = Vec::with_capacity(3 + dev_bytes.len() + payload.len());
            pkt.push(0x01);
            pkt.extend_from_slice(&(dev_bytes.len() as u16).to_be_bytes());
            pkt.extend_from_slice(dev_bytes);
            pkt.extend_from_slice(&payload);
            (pkt, false)
        };
        if is_keyframe {
            if let Some(sender) = sessions.get_mut(&sender_session_id) {
                sender.last_keyframe = Some(packet.clone());
            }
        }
        let msg = Outbound::Binary(packet);
        for (&id, session) in sessions.iter() {
            if id != sender_session_id
                && session
                    .voice
                    .as_ref()
                    .is_some_and(|v| v.channel_id == channel_id)
            {
                let _ = session.tx.send(msg.clone());
            }
        }
    }

    pub fn voice_join(&self, session_id: u64, channel_id: String) -> Vec<VoiceParticipant> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(&session_id) {
            session.voice = Some(VoiceParticipant {
                channel_id: channel_id.clone(),
                member_id: session.member_id.clone(),
                device_id: session.device_id.clone(),
                muted: false,
                deafened: false,
                streaming: false,
            });
            session.last_keyframe = None;
        }
        // Replay cached H.264 keyframes from active streamers in this channel for instant video start.
        let cached: Vec<Vec<u8>> = sessions
            .iter()
            .filter(|(id, s)| {
                **id != session_id
                    && s.voice
                        .as_ref()
                        .is_some_and(|v| v.channel_id == channel_id && v.streaming)
            })
            .filter_map(|(_, s)| s.last_keyframe.clone())
            .collect();
        if let Some(joiner) = sessions.get(&session_id) {
            for pkt in cached {
                let _ = joiner.tx.send(Outbound::Binary(pkt));
            }
        }
        collect_voice(&sessions)
    }

    pub fn voice_leave(&self, session_id: u64) -> Vec<VoiceParticipant> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(&session_id) {
            session.voice = None;
            session.last_keyframe = None;
        }
        collect_voice(&sessions)
    }

    pub fn voice_state(
        &self,
        session_id: u64,
        muted: bool,
        deafened: bool,
        streaming: bool,
    ) -> Vec<VoiceParticipant> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(&session_id) {
            if let Some(v) = &mut session.voice {
                v.muted = muted;
                v.deafened = deafened;
                v.streaming = streaming;
            }
            if !streaming {
                session.last_keyframe = None;
            }
        }
        collect_voice(&sessions)
    }

    pub fn voice_participants(&self) -> Vec<VoiceParticipant> {
        let sessions = self.sessions.lock().unwrap();
        collect_voice(&sessions)
    }

    pub fn clear_voice_channel(&self, channel_id: &str) -> Vec<VoiceParticipant> {
        let mut sessions = self.sessions.lock().unwrap();
        for session in sessions.values_mut() {
            if session
                .voice
                .as_ref()
                .is_some_and(|v| v.channel_id == channel_id)
            {
                session.voice = None;
            }
        }
        collect_voice(&sessions)
    }

    pub fn online_member_ids(&self) -> Vec<String> {
        let sessions = self.sessions.lock().unwrap();
        let mut ids: Vec<String> = sessions
            .values()
            .map(|s| s.member_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        ids.sort();
        ids
    }

    pub fn disconnect_member(&self, member_id: &str) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        let had_voice = sessions
            .values()
            .any(|s| s.member_id == member_id && s.voice.is_some());
        sessions.retain(|_, s| s.member_id != member_id);
        had_voice
    }

    pub fn disconnect_device(&self, device_id: &str) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        let had_voice = sessions
            .values()
            .any(|s| s.device_id == device_id && s.voice.is_some());
        sessions.retain(|_, s| s.device_id != device_id);
        had_voice
    }
}

fn collect_voice(sessions: &HashMap<u64, Session>) -> Vec<VoiceParticipant> {
    let mut list: Vec<VoiceParticipant> = sessions
        .values()
        .filter_map(|s| s.voice.clone())
        .collect();
    list.sort_by(|a, b| {
        a.channel_id
            .cmp(&b.channel_id)
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
    list
}
