use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::mpsc;
use vibenet_proto::ServerFrame;

struct Session {
    member_id: String,
    device_id: String,
    tx: mpsc::UnboundedSender<ServerFrame>,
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
    ) -> (u64, mpsc::UnboundedReceiver<ServerFrame>, bool) {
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
            },
        );
        (id, rx, !was_online)
    }

    pub fn unregister(&self, session_id: u64) -> Option<(String, bool)> {
        let mut sessions = self.sessions.lock().unwrap();
        let removed = sessions.remove(&session_id)?;
        let still_online = sessions.values().any(|s| s.member_id == removed.member_id);
        Some((removed.member_id, !still_online))
    }

    pub fn broadcast(&self, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        for session in sessions.values() {
            let _ = session.tx.send(frame.clone());
        }
    }

    pub fn send_to(&self, session_id: u64, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get(&session_id) {
            let _ = session.tx.send(frame);
        }
    }

    pub fn broadcast_except(&self, skip_session_id: u64, frame: ServerFrame) {
        let sessions = self.sessions.lock().unwrap();
        for (id, session) in sessions.iter() {
            if *id != skip_session_id {
                let _ = session.tx.send(frame.clone());
            }
        }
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

    pub fn disconnect_member(&self, member_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| s.member_id != member_id);
    }

    pub fn disconnect_device(&self, device_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| s.device_id != device_id);
    }
}
