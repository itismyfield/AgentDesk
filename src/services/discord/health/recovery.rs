use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serenity::ChannelId;
#[cfg(test)]
use serenity::MessageId;

use crate::services::discord::admin_host_guard::ManagedReset;
use crate::services::discord::inflight::opt_message_id;
use crate::services::discord::mailbox_finish::legacy_restitution_refusal;
use crate::services::discord::session_identity::tmux_name_from_session_key;
use crate::services::discord::{self as discord, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::registry_purge::MailboxRefusal;

use super::HealthRegistry;
use super::snapshot::WatcherStateSnapshot;
pub(crate) mod self_watchdog;

pub use self_watchdog::spawn_watchdog;

mod zombie_reclaim;
pub(crate) use zombie_reclaim::release_zombie_foreground_turn_by_tmux_name;

mod stop_judgement;
mod stop_result;
use stop_judgement::host_guard_preserved;
pub(crate) use stop_judgement::{
    judge_provider_channel_stop, stop_channel_runtime, stop_judged_provider_channel,
    stop_provider_channel_runtime_with_policy,
};
#[cfg(test)]
pub use stop_result::TOKEN_SUPERSEDED_PATH;
pub use stop_result::{FinishCancelledMailboxResult, InflightDisposition, RuntimeTurnStopResult};

mod channel_runtime;
mod runtime_lookup;
mod runtime_stop;

pub use channel_runtime::{
    ProviderMailboxState, resolve_tmux_session_for_cancel,
    schedule_pending_queue_drain_after_cancel, snapshot_pending_queue_state,
};
pub(crate) use channel_runtime::{
    channel_has_active_turn, clear_resume_runtime_owner_after_death,
    rebind_channel_provider_session, resume_runtime_for_channel,
    retain_resume_runtime_owner_before_teardown,
};
use channel_runtime::{owning_runtime_http_for_channel, shared_for_provider};
use runtime_lookup::find_runtime_channel_match;
pub use runtime_lookup::{
    HardStopRuntimeResult, finish_cancelled_provider_channel_mailbox,
    provider_channel_mailbox_state,
    stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
pub use runtime_stop::force_kill_provider_channel_runtime;
use runtime_stop::stop_judged_channel_runtime;

#[derive(Clone, Debug, Default)]
pub struct PendingQueueSnapshot {
    pub queue_depth: usize,
    pub disk_present: Option<bool>,
    // #3034: populated for diagnostics/observability; not read by the queue
    // preservation check (which only compares depth + presence).
    #[allow(dead_code)]
    pub disk_path: Option<std::path::PathBuf>,
    /// #5176: the primary Discord message id of every queued intervention, in
    /// queue order. Depth alone told operators that a cancel lost "one item"
    /// and nothing else — not which user instruction vanished, and not whether
    /// a same-depth queue had actually been swapped out underneath them. A
    /// user-message-lossless contract cannot be audited by counting.
    pub message_ids: Vec<u64>,
}

/// Drain scheduling and measured depth; unresolved runtimes and refused hydration have no depth.
#[derive(Clone, Copy, Debug, Default)]
pub struct PostCancelDrainOutcome {
    // #3034: outcome flag retained for diagnostics; callers consume
    // `queue_depth_after` as the API source of truth (see doc above).
    #[allow(dead_code)]
    pub scheduled: bool,
    pub queue_depth_after: Option<usize>,
}

impl PostCancelDrainOutcome {
    fn skipped() -> Self {
        Self::default()
    }
}

async fn apply_runtime_hard_stop_cleanup(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    finish: &discord::FinishTurnResult,
    owned_role_override: Option<ChannelId>,
    stop_source: &'static str,
    (stop_watcher, kick_queue): (bool, bool),
) -> bool {
    if let Some(token) = finish.removed_token.as_ref() {
        token.cancelled.store(true, Ordering::Relaxed);
        discord::saturating_decrement_global_active(shared);
    }

    discord::turn_finalizer::cleanup::kick_thread_parents_after_turn_release(
        shared, provider, channel_id,
    )
    .await;
    shared.restart.recovering_channels.remove(&channel_id);
    shared.turn_start_times.remove(&channel_id);

    if !finish.has_pending {
        discord::turn_finalizer::cleanup::remove_owned_role_override(
            shared,
            channel_id,
            owned_role_override,
        );
    }

    if stop_watcher && let Some((_, watcher)) = shared.tmux_watchers.remove(&channel_id) {
        watcher.cancel.store(true, Ordering::Relaxed);
    }

    let runtime_session_cleared = {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            session.clear_provider_session();
            true
        } else {
            false
        }
    };

    if kick_queue && finish.mailbox_online && finish.has_pending {
        discord::schedule_deferred_idle_queue_kickoff(
            shared.clone(),
            provider.clone(),
            channel_id,
            stop_source,
        );
    }

    runtime_session_cleared
}

/// Best-effort runtime-side equivalent of `/clear` for an existing Discord channel session.
/// Used by auto-queue slot recycling so pooled unified-thread slots start the next group fresh
/// without killing the shared thread itself. `None` when the provider or its runtime is absent;
/// a session not confirmed on legacy tmux is refused before anything changes.
pub async fn clear_provider_channel_runtime(
    registry: &HealthRegistry,
    provider_name: &str,
    channel_id: ChannelId,
    session_key: Option<&str>,
) -> Option<ManagedReset> {
    let provider = ProviderKind::from_str(provider_name)?;

    let shared = {
        let providers = registry.providers.lock().await;
        providers
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
            .map(|entry| entry.shared.clone())
    };
    let shared = shared?;

    let tmux_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.as_ref())
            .map(|channel_name| provider.build_tmux_session_name(channel_name))
            .or_else(|| session_key.and_then(tmux_name_from_session_key))
    };
    let refusal = discord::admin_host_guard::managed_reset_refusal;
    if let Some(reason) = refusal(&shared, &provider, channel_id, true, false, session_key).await {
        return Some(ManagedReset::Refused(reason));
    }

    #[cfg(all(test, unix))]
    discord::admin_host_guard::run_before_verified_clear_recheck_for_tests(channel_id.get());
    if let Some(reason) = discord::commands::control::verified_codex_reset_refusal_for_target(
        &shared,
        &provider,
        channel_id,
        tmux_name.as_deref(),
    )
    .await
    {
        return Some(ManagedReset::Refused(reason.to_owned()));
    }

    let cleared = discord::mailbox_clear_channel(&shared, &provider, channel_id).await;
    if let Some(token) = cleared.removed_token {
        discord::turn_stop::stop_active_turn(
            &provider,
            &token,
            crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession,
            "auto-queue slot clear",
        )
        .await;
        discord::saturating_decrement_global_active(&shared);
    }

    {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            discord::settings::cleanup_channel_uploads(channel_id);
            session.clear_provider_session();
            session.history.clear();
            session.pending_uploads.clear();
            session.cleared = true;
        }
    }

    #[cfg(unix)]
    if let Some(name) = tmux_name.as_deref() {
        if provider.uses_managed_tmux_backend() {
            discord::commands::reset_managed_process_session(name);
        }
    }

    Some(ManagedReset::Applied(tmux_name))
}

