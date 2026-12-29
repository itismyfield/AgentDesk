use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use super::{
    AGY_POST, AlarmNotification, AlarmRouter, NotificationAttempt, NotificationState,
    READER_RETENTION_GRACE, RESUME_PENDING, UnconfirmedPost, locked,
};
use crate::services::tui_o::shadow::{SourceId, source_key};
use crate::services::tui_o::store::STORE_DIR_NAME;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::services::tui_o::writer::{
    AlarmSink, RetainedReader, RetainedReaderReason, WriterAlarm, rotation::MAX_READERS,
};

impl AlarmRouter {
    pub fn agy_post(&self, key: TurnKey, post: &UnconfirmedPost) {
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
        if self.health.latch(&incident, None) {
            tracing::warn!(channel, %incident, is_card = post.is_card, ?alarm, "agy output POST held");
            crate::services::observability::emit_agent_quality_event(
                crate::services::observability::AgentQualityEvent {
                    source_event_id: Some(turn_id),
                    correlation_id: Some(incident.clone()),
                    agent_id: None,
                    provider: self
                        .provider
                        .as_ref()
                        .map(|provider| provider.as_str().to_owned()),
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
            let provider = self
                .provider
                .as_ref()
                .map_or("공급자 미확인", |provider| provider.display_name());
            let input = self
                .verified_input
                .filter(|&(source_channel, message)| {
                    source_channel == channel
                        && message == key.id.get()
                        && crate::domain::human_input::is_real_discord_message_id_value(message)
                })
                .map_or_else(String::new, |(_, message)| {
                    format!(" (사용자 글 번호 {message})")
                });
            let kind = if post.is_card {
                "도구 카드·생각 표시"
            } else {
                "답변 본문·마무리"
            };
            let retained = if self.retained_post_source {
                " 게시하려던 원문은 서버에 남아 있습니다."
            } else {
                " 서버 원문 보존 여부는 확인하지 못했습니다."
            };
            notifier.notify(alert_channel, AlarmNotification {
                channel,
                kind: AGY_POST,
                incident: Some(incident.clone()),
                text: format!("<#{channel}> {provider}{input} {kind}의 게시 여부를 확인하지 못했습니다. 확인되지 않은 동안 자동으로 다시 올리지 않습니다.{retained}"),
            }, attempt);
        }
    }

    pub fn clear_agy_post(&self, key: TurnKey, serial: Option<u64>) {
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
        self.health.activate(&reason, None);
        if self.health.latch(&reason, None) {
            tracing::warn!(
                channel,
                path = %runtime_root.join(STORE_DIR_NAME).join(channel.to_string()).display(),
                "[tui_o] isolated AGY selection with a preserved pane writer store"
            );
        }
    }
}

impl AlarmSink for AlarmRouter {
    fn missed_output(
        &self,
        channel: u64,
        source: &SourceId,
        at: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        let incident = source_key(source);
        let key = format!("tui_o:missed_output:{channel}:{incident}");
        if let Some(notifier) = &self.notifier
            && let Some(attempt) = NotificationAttempt::begin(self.health.clone(), key.clone())
        {
            let when = at.with_timezone(&chrono_tz::Asia::Seoul);
            notifier.notify(channel, AlarmNotification {
                channel,
                kind: "missed_output",
                incident: Some(incident),
                text: format!("{} 무렵의 답을 올리지 못했어요. 이전 작업이 끝났으니 필요한 내용은 다시 요청해 주세요.", when.format("%m월 %d일 %H:%M")),
            }, attempt);
        }
        matches!(
            locked(&self.health.notifications).get(&key),
            Some(NotificationState::Enqueued | NotificationState::Existing)
        )
    }

    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        self.raise_at(channel, &alarm, Instant::now());
    }

    fn raise_halt(&self, channel: u64, alarm: WriterAlarm, position: (u64, u64)) {
        self.route(channel, &alarm, Instant::now(), Some(position));
    }

    fn reconcile_reader_count(&self, channel: u64, count: usize) {
        if count <= MAX_READERS {
            self.health.clear(channel, "too_many_readers");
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
        let was_stalled = locked(&self.health.active).contains_key(&reason);
        let pressured = reading >= MAX_READERS || was_stalled;
        let mut since = locked(&self.health.retained_readers);
        let stalled = if pressured && !retained.is_empty() {
            let current: HashSet<_> = retained.iter().map(|(key, _)| key.as_str()).collect();
            let readers = since.entry(channel).or_default();
            readers.retain(|key, _| current.contains(key.as_str()));
            for (key, _) in retained {
                readers.entry(key.clone()).or_insert(now);
            }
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
            self.health.clear(channel, "reader_retention_stalled");
        }
    }

    fn reconcile_boundary_pending(&self, channel: u64, count: usize) {
        self.health
            .set_pending(channel, "boundary_pending", count > 0);
    }

    fn resume_pending(&self, channel: u64, pending: bool) {
        self.health.set_pending(channel, RESUME_PENDING, pending);
    }

    fn halt_cleared(&self, channel: u64) {
        self.health.clear_halted(channel);
    }

    fn clear_alarm(&self, channel: u64, kind: &str) {
        self.health.clear(channel, kind);
    }
}

impl AlarmSink for Arc<AlarmRouter> {
    fn missed_output(
        &self,
        channel: u64,
        source: &SourceId,
        at: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        self.as_ref().missed_output(channel, source, at)
    }

    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        self.as_ref().raise(channel, alarm);
    }

    fn raise_halt(&self, channel: u64, alarm: WriterAlarm, position: (u64, u64)) {
        self.as_ref().raise_halt(channel, alarm, position);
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

    fn clear_alarm(&self, channel: u64, kind: &str) {
        self.as_ref().clear_alarm(channel, kind);
    }
}
