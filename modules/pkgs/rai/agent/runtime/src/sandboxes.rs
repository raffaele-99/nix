use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use rai_protocol::{Event, SandboxInfo, SandboxState};
use rai_sandbox::{DockerSandbox, NullSandbox, Sandbox};
use rai_tree::SandboxMode;
use serde::Deserialize;
use tokio::sync::{Notify, broadcast};

use crate::ConnId;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const NO_SANDBOX_ID: &str = "none";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Meta {
    mode: SandboxMode,
    container: String,
}

struct Slot {
    id: String,
    mode: SandboxMode,
    live: Option<Arc<DockerSandbox>>,
}

impl Slot {
    fn state(&self) -> SandboxState {
        match &self.live {
            None => SandboxState::Starting,
            Some(s) if s.closed().is_cancelled() => SandboxState::Gone,
            Some(_) => SandboxState::Ready,
        }
    }

    fn info(&self) -> SandboxInfo {
        SandboxInfo {
            id: self.id.clone(),
            mode: self.mode,
            state: self.state(),
        }
    }
}

pub struct SandboxPool {
    dir: PathBuf,
    sandboxed: bool,
    events: broadcast::Sender<Event>,
    shared: Mutex<HashMap<String, Slot>>,
    sessions: Mutex<HashMap<ConnId, Slot>>,
    wake: Notify,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn read_meta(path: &Path) -> Option<Meta> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

impl SandboxPool {
    pub fn new(
        dir: PathBuf,
        events: broadcast::Sender<Event>,
        sandboxed: bool,
    ) -> Arc<SandboxPool> {
        Arc::new(SandboxPool {
            dir,
            sandboxed,
            events,
            shared: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            wake: Notify::new(),
        })
    }

    async fn connect(&self, id: &str, mode: SandboxMode) -> Option<Arc<DockerSandbox>> {
        let meta = read_meta(&self.dir.join(format!("{id}.json")))?;
        if meta.mode != mode {
            return None;
        }
        let sandbox = match DockerSandbox::connect(&meta.container).await {
            Ok(s) => Arc::new(s),
            Err(e) => {
                eprintln!("failed to connect to sandbox {id}: {e}");
                return None;
            }
        };

        let info = SandboxInfo {
            id: id.to_string(),
            mode,
            state: SandboxState::Gone,
        };
        let closed = sandbox.closed();
        let events = self.events.clone();
        tokio::spawn(async move {
            closed.cancelled().await;
            let _ = events.send(Event::SandboxGone(info));
        });
        Some(sandbox)
    }

    fn announce(&self, id: &str, mode: SandboxMode) {
        let _ = self.events.send(Event::SandboxReady(SandboxInfo {
            id: id.to_string(),
            mode,
            state: SandboxState::Ready,
        }));
    }

    pub async fn run(self: Arc<Self>) {
        if !self.sandboxed {
            return;
        }
        loop {
            self.poll_shared().await;
            self.poll_sessions().await;
            let _ = tokio::time::timeout(POLL_INTERVAL, self.wake.notified()).await;
        }
    }

    async fn poll_shared(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut found = vec![];
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !valid_id(id) {
                continue;
            }
            if let Some(meta) = read_meta(&path)
                && meta.mode != SandboxMode::Session
            {
                found.push((id.to_string(), meta.mode));
            }
        }

        for (id, mode) in found {
            let ready = {
                let mut shared = self.shared.lock().unwrap();
                let slot = shared.entry(id.clone()).or_insert_with(|| Slot {
                    id: id.clone(),
                    mode,
                    live: None,
                });
                slot.mode = mode;
                slot.state() == SandboxState::Ready
            };
            if ready {
                continue;
            }
            if let Some(sandbox) = self.connect(&id, mode).await {
                if let Some(slot) = self.shared.lock().unwrap().get_mut(&id) {
                    slot.live = Some(sandbox);
                }
                self.announce(&id, mode);
            }
        }
    }

    async fn poll_sessions(&self) {
        let pending: Vec<(ConnId, String)> = self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, slot)| slot.live.is_none())
            .map(|(conn, slot)| (*conn, slot.id.clone()))
            .collect();

        for (conn, id) in pending {
            if let Some(sandbox) = self.connect(&id, SandboxMode::Session).await {
                let attached = match self.sessions.lock().unwrap().get_mut(&conn) {
                    Some(slot) if slot.id == id => {
                        slot.live = Some(sandbox);
                        true
                    }
                    _ => false,
                };
                if attached {
                    self.announce(&id, SandboxMode::Session);
                }
            }
        }
    }

    pub fn attach(
        &self,
        conn: ConnId,
        session: Option<String>,
    ) -> Result<Vec<SandboxInfo>, String> {
        if !self.sandboxed {
            if session.is_some() {
                return Err("This workspace has no sandboxes".to_string());
            }
            return Ok(vec![SandboxInfo {
                id: NO_SANDBOX_ID.to_string(),
                mode: SandboxMode::None,
                state: SandboxState::Ready,
            }]);
        }

        if let Some(id) = session {
            if !valid_id(&id) {
                return Err("Invalid session".to_string());
            }
            match read_meta(&self.dir.join(format!("{id}.json"))) {
                Some(meta) if meta.mode == SandboxMode::Session => {}
                _ => return Err("Unknown session".to_string()),
            }
            let mut sessions = self.sessions.lock().unwrap();
            if sessions.contains_key(&conn) {
                return Err("Already attached".to_string());
            }
            if sessions.values().any(|s| s.id == id) {
                return Err("Session is already attached".to_string());
            }
            sessions.insert(
                conn,
                Slot {
                    id,
                    mode: SandboxMode::Session,
                    live: None,
                },
            );
            self.wake.notify_one();
        }

        let mut list: Vec<SandboxInfo> = self
            .shared
            .lock()
            .unwrap()
            .values()
            .map(Slot::info)
            .collect();
        list.sort_by_key(|s| s.mode as u8);
        if let Some(slot) = self.sessions.lock().unwrap().get(&conn) {
            list.push(slot.info());
        }
        Ok(list)
    }

    pub fn detach(&self, conn: ConnId) {
        self.sessions.lock().unwrap().remove(&conn);
    }

    pub fn session_of(&self, conn: ConnId) -> Option<String> {
        self.sessions
            .lock()
            .unwrap()
            .get(&conn)
            .map(|s| s.id.clone())
    }

    pub fn get(&self, conn: ConnId, id: &str) -> Result<(Arc<dyn Sandbox>, SandboxMode), String> {
        if !self.sandboxed {
            return match id {
                NO_SANDBOX_ID => Ok((Arc::new(NullSandbox) as Arc<dyn Sandbox>, SandboxMode::None)),
                _ => Err(format!("Unknown sandbox {id}")),
            };
        }

        let sessions = self.sessions.lock().unwrap();
        let shared = self.shared.lock().unwrap();
        let slot = match sessions.get(&conn).filter(|s| s.id == id) {
            Some(slot) => slot,
            None => shared
                .get(id)
                .ok_or_else(|| format!("Unknown sandbox {id}"))?,
        };

        match &slot.live {
            Some(sandbox) if !sandbox.closed().is_cancelled() => {
                Ok((sandbox.clone() as Arc<dyn Sandbox>, slot.mode))
            }
            Some(_) if slot.mode == SandboxMode::Session => Err("Sandbox gone".to_string()),
            _ => Err("Sandbox starting".to_string()),
        }
    }
}