#[cfg(all(test, unix))]
mod stale_sweep_witness_support {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

    use serenity::all::ChannelId;

    use super::super::super::tmux_watcher_registry::{TmuxWatcherHandle, tmux_watcher_now_ms};
    use super::super::HealthRegistry;
    use super::super::reachability::discovery::TranscriptFileId;
    use super::super::reachability::ledger::{
        LedgerIncarnation, LedgerObligation, ReachabilityLedger, bootstrap_ledger_at, ledger_path,
        read_ledger_at, write_ledger_at,
    };
    use crate::services::provider::ProviderKind;

    /// Test-only production-path fixture for a stale-sweep warrant verdict.
    ///
    /// Fields drop in declaration order. Keep `env_guard`, `temp_dir`, then
    /// `env_lock` in that order so the environment is restored, the isolated root
    /// is removed, and the shared environment lock E is released last.
    pub(crate) struct StaleSweepWarrantFixture {
        registry: HealthRegistry,
        session_key: String,
        ledger_path: std::path::PathBuf,
        _env_guard: crate::config::TestEnvVarGuard,
        _temp_dir: tempfile::TempDir,
        _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    }

    impl StaleSweepWarrantFixture {
        pub(crate) async fn transport_unknown(channel_id: u64) -> Result<Self, String> {
            let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
            let temp_dir = tempfile::TempDir::new().map_err(|error| error.to_string())?;
            let env_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                temp_dir.path(),
            );

            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry
                .register(ProviderKind::Claude.as_str().to_string(), shared.clone())
                .await;

