use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::domain::provider::ProviderKind;
use sqlx::PgPool;

use super::shadow::{source_key, tap::TuiOConfig};
#[cfg(test)]
use super::writer::AlarmSink;
use super::writer::WriterAlarm;

mod sink;

pub(crate) const NOT_FOUND_THRESHOLD: usize = 3;
pub(crate) const NOT_FOUND_WINDOW: Duration = Duration::from_secs(3600);

pub(crate) const ALARM_SOURCE: &str = "tui_o_alarm";
pub(crate) const ALARM_REASON_CODE: &str = "tui_o.writer_alarm";
const ENQUEUE_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(30);
const ENQUEUE_ATTEMPT_CAP: u32 = 12;
const READER_RETENTION_GRACE: Duration = Duration::from_secs(2 * 3600);

pub trait AlarmNotifier: Send + Sync {
    fn notify(&self, alert_channel: u64, alarm: AlarmNotification, attempt: NotificationAttempt);
}

#[derive(Default)]
pub struct AlarmHealth {
    raised: Mutex<BTreeMap<String, BTreeSet<Option<String>>>>,
    notifications: Mutex<HashMap<String, NotificationState>>,
    active: Mutex<BTreeMap<String, String>>,
    agy_posts: Mutex<HashMap<(u64, uuid::Uuid), BTreeSet<u64>>>,
    retained_readers: Mutex<HashMap<u64, HashMap<String, tokio::time::Instant>>>,
    not_found: Mutex<HashMap<u64, NotFoundWindow>>,
}

#[derive(Default)]
struct NotFoundWindow {
    hits: VecDeque<Instant>,
    incident: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotificationState {
    Pending,
    RetryWaiting,
    Exhausted,
    Enqueued,
    Existing,
}

pub struct AlarmNotification {
    channel: u64,
    kind: &'static str,
    incident: Option<String>,
    text: String,
}

pub struct NotificationAttempt {
    health: Arc<AlarmHealth>,
    reason: String,
    finished: bool,
}

impl NotificationAttempt {
    fn begin(health: Arc<AlarmHealth>, reason: String) -> Option<Self> {
        let mut notifications = locked(&health.notifications);
        if notifications.contains_key(&reason) {
            return None;
        }
        notifications.insert(reason.clone(), NotificationState::Pending);
        drop(notifications);
        Some(Self {
            health,
            reason,
            finished: false,
        })
    }

    fn commit(mut self) {
        locked(&self.health.notifications).insert(self.reason.clone(), NotificationState::Enqueued);
        self.finished = true;
    }

    fn existing(mut self) {
        self.state(NotificationState::Existing);
        self.finished = true;
    }

    fn exhausted(mut self) {
        self.state(NotificationState::Exhausted);
        self.finished = true;
    }

    fn state(&self, state: NotificationState) {
        locked(&self.health.notifications).insert(self.reason.clone(), state);
    }
}

impl Drop for NotificationAttempt {
    fn drop(&mut self) {
        if !self.finished {
            locked(&self.health.notifications).remove(&self.reason);
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn within_window(hit: Instant, now: Instant) -> bool {
    now.saturating_duration_since(hit) < NOT_FOUND_WINDOW
}

impl AlarmHealth {
    fn latch(&self, reason: &str, incident: Option<&str>) -> bool {
        locked(&self.raised)
            .entry(reason.to_owned())
            .or_default()
            .insert(incident.map(str::to_owned))
    }

    fn activate(&self, reason: &str, incident: Option<String>) -> String {
        locked(&self.active)
            .entry(reason.to_string())
            .or_insert_with(|| incident.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()))
            .clone()
    }

    fn clear(&self, channel: u64, kind: &str) {
        locked(&self.active).remove(&format!("tui_o:{kind}:{channel}"));
    }

    fn record_not_found(&self, channel: u64, now: Instant) -> Option<String> {
        let mut not_found = locked(&self.not_found);
        let NotFoundWindow { hits, incident } = not_found.entry(channel).or_default();
        while hits.front().is_some_and(|hit| !within_window(*hit, now)) {
            hits.pop_front();
        }
        hits.push_back(now);
        if hits.len() == NOT_FOUND_THRESHOLD {
            *incident = uuid::Uuid::new_v4().to_string();
        }
        (hits.len() >= NOT_FOUND_THRESHOLD).then(|| incident.clone())
    }

    fn set_pending(&self, channel: u64, kind: &str, pending: bool) {
        if pending {
            self.activate(&format!("tui_o:{kind}:{channel}"), None);
        } else {
            self.clear(channel, kind);
        }
    }

    fn clear_halted(&self, channel: u64) {
        let mut active = locked(&self.active);
        let reason = format!("tui_o:halted:{channel}");
        if active.remove(&reason).is_some()
            && let Some(warnings) = locked(&self.raised).get_mut(&reason)
        {
            warnings.clear();
        }
        active.remove(&format!("tui_o:blocked:{channel}"));
    }

    pub fn current_at(&self, now: Instant) -> Vec<String> {
        let mut current: BTreeSet<_> = locked(&self.active).keys().cloned().collect();
        current.extend(
            locked(&self.agy_posts)
                .keys()
                .map(|(channel, _)| format!("tui_o:{AGY_POST}:{channel}")),
        );
        locked(&self.not_found).retain(|channel, NotFoundWindow { hits, .. }| {
            hits.retain(|hit| within_window(*hit, now));
            if hits.len() >= NOT_FOUND_THRESHOLD {
                current.insert(format!("tui_o:{NOT_FOUND_FREQUENT}:{channel}"));
            }
            !hits.is_empty()
        });
        current.into_iter().collect()
    }

    #[cfg(test)]
    fn history(&self) -> Vec<String> {
        locked(&self.raised).keys().cloned().collect()
    }
}

static PROCESS_HEALTH: LazyLock<Arc<AlarmHealth>> = LazyLock::new(Arc::default);

pub fn health_reasons() -> Vec<String> {
    PROCESS_HEALTH.current_at(Instant::now())
}

pub fn gateway_resumed(channel: u64) {
    PROCESS_HEALTH.clear(channel, PAUSED_NO_GATEWAY);
}

fn alarm_kind(alarm: &WriterAlarm) -> Option<&'static str> {
    Some(match alarm {
        WriterAlarm::Blocked { .. } => "blocked",
        WriterAlarm::PausedNoGateway => PAUSED_NO_GATEWAY,
        WriterAlarm::SchemaBlocked { .. } => "schema_blocked",
        WriterAlarm::ResumeChromeSkipped { .. } => "resume_chrome_skipped",
        WriterAlarm::LedgerViolation { .. } => "ledger_violation",
        WriterAlarm::Halted { .. } | WriterAlarm::HaltedMissingSource { .. } => "halted",
        WriterAlarm::Released { .. } => "released",
        WriterAlarm::Abandoned { .. } => "abandoned",
        WriterAlarm::ContentTransform { .. } => "content_transform",
        WriterAlarm::Ambiguous { .. } => "ambiguous",
        WriterAlarm::Unresolved { .. } => "unresolved",
        WriterAlarm::SpoolFull => "spool_full",
        WriterAlarm::BindingGap { .. } => "binding_gap",
        WriterAlarm::BindingPending { .. } => BINDING_PENDING,
        WriterAlarm::BoundaryPending { .. } => "boundary_pending",
        WriterAlarm::SourceStillGrowing { .. } => "source_still_growing",
        WriterAlarm::TooManyReaders { .. } => "too_many_readers",
        WriterAlarm::ReaderRetentionStalled { .. } => "reader_retention_stalled",
        WriterAlarm::RetiredSourceGrew { .. } => "retired_source_grew",
        WriterAlarm::BindingLogUnavailable { .. } => "binding_log_unavailable",
        WriterAlarm::RotationStalled { .. } => "rotation_stalled",
        WriterAlarm::SelectionMissing => "selection_missing",
        WriterAlarm::BindingMissing => "binding_missing",
        WriterAlarm::WaitingTooLong { .. } => WAITING_TOO_LONG,
        WriterAlarm::NotFound { .. } => NOT_FOUND_FREQUENT,
        WriterAlarm::CleanupRetired { .. } => return None,
    })
}

pub fn user_alarm(kind: &str) -> bool {
    matches!(
        kind,
        "blocked"
            | PAUSED_NO_GATEWAY
            | "schema_blocked"
            | "ledger_violation"
            | "halted"
            | "unresolved"
            | "spool_full"
            | "binding_gap"
            | "binding_log_unavailable"
            | BINDING_PENDING
            | "boundary_pending"
            | "rotation_stalled"
            | WAITING_TOO_LONG
            | "missed_output"
    )
}

const AGY_POST: &str = "agy_delivery_unconfirmed_post";

#[derive(Debug, PartialEq, Eq)]
pub struct UnconfirmedPost {
    pub serial: u64,
    pub is_card: bool,
    pub ambiguous: bool,
    pub reason: &'static str,
}

const NOT_FOUND_FREQUENT: &str = "not_found_frequent";
const RESUME_PENDING: &str = "resume_pending";
const PAUSED_NO_GATEWAY: &str = "paused_no_gateway";
const WAITING_TOO_LONG: &str = "waiting_too_long";
const BINDING_PENDING: &str = "binding_pending";

#[derive(Clone)]
pub struct AlarmRouter {
    alert_channel: Option<u64>,
    notifier: Option<Arc<dyn AlarmNotifier>>,
    health: Arc<AlarmHealth>,
    execution_is_remote: fn(u64) -> bool,
    provider: Option<ProviderKind>,
    verified_input: Option<(u64, u64)>,
    retained_post_source: bool,
}

impl AlarmRouter {
    pub fn new(
        alert_channel: Option<u64>,
        notifier: Option<Arc<dyn AlarmNotifier>>,
        health: Arc<AlarmHealth>,
    ) -> Self {
        Self {
            alert_channel,
            notifier,
            health,
            execution_is_remote: |_| false,
            provider: None,
            verified_input: None,
            retained_post_source: false,
        }
    }

