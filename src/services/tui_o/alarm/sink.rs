use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use super::{
    AGY_POST, AlarmNotification, AlarmRouter, NotificationAttempt, READER_RETENTION_GRACE,
    UnconfirmedPost, locked,
};
use crate::services::tui_o::store::STORE_DIR_NAME;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::services::tui_o::writer::{
    AlarmSink, RetainedReader, RetainedReaderReason, WriterAlarm, rotation::MAX_READERS,
};

impl AlarmRouter {
    pub(crate) fn agy_post(&self, key: TurnKey, post: &UnconfirmedPost) {
        let channel = key.destination.get();
        let turn_id = crate::db::turns::discord_turn_id(channel, key.id.get());
        let incident = format!("agy:{turn_id}:{}", post.serial);
        locked(&self.health.agy_posts)
            .entry((channel, key.nonce))
            .or_default()
            .insert(post.serial);
        let alarm = if post.ambiguous {
            WriterAlarm::Ambiguous {
                serial: post.serial,
            }
        } else {
            WriterAlarm::Unresolved {
                serial: post.serial,
                reason: post.reason.into(),
                stalls_output: !post.is_card,
            }
        };
        if self.health.latch(&incident) {
            tracing::warn!(channel, %incident, is_card = post.is_card, ?alarm, "agy output POST held");
            crate::services::observability::emit_agent_quality_event(
                crate::services::observability::AgentQualityEvent {
                    source_event_id: Some(turn_id),
                    correlation_id: Some(incident.clone()),
                    agent_id: None,
                    provider: Some("antigravity".into()),
                    channel_id: Some(channel.to_string()),
                    card_id: None,
                    event_type: AGY_POST.into(),
                    payload: serde_json::json!({
                        "serial": post.serial, "is_card": post.is_card,
                        "ambiguous": post.ambiguous, "reason": post.reason,
                    }),
                },
            );
        }
        let (Some(alert_channel), Some(notifier)) = (self.alert_channel, &self.notifier) else {
            return;
        };
        if alert_channel == channel {
            return;
        }
        if let Some(attempt) = NotificationAttempt::begin(self.health.clone(), incident.clone()) {
            let kind = if post.is_card {
                "tool card"
            } else {
                "body/footer"
            };
            notifier.notify(alert_channel, AlarmNotification {
                channel,
                kind: AGY_POST,
                incident: Some(incident.clone()),
                text: format!("[tui_o] agy {kind} delivery on channel {channel} needs operator confirmation ({incident}, {}): {alarm:?}. The original POST will not be resent.", post.reason),
            }, attempt);
        }
    }

    pub(crate) fn clear_agy_post(&self, key: TurnKey, serial: Option<u64>) {
        let mut posts = locked(&self.health.agy_posts);
        let identity = (key.destination.get(), key.nonce);
        if let Some(serial) = serial {
            if let Some(active) = posts.get_mut(&identity) {
                active.remove(&serial);
                if active.is_empty() {
                    posts.remove(&identity);
                }
            }
        } else {
            posts.remove(&identity);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn provider_conflict_for_test(&self, channel: u64, runtime_root: &Path) {
        self.provider_conflict(channel, runtime_root);
    }

    pub(crate) fn provider_conflict(&self, channel: u64, runtime_root: &Path) {
        let reason = format!("tui_o:provider_conflict:{channel}");
        self.health.activate(&reason);
        if self.health.latch(&reason) {
            tracing::warn!(
                channel,
                path = %runtime_root.join(STORE_DIR_NAME).join(channel.to_string()).display(),
                "[tui_o] isolated AGY selection with a preserved pane writer store"
            );
        }
    }
}

impl AlarmSink for AlarmRouter {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        self.raise_at(channel, &alarm, Instant::now());
    }

    fn reconcile_reader_count(&self, channel: u64, count: usize) {
        if count <= MAX_READERS {
            locked(&self.health.active).remove(&format!("tui_o:too_many_readers:{channel}"));
        }
    }

    fn reconcile_retained_readers(
        &self,
        channel: u64,
        reading: usize,
        retained: &[RetainedReader],
    ) {
        let reason = format!("tui_o:reader_retention_stalled:{channel}");
        let now = tokio::time::Instant::now();
        let was_stalled = locked(&self.health.active).contains(&reason);
        let pressured = reading >= MAX_READERS || was_stalled;
        let mut since = locked(&self.health.retained_readers);
        let stalled = if pressured && !retained.is_empty() {
            let current: HashSet<_> = retained.iter().map(|(key, _)| key.as_str()).collect();
            let readers = since.entry(channel).or_default();
            readers.retain(|key, _| current.contains(key.as_str()));
            for (key, _) in retained {
                readers.entry(key.clone()).or_insert(now);
            }
            // An unfinished scan gets the normal grace period before it can raise an alarm.
            let resolved = retained
                .iter()
                .filter(|(_, reason)| *reason != RetainedReaderReason::AgeScanPending)
                .count();
            was_stalled
                || resolved > MAX_READERS
                || readers.values().any(|started| {
                    now.saturating_duration_since(*started) >= READER_RETENTION_GRACE
                })
        } else {
            since.remove(&channel);
            false
        };
        drop(since);
        if stalled {
            self.raise(
                channel,
                WriterAlarm::ReaderRetentionStalled {
                    reading,
                    retained: retained.len(),
                    sources: retained.to_vec(),
                },
            );
        } else {
            locked(&self.health.active).remove(&reason);
        }
    }

    fn reconcile_boundary_pending(&self, channel: u64, count: usize) {
        let reason = format!("tui_o:boundary_pending:{channel}");
        let mut active = locked(&self.health.active);
        if count == 0 {
            active.remove(&reason);
        } else {
            active.insert(reason);
        }
    }

    fn resume_pending(&self, channel: u64, pending: bool) {
        self.health.set_resume_pending(channel, pending);
    }

    fn halt_cleared(&self, channel: u64) {
        self.health.clear_halted(channel);
    }

    fn unresolved_cleared(&self, channel: u64) {
        self.health.clear_unresolved(channel);
    }

    fn waiting_cleared(&self, channel: u64) {
        self.health.clear_waiting(channel);
    }
}

impl AlarmSink for Arc<AlarmRouter> {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        self.as_ref().raise(channel, alarm);
    }

    fn reconcile_reader_count(&self, channel: u64, count: usize) {
        self.as_ref().reconcile_reader_count(channel, count);
    }

    fn reconcile_retained_readers(
        &self,
        channel: u64,
        reading: usize,
        retained: &[RetainedReader],
    ) {
        self.as_ref()
            .reconcile_retained_readers(channel, reading, retained);
    }

    fn reconcile_boundary_pending(&self, channel: u64, count: usize) {
        self.as_ref().reconcile_boundary_pending(channel, count);
    }

    fn resume_pending(&self, channel: u64, pending: bool) {
        self.as_ref().resume_pending(channel, pending);
    }

    fn halt_cleared(&self, channel: u64) {
        self.as_ref().halt_cleared(channel);
    }

    fn unresolved_cleared(&self, channel: u64) {
        self.as_ref().unresolved_cleared(channel);
    }

    fn waiting_cleared(&self, channel: u64) {
        self.as_ref().waiting_cleared(channel);
    }
}