            let transcript_path = temp_dir.path().join("transcript.jsonl");
            std::fs::write(&transcript_path, b"{}\n").map_err(|error| error.to_string())?;
            let tmux_session_name = format!("AgentDesk-claude-{channel_id}");
            shared.tmux_watchers.insert(
                ChannelId::new(channel_id),
                TmuxWatcherHandle {
                    tmux_session_name: tmux_session_name.clone(),
                    output_path: transcript_path.to_string_lossy().to_string(),
                    paused: Arc::new(AtomicBool::new(false)),
                    resume_offset: Arc::new(std::sync::Mutex::new(None)),
                    cancel: Arc::new(AtomicBool::new(false)),
                    pause_epoch: Arc::new(AtomicU64::new(0)),
                    turn_delivered: Arc::new(AtomicBool::new(false)),
                    last_heartbeat_ts_ms: Arc::new(AtomicI64::new(tmux_watcher_now_ms())),
                },
            );

            let path = ledger_path(&ProviderKind::Claude, channel_id)
                .ok_or_else(|| "ledger path unavailable".to_string())?;
            let metadata =
                std::fs::metadata(&transcript_path).map_err(|error| error.to_string())?;
            let incarnation = LedgerIncarnation::new(
                tmux_session_name.clone(),
                0,
                None,
                TranscriptFileId {
                    dev: metadata.dev(),
                    ino: metadata.ino(),
                },
            );
            bootstrap_ledger_at(&path, incarnation.clone(), 0)?;
            let now = chrono::Utc::now().timestamp();
            let first_observed_at_epoch_ms = now
                .checked_sub(700)
                .and_then(|seconds| seconds.checked_mul(1_000))
                .and_then(|millis| u64::try_from(millis).ok())
                .ok_or_else(|| "fixture timestamp underflow".to_string())?;
            write_ledger_at(
                &path,
                &ReachabilityLedger {
                    schema_version: 1,
                    incarnation,
                    cursor_offset: metadata.len(),
                    bootstrap_offset: 0,
                    last_observed_len: 0,
                    obligations: vec![LedgerObligation {
                        start: 0,
                        end: 1,
                        first_observed_at_epoch_ms,
                    }],
                    counters: Default::default(),
                },
            )?;

            let fixture = Self {
                registry,
                session_key: format!("host:{tmux_session_name}"),
                ledger_path: path,
                _env_guard: env_guard,
                _temp_dir: temp_dir,
                _env_lock: env_lock,
            };
            let snapshot = fixture
                .registry
                .snapshot_watcher_state_for_provider(&ProviderKind::Claude, channel_id)
                .await
                .ok_or_else(|| "fixture did not publish a watcher-state snapshot".to_string())?;
            use crate::services::discord::health::reachability::verdict::ReachabilityVerdict;
            if !matches!(
                snapshot.reachability_observation(),
                Some((ReachabilityVerdict::TransportUnknown { .. }, _))
            ) {
                return Err("missing transport uncertainty".into());
            }
            Ok(fixture)
        }