    pub fn with_execution_check(mut self, is_remote: fn(u64) -> bool) -> Self {
        self.execution_is_remote = is_remote;
        self
    }

    pub fn with_provider(mut self, provider: Option<ProviderKind>) -> Self {
        self.provider = provider.filter(ProviderKind::is_supported);
        self
    }

    pub fn with_verified_input(mut self, input: Option<(u64, u64)>) -> Self {
        self.verified_input = input;
        self
    }

    pub fn with_retained_post_source(mut self, retained: bool) -> Self {
        self.retained_post_source = retained;
        self
    }

    pub fn for_process(config: Option<&TuiOConfig>, pool: Option<PgPool>) -> Self {
        let notifier = pool.map(|pool| Arc::new(OutboxNotifier { pool }) as Arc<dyn AlarmNotifier>);
        let alert_channel = config.and_then(|config| config.alert_channel_id);
        Self::new(alert_channel, notifier, PROCESS_HEALTH.clone())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn raise_at_for_test(&self, channel: u64, alarm: &WriterAlarm, now: Instant) {
        self.raise_at(channel, alarm, now)
    }

    pub(crate) fn raise_at(&self, channel: u64, alarm: &WriterAlarm, now: Instant) {
        self.route(channel, alarm, now, None);
    }

    fn route(&self, channel: u64, alarm: &WriterAlarm, now: Instant, position: Option<(u64, u64)>) {
        let Some(kind) = alarm_kind(alarm) else {
            return;
        };
        let gateway_loss = matches!(alarm, WriterAlarm::PausedNoGateway);
        let local_notice = self.notifier.is_some()
            && self.alert_channel.is_none()
            && channel != 0
            && user_alarm(kind)
            && !matches!(
                alarm,
                WriterAlarm::HaltedMissingSource { .. }
                    | WriterAlarm::Unresolved {
                        stalls_output: false,
                        ..
                    }
            );
        let remote = (gateway_loss || local_notice) && (self.execution_is_remote)(channel);
        if remote && gateway_loss {
            return;
        }
        let reason = format!("tui_o:{kind}:{channel}");
        let activate = |id| Some(self.health.activate(&reason, id));
        let track = |id: String| {
            locked(&self.health.active).insert(reason.clone(), id.clone());
            Some(id)
        };
        let halt =
            |key: String| activate(position.map(|(serial, seq)| format!("{key}:{serial}:{seq}")));
        let incident = match alarm {
            WriterAlarm::ResumeChromeSkipped { .. } | WriterAlarm::BindingMissing => None,
            WriterAlarm::BindingPending { seq, committed_at } => {
                track(format!("binding:{seq}:{}", committed_at.to_rfc3339()))
            }
            WriterAlarm::BoundaryPending { source } => track(source_key(source)),
            WriterAlarm::NotFound { .. } => {
                let Some(id) = self.health.record_not_found(channel, now) else {
                    return;
                };
                Some(id)
            }
            WriterAlarm::WaitingTooLong { incident, .. } => activate(Some(incident.clone())),
            WriterAlarm::Blocked { serial, .. } => activate(Some(format!("blocked:{serial}"))),
            WriterAlarm::Halted { detail } => halt(blake3::hash(detail.as_bytes()).to_string()),
            WriterAlarm::HaltedMissingSource { source, .. } => halt(source_key(source)),
            _ => activate(None),
        };
        let incident = match alarm {
            WriterAlarm::RetiredSourceGrew {
                cleanup_history: Some(job),
                ..
            } => Some(format!("transition_cleanup:{job}")),
            _ => incident,
        };
        let warning = match (alarm, &incident) {
            (
                WriterAlarm::Halted { detail } | WriterAlarm::HaltedMissingSource { detail, .. },
                Some(id),
            ) => Some(format!("{id}:{}", blake3::hash(detail.as_bytes()))),
            _ => None,
        };
        if self
            .health
            .latch(&reason, warning.as_deref().or(incident.as_deref()))
        {
            let message = match alarm {
                WriterAlarm::BindingMissing => "[tui_o] no binding; writer not started",
                _ => "[tui_o] writer alarm",
            };
            tracing::warn!(
                channel,
                kind,
                ?alarm,
                alert_channel_is_failing = self.alert_channel == Some(channel),
                "{message}"
            );
        }
        let Some(notifier) = &self.notifier else {
            return;
        };
        let alert_channel = match self.alert_channel {
            Some(target) if target == channel => return,
            Some(target) => target,
            None if local_notice && !remote => channel,
            None => return,
        };
        let notification_key = match &incident {
            Some(id) => format!("{reason}:{id}"),
            None => reason,
        };
        let Some(attempt) = NotificationAttempt::begin(self.health.clone(), notification_key)
        else {
            return;
        };
        let text = if self.alert_channel.is_some() {
            let guidance = if matches!(alarm, WriterAlarm::ReaderRetentionStalled { .. }) {
                "; check retention sweep skips and cleanup evidence"
            } else {
                ""
            };
            format!("[tui_o] {kind} on channel {channel}: {alarm:?}{guidance}")
        } else {
            let made = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Seoul);
            format!(
                "{}부터 이 채널에 답이 올라가지 않고 있어요. 계속 멈춰 있으면 관리자에게 알려 주세요.",
                made.format("%H:%M")
            )
        };
        notifier.notify(
            alert_channel,
            AlarmNotification {
                channel,
                kind,
                incident,
                text,
            },
            attempt,
        );
    }
}

struct OutboxNotifier {
    pool: PgPool,
}

impl AlarmNotifier for OutboxNotifier {
    fn notify(&self, alert_channel: u64, alarm: AlarmNotification, attempt: NotificationAttempt) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                alert_channel,
                "[tui_o] no runtime to queue the alarm message"
            );
            return;
        };
        let pool = self.pool.clone();
        runtime.spawn(async move {
            let target = format!("channel:{alert_channel}");
            let reason_code = format!("{ALARM_REASON_CODE}.{}", alarm.kind);
            let session_key = match &alarm.incident {
                Some(incident) => format!("tui_o:{}:{incident}", alarm.channel),
                None => format!("tui_o:{}", alarm.channel),
            };
            enqueue_with_retry(alert_channel, attempt, || async {
                let message = crate::services::message_outbox::OutboxMessage {
                    target: &target,
                    content: &alarm.text,
                    bot: crate::domain::bot_role::UtilityBotRole::Notify.alias(),
                    source: ALARM_SOURCE,
                    reason_code: Some(&reason_code),
                    session_key: Some(&session_key),
                };
                if matches!(alarm.kind, AGY_POST | BINDING_PENDING | "boundary_pending" | "halted" | "missed_output") {
                    return crate::services::message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, message)
                        .await.map(|_| true).map_err(|error| error.to_string());
                }
                crate::services::message_outbox::enqueue_outbox_best_effort(Some(&pool), message)
                    .await.map_err(|error| error.to_string())
            })
            .await;
            if alarm.kind == "missed_output" {
                super::store::wake::wake(alarm.channel);
            }
        });
    }
}

