use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::driver::{self, Window};
use crate::server::routes::agents_turn_target::AgentTurnTarget;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Resume {
    Delivered,
    Failed(&'static str),
}

#[derive(Clone, Copy)]
pub(super) struct FrameKey {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
}

pub(super) enum Phase {
    Open,
    Used(String),
    Done { viewer: String, resume: Resume },
    Closed,
}

pub(super) struct Session {
    pub driver_bin: PathBuf,
    pub driver_session: String,
    pub window: Window,
    pub direct_only: bool,
    pub frame: Option<FrameKey>,
    pub seq: u64,
    pub phase: Phase,
    pub expires_at: DateTime<Utc>,
    pub resume: Option<ResumeTarget>,
    pub driver_started: bool,
}

pub(super) struct ResumeTarget {
    pub target: AgentTurnTarget,
    pub author: u64,
    pub text: String,
}

impl Session {
    pub fn new(
        hash: &str,
        driver_bin: PathBuf,
        window: Window,
        direct_only: bool,
        resume: ResumeTarget,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            driver_bin,
            driver_session: format!("handoff-{hash}"),
            window,
            direct_only,
            frame: None,
            seq: 0,
            phase: Phase::Open,
            expires_at: now + TimeDelta::minutes(10),
            resume: Some(resume),
            driver_started: false,
        }
    }

    pub async fn end_driver(&mut self) {
        self.frame = None;
        if std::mem::take(&mut self.driver_started) {
            driver::close(&self.driver_bin, &self.driver_session).await;
        }
    }
}

struct Entry {
    channel: u64,
    expires_at: DateTime<Utc>,
    session: Arc<Mutex<Session>>,
}

#[derive(Default)]
pub(super) struct Sessions {
    entries: Mutex<HashMap<String, Entry>>,
    creating: Mutex<()>,
}

pub(super) enum Missing {
    Unknown,
    Expired,
}

impl Sessions {
    pub async fn insert(&self, hash: String, channel: u64, session: Session, now: DateTime<Utc>) {
        let _creating = self.creating.lock().await;
        let previous: Vec<_> = {
            let mut map = self.entries.lock().await;
            prune(&mut map, now);
            map.iter()
                .filter(|(_, entry)| entry.channel == channel)
                .map(|(hash, entry)| (hash.clone(), Arc::clone(&entry.session)))
                .collect()
        };
        for (hash, entry) in previous {
            let mut old = entry.lock_owned().await;
            if matches!(old.phase, Phase::Open | Phase::Used(_)) {
                old.phase = Phase::Closed;
                self.entries.lock().await.remove(&hash);
                old.end_driver().await;
                break;
            }
        }
        self.entries.lock().await.insert(
            hash,
            Entry {
                channel,
                expires_at: session.expires_at,
                session: Arc::new(Mutex::new(session)),
            },
        );
    }

    pub async fn lookup(
        &self,
        hash: &str,
        now: DateTime<Utc>,
    ) -> Result<OwnedMutexGuard<Session>, Missing> {
        let session = {
            let mut map = self.entries.lock().await;
            let entry = map
                .get(hash)
                .map(|entry| (entry.expires_at, Arc::clone(&entry.session)));
            prune(&mut map, now);
            match entry {
                Some((deadline, _)) if deadline <= now => return Err(Missing::Expired),
                Some((_, session)) => session,
                None => return Err(Missing::Unknown),
            }
        };
        Ok(session.lock_owned().await)
    }
}

fn prune(map: &mut HashMap<String, Entry>, now: DateTime<Utc>) {
    map.retain(|_, entry| {
        if entry.expires_at > now {
            return true;
        }
        let Ok(mut session) = Arc::clone(&entry.session).try_lock_owned() else {
            return true;
        };
        session.phase = Phase::Closed;
        if session.driver_started {
            tokio::spawn(async move { session.end_driver().await });
        }
        false
    });
}
