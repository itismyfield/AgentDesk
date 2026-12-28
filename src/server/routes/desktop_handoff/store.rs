use super::capture::{Capture, CaptureBackend};
use super::error::HandoffError;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{Mutex as SessionLock, OwnedMutexGuard, oneshot};
use tokio::time::Instant;

pub(super) async fn remember(
    pool: &sqlx::PgPool,
    key: &str,
    target: serde_json::Value,
    expires: chrono::DateTime<chrono::Utc>,
) -> Result<(), HandoffError> {
    sqlx::query(
        "WITH expired AS (
        DELETE FROM kv_meta WHERE setting_name='handoff_viewer' AND expires_at<=now()
    ) INSERT INTO kv_meta(setting_name,scope_key,value,expires_at)
      VALUES ('handoff_viewer',$1,$2,$3)",
    )
    .bind(key)
    .bind(target.to_string())
    .bind(expires)
    .execute(pool)
    .await
    .map(drop)
    .map_err(|_| HandoffError::Unavailable)
}

pub(super) async fn claim(
    pool: &sqlx::PgPool,
    key: &str,
) -> Result<(sqlx::PgTransaction<'static>, String, serde_json::Value), HandoffError> {
    let unavailable = HandoffError::Unavailable;
    let mut tx = pool.begin().await.map_err(|_| unavailable)?;
    let raw: String = sqlx::query_scalar(
        "DELETE FROM kv_meta WHERE key=(
        SELECT key FROM kv_meta WHERE setting_name='handoff_viewer' AND scope_key=$1
          AND expires_at>now() FOR UPDATE SKIP LOCKED) RETURNING value",
    )
    .bind(key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| unavailable)?
    .ok_or(HandoffError::Closed)?;
    let (agent, payload) = serde_json::from_str(&raw).map_err(|_| unavailable)?;
    Ok((tx, agent, payload))
}

pub(super) enum ResumeTarget {
    Human(String, serde_json::Value),
    Routine(crate::services::routines::store::ScreenWaitRef, String),
}

pub(super) struct Session {
    pub card: Option<super::card::Card>,
    pub driver: String,
    pub pid: i32,
    pub window_id: u64,
    pub viewer: Option<String>,
    pub expires: chrono::DateTime<chrono::Utc>,
    pub capture: Capture,
    pub active_stream: Option<oneshot::Sender<()>>,
    pub resume: Option<ResumeTarget>,
}

impl Session {
    pub async fn finish(&mut self, bin: &std::path::Path, reason: &'static str) {
        self.capture.stop(HandoffError::Closed);
        if let Some(card) = self.card.take() {
            tokio::spawn(card.close(reason));
        }
        super::driver::close(bin, &self.driver).await;
    }
}

type Entries = HashMap<String, (Instant, Arc<SessionLock<Session>>)>;

#[derive(Clone)]
pub(super) struct Sessions {
    pub driver_bin: Arc<PathBuf>,
    pub creation_root: Option<PathBuf>,
    pub deploy_lock: Option<PathBuf>,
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
