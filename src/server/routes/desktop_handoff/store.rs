use super::capture::Capture;
use super::driver::Desktop;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{Mutex as SessionLock, OwnedMutexGuard, oneshot};
use tokio::time::Instant;

pub(super) enum ResumeTarget {
    Human(String, serde_json::Value),
    Routine(crate::services::routines::store::ScreenWaitRef, String),
}

pub(super) struct Session {
    pub card: Option<super::card::Card>,
    pub driver: String,
    pub pid: i32,
    pub window_id: u64,
    pub terminal: Option<PathBuf>,
    pub device: Option<std::net::IpAddr>,
    pub expires: Option<chrono::DateTime<chrono::Utc>>,
    pub capture: Option<Capture>,
    pub active_stream: Option<oneshot::Sender<()>>,
    pub resume: Option<ResumeTarget>,
}

impl Session {
    pub async fn finish(&mut self, bin: &std::path::Path, reason: &'static str) {
        self.capture.take();
        if let Some(card) = self.card.take() {
            tokio::spawn(card.close(reason));
        }
        super::driver::close(bin, &self.driver).await;
        if let Some(waiting) = self.terminal.take() {
            super::driver::close_finished_terminal(&waiting);
        }
    }
}

type Entries = HashMap<String, (Instant, Arc<SessionLock<Session>>)>;

#[derive(Clone)]
pub(super) struct Sessions {
    pub desktop: Arc<Desktop>,
    pub deploy_lock: Option<PathBuf>,
    pub entries: Arc<Mutex<Entries>>,
}

impl Sessions {
    pub fn insert(&self, hash: String, session: Session, deadline: Instant) {
        self.live()
            .insert(hash, (deadline, Arc::new(SessionLock::new(session))));
        let entries = Arc::downgrade(&self.entries);
        let bin = self.desktop.driver_bin.clone();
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
        Self::purge(&self.entries, &self.desktop.driver_bin)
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
                    session
                        .finish(&bin, "시간이 지나 화면 공유가 끝났어요.")
                        .await;
                }
            });
            false
        });
        entries
    }
}