async fn enqueue_with_retry<F, Fut, E>(
    alert_channel: u64,
    attempt: NotificationAttempt,
    mut enqueue: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<bool, E>>,
    E: std::fmt::Display,
{
    use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};
    let mut delay = Duration::from_secs(1);
    let mut used = 0;
    loop {
        match tokio::time::timeout(ENQUEUE_TIMEOUT, enqueue()).await {
            Ok(Ok(true)) => {
                attempt.commit();
                return;
            }
            Ok(Ok(false)) => {
                attempt.existing();
                return;
            }
            Ok(Err(error)) => {
                tracing::warn!(alert_channel, %error, "[tui_o] alarm enqueue failed");
            }
            Err(_) => tracing::warn!(alert_channel, "[tui_o] alarm enqueue timed out"),
        }
        used += 1;
        let disposition = resolve(
            Failure::Transient(RetryBudget::Attempts {
                used,
                cap: ENQUEUE_ATTEMPT_CAP,
            }),
            |alarm| {
                tracing::error!(
                    alert_channel, reason = %attempt.reason, used, ?alarm,
                    "[tui_o] alarm outbox retry cap reached; local alarm retained"
                )
            },
        );
        if disposition == Disposition::Halt {
            attempt.exhausted();
            return;
        }
        attempt.state(NotificationState::RetryWaiting);
        tokio::time::sleep(delay).await;
        attempt.state(NotificationState::Pending);
        delay = (delay * 2).min(RETRY_BACKOFF_MAX);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::services::tui_o::shadow::SourceId;
    use crate::services::tui_o::store::agy_delivery::TurnKey;

    const ALERT: u64 = 900;
    const FAILING: u64 = 42;

    pub(super) fn blocked(serial: u64) -> WriterAlarm {
        WriterAlarm::Blocked {
            serial,
            status: 403,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn alarm_enqueue_exhaustion_preserves_health_and_does_not_claim_delivery() {
        let health = Arc::new(AlarmHealth::default());
        let reason = format!("tui_o:halted:{FAILING}");
        health.activate(&reason, None);
        let attempt = NotificationAttempt::begin(health.clone(), reason.clone()).unwrap();
        let mut used = 0;
        enqueue_with_retry(ALERT, attempt, || {
            used += 1;
            std::future::ready(Err("notification outbox is unavailable"))
        })
        .await;
        assert_eq!(used, ENQUEUE_ATTEMPT_CAP);
        assert_eq!(health.current_at(Instant::now()), [reason.as_str()]);
        assert_eq!(
            locked(&health.notifications).get(&reason),
            Some(&NotificationState::Exhausted)
        );
        assert!(NotificationAttempt::begin(health.clone(), reason.clone()).is_none());
        assert!(NotificationAttempt::begin(health, format!("{reason}:new")).is_some());
    }

    #[derive(Default)]
    pub(in crate::services::tui_o) struct Recorder(Mutex<Vec<(u64, String)>>);

    impl AlarmNotifier for Recorder {
        fn notify(
            &self,
            alert_channel: u64,
            alarm: AlarmNotification,
            attempt: NotificationAttempt,
        ) {
            locked(&self.0).push((alert_channel, alarm.text));
            attempt.commit();
        }
    }

    pub(in crate::services::tui_o) fn router(
        alert_channel: Option<u64>,
    ) -> (AlarmRouter, Arc<Recorder>, Arc<AlarmHealth>) {
        let recorder = Arc::new(Recorder::default());
        let health = Arc::new(AlarmHealth::default());
        let notifier = recorder.clone() as Arc<dyn AlarmNotifier>;
        let router = AlarmRouter::new(alert_channel, Some(notifier), health.clone());
        (router, recorder, health)
    }

    pub(in crate::services::tui_o) fn sent(recorder: &Recorder) -> Vec<(u64, String)> {
        recorder.0.lock().unwrap().clone()
    }

    #[test]
    fn a_new_gateway_loss_warns_once_even_without_a_notification_sink() {
        let router = AlarmRouter::new(None, None, Arc::default());
        let warnings = crate::logging::tests::capture_logs_with_default_filter(|| {
            for _ in 0..2 {
                router.raise(FAILING, WriterAlarm::PausedNoGateway);
                router.raise(FAILING, WriterAlarm::PausedNoGateway);
                router.clear_alarm(FAILING, PAUSED_NO_GATEWAY);
            }
        });
        assert_eq!(
            warnings.lines().filter(|l| l.contains("WARN")).count(),
            2,
            "{warnings}"
        );
    }

    #[test]
    fn output_stalls_without_an_operator_channel_send_one_local_notice_per_incident() {
        let (alarms, recorder, _) = router(None);
        let blocked = || WriterAlarm::SchemaBlocked {
            reason: "private writer diagnostic\nsecond line".into(),
        };
        for channel in [FAILING, FAILING + 1, FAILING, 0] {
            alarms.raise(channel, blocked());
        }
        alarms.raise(FAILING, WriterAlarm::ResumeChromeSkipped { at: 7 });
        let ledger = || WriterAlarm::LedgerViolation {
            detail: "private ledger detail".into(),
        };
        alarms.raise(FAILING, ledger());
        let notices = sent(&recorder);
        let channels: Vec<_> = notices.iter().map(|(channel, _)| *channel).collect();
        assert_eq!(channels, [FAILING, FAILING + 1, FAILING]);
        assert!(notices.iter().all(|(_, text)| !text.contains("private")));
        let unresolved = |stalls_output| WriterAlarm::Unresolved {
            serial: 1,
            reason: "unconfirmed".into(),
            stalls_output,
        };
        alarms.raise(FAILING, unresolved(false));
        assert_eq!(sent(&recorder), notices);
        alarms.raise(FAILING, unresolved(true));
        assert_eq!(sent(&recorder).len(), notices.len() + 1);

        let (operator, recorder, _) = router(Some(ALERT));
        operator.raise(ALERT, ledger());
        operator.raise(FAILING, ledger());
        assert!(
            matches!(sent(&recorder).as_slice(), [(ALERT, text)] if text.contains("private ledger detail"))
        );
    }

    fn source() -> SourceId {
        SourceId {
            session_id: "private".into(),
            path: "private.jsonl".into(),
            dev: 1,
            ino: 2,
        }
    }

    #[test]
    fn a_pending_boundary_without_an_operator_channel_sends_a_local_notice() {
        let (alarms, recorder, _) = router(None);
        alarms.raise(FAILING, WriterAlarm::BoundaryPending { source: source() });
        assert!(
            matches!(sent(&recorder).as_slice(), [(FAILING, text)] if text.contains("올라가지 않") && !text.contains("private"))
        );
    }

    #[test]
    fn a_self_healed_missing_source_neither_notifies_nor_spends_the_halt_slot() {
        let (alarms, recorder, health) = router(None);
        alarms.raise(
            FAILING,
            WriterAlarm::HaltedMissingSource {
                source: source(),
                detail: "missing".into(),
            },
        );
        alarms.halt_cleared(FAILING);
        assert!(sent(&recorder).is_empty());
        assert!(locked(&health.notifications).is_empty());
        alarms.raise(
            FAILING,
            WriterAlarm::Halted {
                detail: "writer recovery exhausted".into(),
            },
        );
        assert!(matches!(sent(&recorder).as_slice(), [(FAILING, _)]));
    }

    #[derive(Default)]
    struct Sending(Mutex<Vec<NotificationAttempt>>);

    impl AlarmNotifier for Sending {
        fn notify(&self, _: u64, _: AlarmNotification, attempt: NotificationAttempt) {
            locked(&self.0).push(attempt);
        }
    }

    #[test]
    fn halt_warnings_follow_escalation_and_recovery_at_the_same_position() {
        let (alarms, recorder, _) = router(Some(ALERT));
        let missing = || WriterAlarm::HaltedMissingSource {
            source: source(),
            detail: "missing".into(),
        };
        let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
            for _ in 0..2 {
                alarms.raise_halt(FAILING, missing(), (1, 1));
            }
            for detail in [
                "missing-source evidence wait cap reached",
                "writer recovery exhausted",
            ] {
                for _ in 0..2 {
                    alarms.raise(
                        FAILING,
                        WriterAlarm::Halted {
                            detail: detail.into(),
                        },
                    );
                }
            }
            alarms.halt_cleared(FAILING);
            alarms.raise_halt(FAILING, missing(), (1, 1));
        });
        assert_eq!(logs.matches("HaltedMissingSource").count(), 2, "{logs}");
        assert_eq!(
            logs.matches("missing-source evidence wait cap reached")
                .count(),
            1,
            "{logs}"
        );
        assert_eq!(
            logs.matches("writer recovery exhausted").count(),
            1,
            "{logs}"
        );
        assert_eq!(sent(&recorder).len(), 1);
    }

    #[test]
    fn a_recovered_halt_leaves_the_next_isolation_its_own_notice() {
        let sending = Arc::new(Sending::default());
        let notifier = sending.clone() as Arc<dyn AlarmNotifier>;
        let alarms = AlarmRouter::new(None, Some(notifier), Arc::default());
        let unfinished = || locked(&sending.0).len();
        let missing = || WriterAlarm::HaltedMissingSource {
            source: source(),
            detail: "missing".into(),
        };
        let isolated = || WriterAlarm::Halted {
            detail: "writer recovery exhausted".into(),
        };
        alarms.raise(FAILING, missing());
        alarms.halt_cleared(FAILING);
        alarms.raise(
            FAILING,
            WriterAlarm::Halted {
                detail: "spool append".into(),
            },
        );
        assert_eq!(unfinished(), 1);
        alarms.halt_cleared(FAILING);
        alarms.raise(FAILING, missing());
        assert_eq!(unfinished(), 1, "a missing source may still heal itself");
        alarms.raise(FAILING, isolated());
        assert_eq!(unfinished(), 2, "the isolation needs its own notice");
        let earlier = locked(&sending.0).remove(0);
        drop(earlier);
        alarms.raise(FAILING, isolated());
        assert_eq!(unfinished(), 1, "one incident is announced once");
    }

    #[test]
    fn agy_post_alarm_is_incident_scoped_with_or_without_an_operator_channel() {
        let (router, recorder, health) = router(Some(ALERT));
        let key = TurnKey {
            destination: std::num::NonZeroU64::new(FAILING).unwrap(),
            id: std::num::NonZeroU64::new(100_000_000_000_700).unwrap(),
            nonce: uuid::Uuid::new_v4(),
        };
        let router = router
            .with_provider(Some(ProviderKind::Claude))
            .with_verified_input(Some((FAILING, key.id.get())))
            .with_retained_post_source(true);
        let incident = format!("agy:discord:{FAILING}:{}:0", key.id);
        let mut post = UnconfirmedPost {
            serial: 0,
            is_card: false,
            ambiguous: false,
            reason: "post_acknowledgment_missing",
        };
        router.agy_post(key, &post);
        post.ambiguous = true;
        post.reason = "multiple_matching_messages";
        router.agy_post(key, &post);
        let events = crate::services::observability::events::recent(512);
        assert_eq!(
            events
                .iter()
                .filter(|e| e.payload["correlation_id"] == incident
                    && e.payload["quality_event_type"] == AGY_POST)
                .count(),
            1
        );
        let waiting = format!("tui_o:{AGY_POST}:{FAILING}");
        assert_eq!(health.current_at(Instant::now()), [waiting.clone()]);
        let notices = sent(&recorder);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, ALERT);
        let unconfirmed =
            "게시 여부를 확인하지 못했어요. 확인될 때까지 자동으로 다시 올리지 않아요.";
        let retained = "게시하려던 원문은 서버에 남아 있어요.";
        assert_eq!(
            notices[0].1,
            format!(
                "<#{FAILING}> Claude (사용자 글 번호 {}) 답변 본문·마무리 {unconfirmed} {retained}",
                key.id
            )
        );
        assert!(!notices[0].1.contains(&incident));
        assert!(!notices[0].1.contains(post.reason));
        let successor = TurnKey {
            id: std::num::NonZeroU64::new(701).unwrap(),
            nonce: uuid::Uuid::new_v4(),
            ..key
        };
        let no_alert = AlarmRouter::new(None, Some(recorder.clone()), health.clone());
        post.serial = 1 << 62;
        post.is_card = true;
        no_alert.agy_post(successor, &post);
        router.clear_agy_post(key, None);
        assert_eq!(health.current_at(Instant::now()), [waiting]);
        assert_eq!(sent(&recorder).len(), 1);
        let same_alert = AlarmRouter::new(Some(FAILING), Some(recorder.clone()), health.clone());
        post.serial += 1;
        same_alert.agy_post(successor, &post);
        assert_eq!(sent(&recorder).len(), 1);
        router.clear_agy_post(successor, Some(post.serial - 1));
        assert_eq!(health.current_at(Instant::now()).len(), 1);
        router.clear_agy_post(successor, Some(post.serial));
        assert!(health.current_at(Instant::now()).is_empty());

        let autonomous = TurnKey::autonomous(key.destination, uuid::Uuid::new_v4(), 42);
        post.is_card = true;
        let real = key.id.get();
        let next = |id| TurnKey {
            id: std::num::NonZeroU64::new(id).unwrap(),
            nonce: uuid::Uuid::new_v4(),
            ..key
        };
        for (key, proof) in [
            (next(real + 1), None),
            (next(real + 2), Some((FAILING + 1, real + 2))),
            (next(real + 3), Some((FAILING, real + 4))),
            (autonomous, Some((FAILING, autonomous.id.get()))),
        ] {
            let before = sent(&recorder).len();
            let recovered = proof.is_none();
            let provider = recovered.then_some(ProviderKind::Codex);
            router
                .clone()
                .with_provider(provider)
                .with_verified_input(proof)
                .with_retained_post_source(recovered)
                .agy_post(key, &post);
            let notices = sent(&recorder);
            assert_eq!(notices.len(), before + 1);
            let notice = &notices[before].1;
            let (name, preserved) = if recovered {
                ("Codex", retained)
            } else {
                (
                    "AI 확인 불가",
                    "서버에 원문이 남아 있는지 확인하지 못했어요.",
                )
            };
            assert_eq!(
                notice,
                &format!(
                    "<#{FAILING}> {name} 도구 카드 표시·생각 줄 표시 {unconfirmed} {preserved}"
                )
            );
            assert!(!notice.contains(&key.id.to_string()));
            router.clear_agy_post(key, None);
        }
        assert!(health.current_at(Instant::now()).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn retained_reader_pressure_has_a_grace_boundary_reset_and_one_operator_notice() {
        use super::super::writer::RetainedReaderReason::*;

        let (router, recorder, health) = router(Some(ALERT));
        let reason = format!("tui_o:reader_retention_stalled:{FAILING}");
        let old = [
            ("a".into(), AgeEligible),
            ("b".into(), AgeUnverified),
            ("c".into(), AgeUnknown),
        ];
        router.reconcile_retained_readers(FAILING, 3, &old);
        tokio::time::advance(Duration::from_secs(7199)).await;
        router.reconcile_retained_readers(FAILING, 3, &old);
        assert!(!health.current_at(Instant::now()).contains(&reason));
        assert!(sent(&recorder).is_empty());
        tokio::time::advance(Duration::from_secs(1)).await;
        router.reconcile_retained_readers(FAILING, 3, &old);
        router.reconcile_reader_count(FAILING, 1);
        assert!(health.current_at(Instant::now()).contains(&reason));
        let notices = sent(&recorder);
        assert_eq!(notices.len(), 1);
        for source in [
            r#"("a", AgeEligible)"#,
            r#"("b", AgeUnverified)"#,
            r#"("c", AgeUnknown)"#,
        ] {
            assert!(notices[0].1.contains(source));
        }
        assert!(
            notices[0]
                .1
                .contains("check retention sweep skips and cleanup evidence")
        );
        router.reconcile_retained_readers(FAILING, 2, &old[1..]);
        assert!(health.current_at(Instant::now()).contains(&reason));
        assert_eq!(sent(&recorder), notices);
        router.reconcile_retained_readers(FAILING, 2, &[]);
        router.reconcile_retained_readers(FAILING, 3, &old[1..]);
        tokio::time::advance(Duration::from_secs(7199)).await;
        router.reconcile_retained_readers(FAILING, 3, &old[1..]);
        assert!(!health.current_at(Instant::now()).contains(&reason));
        let mut many = [
            old[0].clone(),
            old[1].clone(),
            old[2].clone(),
            ("d".into(), AgeScanPending),
        ];
        router.reconcile_retained_readers(FAILING, 5, &many);
        assert!(!health.current_at(Instant::now()).contains(&reason));
        many[3].1 = AgeUnverified;
        router.reconcile_retained_readers(FAILING, 5, &many);
        assert!(health.current_at(Instant::now()).contains(&reason));
        assert_eq!(sent(&recorder).len(), 2);
        router.reconcile_retained_readers(FAILING, 3, &[]);
        assert!(!health.current_at(Instant::now()).contains(&reason));
    }
    #[tokio::test(start_paused = true)]
    async fn retained_reader_age_follows_the_source_instead_of_a_constant_count() {
        use super::super::writer::RetainedReaderReason::{AgeEligible, AgeScanPending, AgeUnknown};

        let (router, _, health) = router(Some(ALERT));
        let reason = format!("tui_o:reader_retention_stalled:{FAILING}");
        router.reconcile_retained_readers(
            FAILING,
            3,
            &[("a".into(), AgeEligible), ("b".into(), AgeEligible)],
        );
        tokio::time::advance(Duration::from_secs(7199)).await;
        let rotated = [("c".into(), AgeScanPending), ("d".into(), AgeEligible)];
        router.reconcile_retained_readers(FAILING, 3, &rotated);
        tokio::time::advance(Duration::from_secs(1)).await;
        router.reconcile_retained_readers(FAILING, 3, &rotated);
        assert!(!health.current_at(Instant::now()).contains(&reason));
        tokio::time::advance(Duration::from_secs(7199)).await;
        router.reconcile_retained_readers(
            FAILING,
            3,
            &[("c".into(), AgeUnknown), ("e".into(), AgeEligible)],
        );
        assert!(
            health.current_at(Instant::now()).contains(&reason),
            "c remained stuck while d retired"
        );
    }

    #[test]
    fn skipped_resume_chrome_is_reported_without_degrading_a_running_channel() {
        let (router, recorder, health) = router(Some(ALERT));
        let now = Instant::now();
        router.raise_at(FAILING, &WriterAlarm::ResumeChromeSkipped { at: 42 }, now);
        router.raise_at(FAILING, &WriterAlarm::ResumeChromeSkipped { at: 99 }, now);
        assert!(health.current_at(now).is_empty());
        let sent = sent(&recorder);
        assert!(
            matches!(sent.as_slice(), [(ALERT, text)] if text.contains("resume_chrome_skipped on channel 42"))
        );
    }

    #[test]
    fn a_released_channel_has_its_own_reason_apart_from_halted() {
        let (router, recorder, health) = router(Some(ALERT));
        let released = WriterAlarm::Released {
            detail: "adoption held: no source is bound".into(),
        };
        router.raise_at(FAILING, &released, Instant::now());
        router.raise_at(FAILING, &released, Instant::now());
        assert_eq!(health.current_at(Instant::now()), ["tui_o:released:42"]);
        let sent = sent(&recorder);
        assert!(
            matches!(sent.as_slice(), [(ALERT, text)] if text.contains("released on channel 42")),
            "{sent:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn next_confirmed_post_clears_unresolved_but_keeps_history() {
        use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
        use crate::services::tui_o::writer::test_support::{CHANNEL, Harness, Reply, piece};
        use std::sync::atomic::Ordering;

        let (router, _, health) = router(None);
        let harness = Harness::new();
        harness.gate.acquired();
        let mut writer = ChannelWriter::new(
            harness.channel(),
            harness.gate.clone(),
            harness.port.clone(),
            harness.lease.clone(),
            Arc::new(router),
        );
        harness
            .port
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Unsent);
        harness.port.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(writer.deliver(&piece("m1", "first")).await, Step::Done);
        let reason = [format!("tui_o:unresolved:{CHANNEL}")];
        assert_eq!(health.current_at(Instant::now()), reason);

        harness.port.unreadable.store(false, Ordering::SeqCst);
        assert_eq!(writer.deliver(&piece("m2", "second")).await, Step::Done);
        assert!(health.current_at(Instant::now()).is_empty());
        assert_eq!(health.history(), reason);
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_pause_ends_on_gateway_return_while_blocked_and_history_stay() {
        use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
        use crate::services::tui_o::writer::test_support::{CHANNEL, Harness, piece};

        let harness = Harness::new();
        let (router, recorder, health) = router(Some(ALERT));
        let mut writer = ChannelWriter::new(
            harness.channel(),
            harness.gate.clone(),
            harness.port.clone(),
            harness.lease.clone(),
            router.clone(),
        );
        let pause = format!("tui_o:{PAUSED_NO_GATEWAY}:{CHANNEL}");
        let block = format!("tui_o:blocked:{CHANNEL}");
        let first = piece("m1", "first");
        harness.gate.acquired();
        harness.gate.lost();
        assert_eq!(writer.deliver(&first).await, Step::NoGateway);
        assert_eq!(health.current_at(Instant::now()), [pause.clone()]);
        router.raise(CHANNEL, blocked(1));
        harness.gate.acquired();
        assert_eq!(writer.deliver(&first).await, Step::Done);
        assert_eq!(health.current_at(Instant::now()), [block.clone()]);
        assert_eq!(health.history(), [block.clone(), pause.clone()]);

        harness.gate.lost();
        let second = piece("m2", "second");
        assert_eq!(writer.deliver(&second).await, Step::NoGateway);
        assert_eq!(health.current_at(Instant::now()), [block, pause]);
        assert_eq!(writer.deliver(&second).await, Step::NoGateway);
        let notices = sent(&recorder);
        assert_eq!(
            notices
                .iter()
                .filter(|(_, text)| text.contains(PAUSED_NO_GATEWAY))
                .count(),
            2,
            "each gateway loss sends one notice"
        );
        assert_eq!(notices.len(), 3);
        harness.gate.acquired();
        assert_eq!(writer.deliver(&second).await, Step::Done);
        assert_eq!(harness.port.posts(), ["first", "second"]);
    }

    #[test]
    fn not_found_frequency_clears_when_its_window_passes_without_new_events() {
        let (router, recorder, health) = router(Some(ALERT));
        let start = Instant::now();
        let not_found = WriterAlarm::NotFound { serial: 1 };
        for offset in 0..3 {
            router.raise_at(FAILING, &not_found, start + Duration::from_secs(offset));
        }
        let frequent = ["tui_o:not_found_frequent:42"];
        assert_eq!(health.current_at(start + Duration::from_secs(2)), frequent);
        let last_moment = start + NOT_FOUND_WINDOW - Duration::from_secs(1);
        assert_eq!(health.current_at(last_moment), frequent);
        assert!(health.current_at(start + NOT_FOUND_WINDOW).is_empty());
        assert_eq!(health.history(), frequent);

        let again = start + NOT_FOUND_WINDOW * 2;
        for offset in 0..3 {
            router.raise_at(FAILING, &not_found, again + Duration::from_secs(offset));
        }
        assert_eq!(health.current_at(again + Duration::from_secs(2)), frequent);
        router.raise_at(FAILING, &not_found, again + Duration::from_secs(3));
        assert_eq!(sent(&recorder).len(), 2);
    }

    #[test]
    fn a_pending_resume_shows_until_settled_and_a_cleared_halt_leaves_every_other_reason() {
        let (router, recorder, health) = router(Some(ALERT));
        let router = Arc::new(router);
        let halted = || WriterAlarm::Halted {
            detail: "spool append".into(),
        };
        router.raise(FAILING, halted());
        router.raise(FAILING + 1, halted());
        router.raise(FAILING, WriterAlarm::SpoolFull);
        let messages = sent(&recorder);
        router.resume_pending(FAILING, true);
        let reasons = |names: &[&str]| {
            names
                .iter()
                .map(|name| format!("tui_o:{name}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            health.current_at(Instant::now()),
            reasons(&[
                "halted:42",
                "halted:43",
                "resume_pending:42",
                "spool_full:42"
            ])
        );
        router.halt_cleared(FAILING);
        router.resume_pending(FAILING, false);
        assert_eq!(
            health.current_at(Instant::now()),
            reasons(&["halted:43", "spool_full:42"])
        );
        assert_eq!(sent(&recorder), messages, "resume reports send nothing");
    }
}

#[cfg(test)]
mod postgres_tests {
    use super::tests::blocked;
    use super::*;
    use crate::services::tui_o::store::agy_delivery::TurnKey;

    async fn row_count(pool: &PgPool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox WHERE source = $1")
            .bind(ALARM_SOURCE)
            .fetch_one(pool)
            .await
            .expect("count actual alarm outbox rows")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn transferred_writer_does_not_announce_a_stall_but_the_new_owner_can_pg() {
        use crate::domain::host_observation::HostKind;
        use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
        use crate::services::cluster::intake_router_hook::owner_record::{
            TransferOutcome, transfer_owner_in_tx,
        };
        use crate::services::session_host::{
            terminal_choice::restored,
            thread_host::{Mode, note_live},
        };
        use crate::services::tui_o::{
            channel_policy, cutover,
            ownership::execution,
            shadow::ShadowProvider,
            writer::{
                deliver::{ChannelWriter, Step},
                host::{self, HostParts, test_io::TestHost},
                test_support::{CHANNEL, Harness, piece},
            },
        };

        if !cutover::test_override::isolated_binding_case(concat!(
            module_path!(),
            "::transferred_writer_does_not_announce_a_stall_but_the_new_owner_can_pg"
        )) {
            return;
        }
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _channels = cutover::test_override::force_channels(&[(CHANNEL, CodexTui)]);
        let boot = cutover::boot_snapshot().unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        execution::tests::admission(&pool, "codex", CHANNEL, "old").await;
        let h = Harness::new();
        let (router, recorder, _) = super::tests::router(None);
        let router = router.with_execution_check(channel_policy::execution_is_remote);
        let writer = |permit: &execution::OwnerPermit| {
            ChannelWriter::new(
                h.channel(),
                permit.gate(),
                h.port.clone(),
                h.lease.clone(),
                router.clone(),
            )
        };
        let read = |local| execution::read(&pool, "codex", CHANNEL, local);
        let old = read("old").await.unwrap().unwrap();
        boot.install_execution(CHANNEL, Some(Ok(old.clone())));
        let mut prior = writer(&old);
        let mut tx = pool.begin().await.unwrap();
        let moved = transfer_owner_in_tx(&mut tx, &old.identity, "old", old.generation, "new")
            .await
            .unwrap();
        assert!(matches!(moved, TransferOutcome::Transferred { .. }));
        tx.commit().await.unwrap();
        let remote = execution::read_observation(&pool, "codex", CHANNEL, "old")
            .await
            .unwrap_err();
        boot.suspend_execution_observation("codex", CHANNEL, remote);
        let reply = piece("m1", "reply");
        assert_eq!(prior.deliver(&reply).await, Step::NoGateway);
        let stale = super::tests::sent(&recorder);
        drop(prior);

        let new = read("new").await.unwrap().unwrap();
        boot.install_execution(CHANNEL, Some(Ok(new.clone())));
        let io = TestHost::new([]);
        *io.permit.lock().unwrap() = Some(new.clone());
        let start = |dir_fsync_flushes| {
            host::start_managed(
                ShadowProvider::Codex,
                false,
                cutover::boot_ownership_with(dir_fsync_flushes),
                || HostParts {
                    io: io.clone(),
                    gate: new.gate(),
                    runtime_root: None,
                    readiness: Arc::default(),
                },
            )
        };
        note_live(CHANNEL, Some((HostKind::HerdrCore, Mode::Stream)));
        let _ = start(false);
        restored(Err("mode read failed".into())).unwrap_err();
        let _ = start(false);
        restored(Ok(())).unwrap();
        let after_move = io.alarms.0.lock().unwrap().clone();
        let _ = start(true);
        note_live(CHANNEL, None);
        let mut current = writer(&new);
        let failure = execution::ReadError::temporary("read failed");
        boot.suspend_execution_observation("codex", CHANNEL, failure);
        for _ in 0..2 {
            assert_eq!(current.deliver(&reply).await, Step::NoGateway);
        }
        pool.close().await;
        db.drop().await;
        assert!(h.port.posts().is_empty());
        assert!(stale.is_empty(), "{stale:?}");
        assert!(after_move.is_empty(), "{after_move:?}");
        assert!(matches!(
            io.alarms.0.lock().unwrap().as_slice(),
            [(CHANNEL, WriterAlarm::Halted { .. })]
        ));
        assert!(matches!(
            super::tests::sent(&recorder).as_slice(),
            [(CHANNEL, _)]
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_pending_restarts_then_delivers_once_and_announces_the_next_source_pg() {
        use crate::services::tui_o::shadow::ShadowProvider::Claude;
        use crate::services::tui_o::writer::{
            binding::{BindingCause, BindingTarget},
            deliver::{ChannelWriter, Step},
            pieces::UnitDeriver,
            rotation::Sources,
            test_support::{
                CHANNEL, bound, row,
                transition::{started, transcript},
            },
        };
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_live_boundary",
            "live boundary restart",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let (h, path, first, bindings) = started(b"");
        let (_, second) = transcript(&path, "second.jsonl", "second", &row("body", "held reply"));
        let (_, third) = transcript(&path, "third.jsonl", "third", b"");
        let bind = |seq, old, new, cause| {
            bindings.commit(bound(
                seq,
                Some(old),
                BindingTarget::Source(new),
                cause,
                None,
            ))
        };
        let wait = |seq| {
            let target = BindingTarget::Pending {
                payload_session_id: format!("session-{seq}"),
                payload_transcript_path: path.with_file_name(format!("{seq}.jsonl")),
            };
            let mut event = bound(seq, Some(&first), target, BindingCause::Unknown, None);
            event.committed_at -= chrono::TimeDelta::seconds(61);
            bindings.commit(event);
        };
        wait(2);
        let mut rows = Vec::new();
        let mut waits = Vec::new();
        for boot in 0..4 {
            let health = Arc::new(AlarmHealth::default());
            let mut writer = ChannelWriter::new(
                h.channel(),
                h.gate.clone(),
                h.port.clone(),
                h.lease.clone(),
                pg_router(&pool, health.clone()),
            );
            let mut sources = Sources::new(CHANNEL, Claude, bindings.clone());
            let mut deriver = UnitDeriver::new(CHANNEL, Claude);
            let mut owed = VecDeque::new();
            sources
                .resume(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            sources.follow(&mut writer).unwrap();
            if boot < 2 {
                let pending = format!("tui_o:binding_pending:{CHANNEL}");
                sources.follow(&mut writer).unwrap();
                assert_eq!(health.current_at(Instant::now()), [pending.clone()]);
                settled(&health).await;
                waits.push(row_count(&pool).await);
                if boot == 0 {
                    continue;
                }
                wait(3);
                sources.follow(&mut writer).unwrap();
                settled(&health).await;
                waits.push(row_count(&pool).await);
                bind(4, &first, second.clone(), BindingCause::Unknown);
                sources.follow(&mut writer).unwrap();
                assert!(!health.current_at(Instant::now()).contains(&pending));
            }
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            assert!(owed.is_empty());
            settled(&health).await;
            rows.push(row_count(&pool).await);
            if boot == 2 {
                bind(5, &second, second.clone(), BindingCause::Startup);
                sources.follow(&mut writer).unwrap();
                sources
                    .capture(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
                for work in owed {
                    assert_eq!(writer.deliver(&work).await, Step::Done);
                }
                assert_eq!(h.port.posts(), ["held reply"]);
                bind(6, &second, third.clone(), BindingCause::Unknown);
                sources.follow(&mut writer).unwrap();
                settled(&health).await;
                rows.push(row_count(&pool).await);
            }
        }
        pool.close().await;
        db.drop().await;
        assert_eq!(h.port.posts(), ["held reply"]);
        assert_eq!(waits, [1, 1, 2]);
        assert_eq!(rows, [3, 3, 4, 4]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovered_writer_announces_recurring_halts_across_restarts_pg() {
        use crate::services::tui_o::writer::{
            deliver::{ChannelWriter, Step},
            test_support::{piece, transition::started},
        };
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_halt_recur",
            "same halt after recovery and restart",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let (h, _, source, _) = started(b"");
        let mut rows = Vec::new();
        let detail = "spool append".to_owned();
        for (reply, alarm) in [
            ("first", WriterAlarm::Halted { detail }),
            (
                "second",
                WriterAlarm::HaltedMissingSource {
                    source,
                    detail: "missing".into(),
                },
            ),
        ] {
            for boot in 0..3 {
                let health = Arc::new(AlarmHealth::default());
                let mut writer = ChannelWriter::new(
                    h.channel(),
                    h.gate.clone(),
                    h.port.clone(),
                    h.lease.clone(),
                    pg_router(&pool, health.clone()),
                );
                if boot == 1 {
                    writer.halt_cleared();
                    assert_eq!(writer.deliver(&piece(reply, reply)).await, Step::Done);
                }
                writer.stop(alarm.clone());
                settled(&health).await;
                rows.push(row_count(&pool).await);
            }
        }
        pool.close().await;
        db.drop().await;
        assert_eq!(h.port.posts(), ["first", "second"]);
        assert_eq!(rows, [1, 2, 2, 3, 4, 4]);
    }

    #[tokio::test]
    async fn replayed_halt_and_new_isolation_have_separate_notices_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_halt_replay",
            "restart and recovery of writer isolation",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let halt = || WriterAlarm::Halted {
            detail: "spool append".into(),
        };
        let mut rows = Vec::new();
        for boot in 0..2 {
            let health = Arc::new(AlarmHealth::default());
            let router = pg_router(&pool, health.clone());
            router.raise_halt(42, halt(), (1, 1));
            settled(&health).await;
            rows.push(row_count(&pool).await);
            if boot == 1 {
                router.halt_cleared(42);
                router.raise_halt(42, halt(), (1, 2));
                settled(&health).await;
                rows.push(row_count(&pool).await);
            }
        }
        let mut without_store = Vec::new();
        for _ in 0..2 {
            let health = Arc::new(AlarmHealth::default());
            pg_router(&pool, health.clone()).raise(42, halt());
            settled(&health).await;
            without_store.push(row_count(&pool).await);
        }
        pool.close().await;
        db.drop().await;
        assert_eq!(rows, [1, 1, 2]);
        assert_eq!(without_store, [3, 4]);
    }

    #[tokio::test]
    async fn uncleared_block_does_not_repeat_after_restart_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_blocked_replay",
            "uncleared writer rejection",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let mut rows = Vec::new();
        for serial in [1, 1, 2] {
            let health = Arc::new(AlarmHealth::default());
            pg_router(&pool, health.clone()).raise(42, blocked(serial));
            settled(&health).await;
            rows.push(row_count(&pool).await);
        }
        pool.close().await;
        db.drop().await;
        assert_eq!(rows, [1, 1, 2]);
    }

    #[tokio::test]
    async fn distinct_channels_and_kinds_enqueue_once_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_o_alarm_identity",
            "O alarm outbox identity",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let health = Arc::new(AlarmHealth::default());
        let router = Arc::new(AlarmRouter::new(
            Some(900),
            Some(Arc::new(OutboxNotifier { pool: pool.clone() })),
            health.clone(),
        ));
        let mut tasks = Vec::new();
        for (channel, alarm) in [
            (42, blocked(1)),
            (7, blocked(1)),
            (
                42,
                WriterAlarm::Halted {
                    detail: "io".into(),
                },
            ),
            (42, blocked(1)),
        ] {
            let router = router.clone();
            tasks.push(tokio::spawn(async move { router.raise(channel, alarm) }));
        }
        for task in tasks {
            task.await.expect("concurrent alarm producer");
        }
        settled(&health).await;
        let destinations: Vec<(String, String)> =
            sqlx::query_as("SELECT target, bot FROM message_outbox WHERE source = $1")
                .bind(ALARM_SOURCE)
                .fetch_all(&pool)
                .await
                .expect("read actual alarm destinations");
        assert!(
            destinations
                .iter()
                .all(|(target, bot)| target == "channel:900" && bot == "notify")
        );
        let actual = row_count(&pool).await;
        pool.close().await;
        db.drop().await;
        assert_eq!(
            actual, 3,
            "different channel/kind identities each need a PG row"
        );
        assert_eq!(health.history().len(), 3);
    }

    async fn settled(health: &AlarmHealth) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if !locked(&health.notifications).values().any(|state| {
                matches!(
                    state,
                    NotificationState::Pending | NotificationState::RetryWaiting
                )
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "actual outbox enqueue attempt finished"
            );
            tokio::task::yield_now().await;
        }
    }

    fn pg_router(pool: &PgPool, health: Arc<AlarmHealth>) -> Arc<AlarmRouter> {
        Arc::new(AlarmRouter::new(
            Some(900),
            Some(Arc::new(OutboxNotifier { pool: pool.clone() })),
            health,
        ))
    }

    #[tokio::test]
    async fn agy_post_notification_does_not_repeat_after_a_router_restart_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_agy_post_alarm",
            "agy POST alarm incident identity",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let key = TurnKey {
            destination: std::num::NonZeroU64::new(7).unwrap(),
            id: std::num::NonZeroU64::new(701).unwrap(),
            nonce: uuid::Uuid::new_v4(),
        };
        for ambiguous in [false, true] {
            let health = Arc::new(AlarmHealth::default());
            let router = pg_router(&pool, health.clone());
            router.agy_post(
                key,
                &UnconfirmedPost {
                    serial: 0,
                    is_card: false,
                    ambiguous,
                    reason: "matching_message_missing",
                },
            );
            settled(&health).await;
        }
        let row: (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COUNT(*) FILTER (WHERE target='channel:900' AND bot='notify' AND dedupe_expires_at IS NULL)
             FROM message_outbox WHERE source=$1 AND session_key='tui_o:7:agy:discord:7:701:0'",
        ).bind(ALARM_SOURCE).fetch_one(&pool).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!(row, (1, 1));
    }

    #[tokio::test]
    async fn waiting_incidents_repeat_once_recur_and_replay_independently_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_o_alarm_waiting",
            "O waiting alarm incident identity",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let health = Arc::new(AlarmHealth::default());
        let router = pg_router(&pool, health.clone());
        let prepared_incident = "prepared:12:2026-10-10T00:00:00Z";
        let prepared_alarm = || WriterAlarm::WaitingTooLong {
            incident: prepared_incident.into(),
            ready: 0,
            prepared: Some(12),
        };
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let router = router.clone();
            let alarm = prepared_alarm();
            tasks.push(tokio::spawn(async move { router.raise(42, alarm) }));
        }
        for task in tasks {
            task.await.expect("concurrent waiting alarm producer");
        }
        settled(&health).await;
        assert_eq!(row_count(&pool).await, 1, "one row per waiting incident");

        router.waiting_cleared(42);
        assert!(health.current_at(Instant::now()).is_empty());
        let ready_alarm = || WriterAlarm::WaitingTooLong {
            incident: "ready:second-incident".into(),
            ready: 1,
            prepared: None,
        };
        router.raise(42, ready_alarm());
        router.raise(42, ready_alarm());
        router.raise(
            42,
            WriterAlarm::WaitingTooLong {
                incident: "ready:reconstructed-same-work".into(),
                ready: 1,
                prepared: None,
            },
        );
        settled(&health).await;
        assert_eq!(
            row_count(&pool).await,
            2,
            "recurrence gets a row; reconstruction keeps the unfinished incident"
        );

        router.raise(7, prepared_alarm());
        settled(&health).await;
        assert_eq!(
            row_count(&pool).await,
            3,
            "channel is part of the incident identity"
        );
        let same_health_router = pg_router(&pool, health.clone());
        same_health_router.raise(42, prepared_alarm());
        settled(&health).await;
        assert_eq!(row_count(&pool).await, 3, "old incident slots stay settled");

        let replay_health = Arc::new(AlarmHealth::default());
        let replay_router = pg_router(&pool, replay_health.clone());
        replay_router.raise(42, prepared_alarm());
        settled(&replay_health).await;
        assert_eq!(
            row_count(&pool).await,
            3,
            "stable Prepared identity survives a new router"
        );
        assert_eq!(
            locked(&replay_health.notifications)
                .get(&format!("tui_o:{WAITING_TOO_LONG}:42:{prepared_incident}")),
            Some(&NotificationState::Existing),
            "PG NoRow settles the restored incident without claiming a new row"
        );
        pool.close().await;
        db.drop().await;
    }
}
