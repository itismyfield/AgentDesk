use super::super::task_notification_delivery::{
    CARD_RETENTION_DAYS, CardEnsureError, TaskCardEvent,
};
use super::super::task_supervisor;
use super::super::turn_finalizer::transcript_lines::BackgroundCommandTail;
use super::*;
use crate::services::tui_o::shadow::{SourceId, capture};
use crate::services::tui_prompt_dedupe::{
    TuiRuntimeBinding, binding_context, binding_events::codex::bound_sources,
};
use std::collections::{HashMap, VecDeque};
use tokio::time::Instant;

const RESTART_LOOKBACK: Duration = Duration::from_secs(10 * 60);
const CARD_RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct SessionCards {
    rollout: PathBuf,
    tail: Option<BackgroundCommandTail>,
    pending: VecDeque<TaskCardEvent>,
    retry_at: Option<Instant>,
}

pub(super) struct BackgroundCards {
    completed_since_ms: i64,
    sessions: HashMap<String, SessionCards>,
}

impl BackgroundCards {
    pub(super) fn new() -> Self {
        Self {
            completed_since_ms: (chrono::Utc::now() - RESTART_LOOKBACK).timestamp_millis(),
            sessions: HashMap::new(),
        }
    }

    pub(super) async fn relay(&mut self, shared: &Arc<SharedData>) {
        let bindings = crate::services::tui_prompt_dedupe::runtime_bindings_for_kind(
            RuntimeHandoffKind::CodexTui,
        );
        self.sessions
            .retain(|name, _| bindings.iter().any(|(bound, _)| bound == name));
        for (name, binding) in bindings {
            let Some(channel) = owner_channel_for_tmux_session(&ProviderKind::Codex, &name) else {
                continue;
            };
            let session = self.sessions.entry(name.clone()).or_default();
            let rollout = Path::new(&binding.output_path);
            if session.rollout != rollout {
                session.rollout = rollout.to_path_buf();
                session.tail = None;
            }
            session
                .read(&name, channel, binding, self.completed_since_ms)
                .await;
            session.post(shared, channel).await;
        }
    }
}

impl SessionCards {
    async fn read(
        &mut self,
        name: &str,
        channel: ChannelId,
        binding: TuiRuntimeBinding,
        completed_since_ms: i64,
    ) {
        let (tail, session) = (self.tail.take(), name.to_owned());
        let read = tokio::task::spawn_blocking(move || {
            let tail = match tail {
                Some(tail) => tail,
                None => open_tail(&session, &binding, completed_since_ms)?,
            };
            tail.read_new(Path::new(&binding.output_path))
                .map_err(|error| error.to_string())
        });
        match read.await.unwrap_or_else(|error| Err(error.to_string())) {
            Ok((tail, found)) => {
                self.tail = Some(tail);
                self.pending.extend(found.iter().map(|done| {
                    TaskCardEvent::from_task_prompt_with_source_event_id(
                        channel.get(),
                        ProviderKind::Codex.as_str(),
                        name,
                        &done.notification,
                        Some(&done.item_id),
                    )
                }));
            }
            Err(error) => {
                tracing::debug!(%channel, %error, "Codex background completion read deferred");
            }
        }
    }

    async fn post(&mut self, shared: &Arc<SharedData>, channel: ChannelId) {
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.retry_at = None;
        let provider = ProviderKind::Codex;
        while let Some(event) = self.pending.front() {
            let sent =
                task_notification_prompt::deliver_card(shared, provider.as_str(), channel, event);
            if let Err(error) = sent.await {
                tracing::warn!(%channel, %error, "Codex background completion card not confirmed");
                if !matches!(
                    error,
                    CardEnsureError::Permanent(_) | CardEnsureError::Ambiguous(_)
                ) {
                    self.retry_at = Some(Instant::now() + CARD_RETRY_INTERVAL);
                    return;
                }
            }
            self.pending.pop_front();
        }
    }
}

fn open_tail(
    name: &str,
    binding: &TuiRuntimeBinding,
    completed_since_ms: i64,
) -> Result<BackgroundCommandTail, String> {
    let binding_context::SpawnNonceMarker::Known(nonce) =
        binding_context::observe_spawn_nonce_marker(name)
    else {
        return Err("Codex execution is unknown".into());
    };
    let context = binding_context::execution_context("codex", &nonce)?;
    let path = PathBuf::from(&binding.output_path);
    let meta = capture::stat::path(&path).map_err(|error| error.to_string())?;
    let (dev, ino) = capture::file_identity(&meta);
    let source = SourceId {
        session_id: binding.session_id.clone().unwrap_or_default(),
        path,
        dev,
        ino,
    };
    let bound = bound_sources(&context).map_err(|error| error.to_string())?;
    let recorded_since = chrono::Utc::now() - chrono::TimeDelta::days(CARD_RETENTION_DAYS);
    let since = completed_since_ms.max(recorded_since.timestamp_millis());
    match bound.iter().position(|(held, _)| *held == source) {
        Some(later @ 1..) => {
            let bound_at = bound[later].1.timestamp_millis();
            Ok(BackgroundCommandTail::new(0, since.max(bound_at)))
        }
        None if !bound.is_empty() => Err("Codex source is not bound to its execution".into()),
        _ => Ok(BackgroundCommandTail::new(
            binding_context::herdr_resume::start_offset(&context, &source)?,
            since,
        )),
    }
}

/// The runtime the one Codex relay serves: the latest to start it, held weakly so a replaced
/// runtime is not kept alive by the relay.
#[cfg(unix)]
static CODEX_RELAY_TARGET: Mutex<std::sync::Weak<SharedData>> = Mutex::new(std::sync::Weak::new());

#[cfg(unix)]
fn codex_relay_target() -> Option<Arc<SharedData>> {
    let target = CODEX_RELAY_TARGET.lock();
    target
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade()
}

#[cfg(unix)]
pub(super) fn spawn_codex_idle_rollout_relay(shared: Arc<SharedData>) {
    // Retargeted before the started check, so a later runtime takes over the one running relay.
    *CODEX_RELAY_TARGET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&shared);
    drop(shared);
    if CODEX_IDLE_ROLLOUT_RELAY_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    task_supervisor::spawn_observed(
        "codex_idle_rollout_relay",
        async move {
            let mut next_rehydrate = tokio::time::Instant::now();

            loop {
                let Some(shared) = codex_relay_target() else {
                    tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
                    continue;
                };
                super::source_tick::codex_source_phase(&shared, &mut next_rehydrate).await;

                drop(shared);
                tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
            }
        }
        .instrument(tracing::info_span!(
            "codex_idle_rollout_relay",
            provider = ProviderKind::Codex.as_str(),
            runtime_kind = RuntimeHandoffKind::CodexTui.as_str(),
        )),
    );
    task_supervisor::spawn_observed("codex_background_cards", async {
        let mut cards = BackgroundCards::new();
        loop {
            if let Some(shared) = codex_relay_target() {
                cards.relay(&shared).await;
            }
            tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
        }
    });
}
