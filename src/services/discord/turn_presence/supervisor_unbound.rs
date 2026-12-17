use super::{Effects, Instant, TICK, lock};
use crate::services::discord::pg_wakeup::{self, FALLBACK, Subscription, Topic};
use crate::services::discord::turn_presence::activity::unbound::live::Stamp;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(super) struct Quiet {
    wake: Option<Subscription>,
    entries: Mutex<HashMap<u64, QuietStamp>>,
}

struct QuietStamp {
    read_at: Instant,
    wake_gen: u64,
    stamp: Arc<Stamp>,
}

impl Quiet {
    pub(super) fn new(effects: &impl Effects) -> Self {
        Self {
            wake: effects
                .presence_pool()
                .map(|pool| pg_wakeup::subscribe(pool, Topic::PresenceUnbound)),
            entries: Mutex::default(),
        }
    }

    pub(super) fn begin_tick(&self) -> Option<Subscription> {
        let mut wake = self.wake.clone()?;
        wake.begin_read();
        Some(wake)
    }

    pub(super) async fn wait(&self, now: Instant, mut wake: Option<Subscription>) {
        let next = now + TICK;
        let due = lock(&self.entries)
            .values()
            .map(|entry| entry.read_at + FALLBACK)
            .min();
        if let (Some(wake), Some(due)) = (&mut wake, due) {
            let deadline = if due > now { due.min(next) } else { next };
            tokio::select! {
                () = wake.changed() => {},
                () = tokio::time::sleep_until(deadline) => {},
            }
        } else {
            tokio::time::sleep_until(next).await;
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.wake.as_ref().map_or(0, Subscription::generation)
    }

    pub(super) fn record(&self, channel: u64, read_at: Instant, wake_gen: u64, stamp: Stamp) {
        lock(&self.entries).insert(
            channel,
            QuietStamp {
                read_at,
                wake_gen,
                stamp: Arc::new(stamp),
            },
        );
    }

    pub(super) async fn unchanged(
        &self,
        channel: u64,
        now: Instant,
        effects: &impl Effects,
    ) -> bool {
        let Some(mut entry) = lock(&self.entries).remove(&channel) else {
            return false;
        };
        if !matches!(effects.mailbox(channel).await, (false, None, _)) {
            return false;
        }
        let stamp = entry.stamp.clone();
        if !tokio::task::spawn_blocking(move || stamp.local_poll_unchanged())
            .await
            .unwrap_or(false)
        {
            return false;
        }
        if entry.wake_gen != self.generation()
            || now.saturating_duration_since(entry.read_at) >= FALLBACK
        {
            let Some(wake) = &self.wake else { return false };
            let Some((at, generation)) = entry.stamp.remote_db_unchanged(now, wake).await else {
                return false;
            };
            entry.read_at = at;
            entry.wake_gen = generation;
        }
        lock(&self.entries).insert(channel, entry);
        true
    }
}
