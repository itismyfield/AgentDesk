use super::capture::{Capture, CaptureBackend};
use super::error::HandoffError;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{Mutex as SessionLock, OwnedMutexGuard, oneshot};
use tokio::time::Instant;

use crate::services::discord::health::{HumanInputRequest, ThreadTurnRuntime};

pub(super) enum ResumeTarget {
    Human(HumanInputRequest, Option<ThreadTurnRuntime>),
    Routine(crate::services::routines::store::ScreenWaitRef, String),
}

pub(super) struct Session {
    pub driver: String,
    pub pid: i32,
    pub window_id: u64,
    pub viewer: Option<String>,
    pub capture: Capture,
    pub active_stream: Option<oneshot::Sender<()>>,
    pub resume: Option<ResumeTarget>,
}

type Entries = HashMap<String, (Instant, Arc<SessionLock<Session>>)>;

#[derive(Clone)]
pub(super) struct Sessions {
    pub driver_bin: Arc<PathBuf>,
    pub backend: Arc<dyn CaptureBackend>,
    pub entries: Arc<Mutex<Entries>>,
}

impl Sessions {
    pub fn insert(&self, hash: String, session: Session, deadline: Instant) {
        self.live()
            .insert(hash, (deadline, Arc::new(SessionLock::new(session))));
        let entries = Arc::downgrade(&self.entries);
        let bin = self.driver_bin.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(entries) = entries.upgrade() {
                drop(Self::purge(&entries, &bin));
            }
        });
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
        Self::purge(&self.entries, &self.driver_bin)
    }

    fn purge<'a>(entries: &'a Mutex<Entries>, bin: &Arc<PathBuf>) -> MutexGuard<'a, Entries> {
        let now = Instant::now();
        let mut entries = entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, (deadline, session)| {
            if *deadline > now {
                return true;
            }
            let bin = bin.clone();
            let session = session.clone();
            tokio::spawn(async move {
                let mut session = session.lock().await;
                if session.resume.take().is_some() {
                    session.capture.stop(HandoffError::Closed);
                    super::driver::close(&bin, &session.driver).await;
                }
            });
            false
        });
        entries
    }
}