        pub(crate) fn flip_to_reachable(&self) -> Result<(), String> {
            let mut ledger = read_ledger_at(&self.ledger_path)
                .ok_or_else(|| "fixture ledger unreadable".to_string())?;
            ledger.obligations.clear();
            write_ledger_at(&self.ledger_path, &ledger)
        }

        pub(crate) fn registry(&self) -> &HealthRegistry {
            &self.registry
        }

        pub(crate) fn session_key(&self) -> &str {
            &self.session_key
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) use stale_sweep_witness_support::StaleSweepWarrantFixture;

#[cfg(test)]
mod hard_stop_completion_event_tests {
    use std::future::Future;
    use std::io::{self, Write};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use tracing_subscriber::fmt::MakeWriter;

    use super::super::HealthRegistry;
    use super::HardStopRuntimeResult;
    use crate::config::TestEnvVarGuard;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};

    #[derive(Clone)]
    struct CapturingWriter {
        buffer: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for CapturingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.buffer
                .lock()
                .expect("log buffer lock")
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CapturingWriter {
        type Writer = CapturingWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    pub(super) async fn capture_warns_async<F, Fut, T>(f: F) -> (T, String)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = CapturingWriter {
            buffer: buffer.clone(),
        };
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(writer)
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        let result = f().await;
        drop(guard);
        (
            result,
            String::from_utf8_lossy(&buffer.lock().expect("log buffer lock").clone()).into_owned(),
        )
    }

