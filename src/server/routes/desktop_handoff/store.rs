use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Mutex as SessionLock, OwnedMutexGuard};
use tokio::time::Instant;

use crate::services::discord::health::{HumanInputRequest, ThreadTurnRuntime};

const TTL: Duration = Duration::from_secs(600);

pub(super) struct Session {
    pub driver: String,
    pub pid: i32,
    pub window_id: u64,
    pub viewer: Option<String>,
    pub frame: Option<(u64, u32, u32)>,
    pub seq: u64,
    pub content: Option<[u8; 32]>,
    pub resume: Option<(HumanInputRequest, Option<ThreadTurnRuntime>)>,
}

type Entries = HashMap<String, (Instant, Arc<SessionLock<Session>>)>;

#[derive(Clone)]
pub(super) struct Sessions {
    pub driver_bin: Arc<PathBuf>,
    pub entries: Arc<Mutex<Entries>>,
}

impl Sessions {
    pub fn insert(&self, hash: String, session: Session) {
        let deadline = Instant::now() + TTL;
        self.live()
            .insert(hash, (deadline, Arc::new(SessionLock::new(session))));
    }

    pub async fn lock(&self, hash: &str) -> Option<OwnedMutexGuard<Session>> {
        let session = self.live().get(hash).map(|entry| Arc::clone(&entry.1))?;
        let guard = Arc::clone(&session).lock_owned().await;
        let current = self.live().get(hash).map(|entry| Arc::clone(&entry.1))?;
        Arc::ptr_eq(&current, &session).then_some(guard)
    }

    pub fn remove(&self, hash: &str) {
        self.live().remove(hash);
    }

    pub fn live(&self) -> MutexGuard<'_, Entries> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        entries.retain(|hash, (deadline, _)| {
            let live = *deadline > now;
            if !live {
                let bin = Arc::clone(&self.driver_bin);
                let driver = format!("handoff-{hash}");
                tokio::spawn(async move { super::driver::close(&bin, &driver).await });
            }
            live
        });
        entries
    }
}