    fn intervention(id: u64, text: &str) -> Intervention {
        Intervention {
            author_id: UserId::new(id),
            author_is_bot: false,
            message_id: MessageId::new(id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn providerless_hard_stop_with_runtime_publishes_completion_event_for_pending_queue() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let shared = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_230);
        shared
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_231, "pending after hard stop")],
                super::super::super::queue_persistence_context(&shared, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &shared,
                channel,
                Arc::new(CancelToken::new()),
                UserId::new(4_048_232),
                MessageId::new(4_048_232),
            )
            .await
        );
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        let mut rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&shared);

        let result = super::stop_runtime_turn_preserving_watcher(
            Some(&registry),
            None,
            Some(channel.get()),
            None,
            "hard_stop_completion_event_test",
        )
        .await;

        assert!(result.had_active_turn);
        assert!(result.has_pending_queue);
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("completion event receive should not time out")
            .expect("completion event bus should remain open");
        assert_eq!(event.channel_id, channel);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn provider_known_cancelled_finish_prefers_mailbox_owner_over_stale_sibling_session() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_248);
        let token = Arc::new(CancelToken::new());

        second
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_249, "pending after cancelled finish")],
                super::super::super::queue_persistence_context(&second, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &second,
                channel,
                token.clone(),
                UserId::new(4_048_249),
                MessageId::new(4_048_250),
            )
            .await
        );
        token.cancelled.store(true, Ordering::Relaxed);
        first.restart.global_active.store(1, Ordering::Relaxed);
        second.restart.global_active.store(1, Ordering::Relaxed);
        // Mutation guard for #4535 review finding 1: the first sibling's stale
        // session must remain fallback evidence, not beat the later mailbox owner.
        crate::services::discord::health::test_support::seed_runtime_session(&first, channel).await;
        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;
        let mut first_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&first);
        let mut second_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&second);

        let result = super::finish_cancelled_provider_channel_mailbox(
            Some(&registry),
            Some(provider.as_str()),
            Some(channel.get()),
            "provider_known_cancelled_sibling_ownership_test",
            None,
        )
        .await;

        assert!(result.cleared_active_turn);
        assert!(result.global_active_decremented);
        assert!(result.has_pending_queue);
        assert_eq!(first.restart.global_active.load(Ordering::Relaxed), 1);
        assert_eq!(second.restart.global_active.load(Ordering::Relaxed), 0);
        assert!(
            first.mailbox_peek(channel).is_none(),
            "cancelled finish must not mint an empty mailbox on the first sibling"
        );
        let second_snapshot = second
            .mailbox_peek(channel)
            .expect("owning sibling mailbox should remain registered")
            .snapshot()
            .await;
        assert!(second_snapshot.cancel_token.is_none());
        assert_eq!(second_snapshot.intervention_queue.len(), 1);
        let global_snapshot =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("global mirror should retain the owning sibling mailbox")
                .snapshot()
                .await;
        assert!(global_snapshot.cancel_token.is_none());
        assert_eq!(global_snapshot.intervention_queue.len(), 1);
        let event = tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
            .await
            .expect("owning sibling completion event should not time out")
            .expect("owning sibling completion bus should remain open");
        assert_eq!(event.channel_id, channel);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), first_rx.recv())
                .await
                .is_err(),
            "non-owning sibling must not publish completion"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn providerless_stale_repair_uses_strict_per_runtime_mailbox_ownership() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_250);
        let token = Arc::new(CancelToken::new());

        assert!(
            first.mailbox_peek(channel).is_none(),
            "first registered runtime must not own the test channel"
        );
        second
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_251, "pending on owning runtime")],
                super::super::super::queue_persistence_context(&second, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &second,
                channel,
                token.clone(),
                UserId::new(4_048_252),
                MessageId::new(4_048_252),
            )
            .await
        );
        let global_before =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("owning runtime should publish global handle");
        assert_eq!(
            global_before.snapshot().await.intervention_queue.len(),
            1,
            "test setup must leave a queued item on the owning runtime"
        );

        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;
        let mut first_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&first);
        let mut second_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&second);

        let result = super::stop_providerless_runtime_turn_preserving_watcher_strict_ownership(
            Some(&registry),
            channel.get(),
            "stale_mailbox_repair",
        )
        .await;

        assert!(result.had_active_turn);
        assert!(result.has_pending_queue);
        assert!(
            token.cancelled.load(Ordering::Relaxed),
            "owning runtime's active token should be cancelled by hard-stop cleanup"
        );
        let event = tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
            .await
            .expect("completion event on owning runtime should not time out")
            .expect("owning runtime completion bus should remain open");
        assert_eq!(event.channel_id, channel);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), first_rx.recv())
                .await
                .is_err(),
            "non-owning first runtime must not publish a completion event"
        );
        assert!(
            first.mailbox_peek(channel).is_none(),
            "strict provider-less repair must not create a mailbox on the first runtime"
        );

        let second_snapshot = second
            .mailbox_peek(channel)
            .expect("owning runtime mailbox should remain registered")
            .snapshot()
            .await;
        assert!(second_snapshot.cancel_token.is_none());
        assert_eq!(second_snapshot.intervention_queue.len(), 1);
        let global_after =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("global handle should still point at the owning mailbox");
        assert_eq!(
            global_after.snapshot().await.intervention_queue.len(),
            1,
            "global handle must not be overwritten by an empty first-runtime mailbox"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unresolved_sibling_global_fallback_does_not_finish_mailbox() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let non_owner = super::super::super::make_shared_data_for_tests();
        let owner = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_240);
        let token = Arc::new(CancelToken::new());
        owner
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_241, "pending without runtime")],
                super::super::super::queue_persistence_context(&owner, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &owner,
                channel,
                token.clone(),
                UserId::new(4_048_242),
                MessageId::new(4_048_242),
            )
            .await
        );
        registry
            .register(provider.as_str().to_string(), non_owner.clone())
            .await;

        let (result, logs) = capture_warns_async(|| async {
            super::stop_runtime_turn_preserving_watcher(
                Some(&registry),
                Some(provider.as_str()),
                Some(channel.get()),
                None,
                "hard_stop_unresolvable_test",
            )
            .await
        })
        .await;

        assert_eq!(result, HardStopRuntimeResult::default());
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert!(non_owner.mailbox_peek(channel).is_none());
        let owner_snapshot = owner
            .mailbox_peek(channel)
            .expect("owner mailbox must remain registered")
            .snapshot()
            .await;
        assert!(owner_snapshot.cancel_token.is_some());
        assert_eq!(owner_snapshot.intervention_queue.len(), 1);
        assert!(
            logs.contains("raw hard_stop fallback could not resolve the owning runtime"),
            "strand warning message missing from logs: {logs}"
        );
        assert!(
            logs.contains(&format!("channel_id={}", channel.get())),
            "strand warning must include channel_id: {logs}"
        );
        assert!(
            logs.contains("has_pending=true"),
            "strand warning must include has_pending=true: {logs}"
        );
    }
}

#[cfg(test)]
mod owning_runtime_http_tests {
    use super::super::HealthRegistry;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::ChannelId;

    #[tokio::test]
    async fn owning_runtime_http_uses_channel_matched_runtime() {
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let first_channel = ChannelId::new(401_900_000_000_001);
        let second_channel = ChannelId::new(401_900_000_000_002);

        {
            let mut settings = first.settings.write().await;
            settings.allowed_channel_ids = vec![first_channel.get()];
        }
        {
            let mut settings = second.settings.write().await;
            settings.allowed_channel_ids = vec![second_channel.get()];
        }
        let _ = second
            .http
            .cached_bot_token
            .set("test-owning-runtime-token".to_string());

        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;

        assert!(
            super::owning_runtime_http_for_channel(&registry, &provider, second_channel)
                .await
                .is_some(),
            "channel-aware lookup must select the second same-provider runtime"
        );
        assert!(
            super::owning_runtime_http_for_channel(&registry, &provider, first_channel)
                .await
                .is_none(),
            "a first-runtime/name-only lookup would mask this missing owner HTTP"
        );
    }
}

#[cfg(test)]
mod post_cancel_drain_tests {
    use super::*;
    use crate::services::discord::health::test_support::isolated_runtime_root;
    use crate::services::discord::health::test_support::queued;
    use crate::services::turn_orchestrator::save_channel_queue;

    #[tokio::test]
    async fn queue_truth_drain_distinguishes_unreachable_from_empty() {
        let _root = isolated_runtime_root();
        let shared = discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        registry.register("claude".into(), shared.clone()).await;
        let channel = ChannelId::new(6038732);
        let empty =
            schedule_pending_queue_drain_after_cancel(&registry, "claude", channel, "test_empty")
                .await;
        assert_eq!(empty.queue_depth_after, Some(0));
        shared.mailboxes.insert_unreachable_for_test(channel);
        let lost =
            schedule_pending_queue_drain_after_cancel(&registry, "claude", channel, "test_lost")
                .await;
        shared.mailboxes.remove_fixture_for_test(channel);
        assert_eq!(lost.queue_depth_after, None);
        assert!(!lost.scheduled);
    }

    #[tokio::test]
    async fn drain_restores_disk_queue_and_role_override() {
        let _root = isolated_runtime_root();
        let shared = discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        let (channel, alternate) = (ChannelId::new(6_038_701), ChannelId::new(6_038_702));
        let provider = ProviderKind::Claude;
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        assert!(
            shared
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .is_empty()
        );
        save_channel_queue(
            &provider,
            &shared.token_hash,
            channel,
            &[queued(6_038_703)],
            Some(alternate.get()),
        )
        .unwrap();
        let result = schedule_pending_queue_drain_after_cancel(
            &registry,
            provider.as_str(),
            channel,
            "test_drain",
        )
        .await;
        assert!(result.scheduled);
        assert_eq!(result.queue_depth_after, Some(1));
        assert_eq!(
            shared.dispatch.role_overrides.get(&channel).map(|v| *v),
            Some(alternate)
        );
    }
}
