use super::*;

fn should_publish_queue_marker(outcome: &crate::services::discord::MailboxEnqueueOutcome) -> bool {
    !matches!(
        outcome.refusal_reason,
        Some(
            crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                | crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdPendingOrActive
        )
    )
}

fn retry_present_or_accepted(outcome: &crate::services::discord::MailboxEnqueueOutcome) -> bool {
    outcome.enqueued
        || matches!(
            outcome.refusal_reason,
            Some(
                crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                    | crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdPendingOrActive
                    | crate::services::turn_orchestrator::EnqueueRefusalReason::LastItemDedup
            )
        )
}

#[derive(Clone, Copy)]
pub struct FollowupRequeueOutcome {
    pub requeued: bool,
    pub retry_capped: bool,
    pub(super) notice_message_id: Option<MessageId>,
    pub preparation_held: bool,
}

/// Proof produced only after the bounded terminal projection future settles.
/// The private field prevents callers from fabricating the ordering boundary.
pub(super) struct TerminalProjectionSettled {
    _private: (),
}

impl TerminalProjectionSettled {
    pub(super) async fn after<F, T>(projection: F) -> (Self, T)
    where
        F: std::future::Future<Output = T>,
    {
        let output = projection.await;
        (Self { _private: () }, output)
    }

    pub(super) fn release_completion_admission(
        self,
        completion_guard: &super::guards::CompletionGuard,
        outcome: Option<FollowupRequeueOutcome>,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel_id: ChannelId,
        reason: &'static str,
    ) -> bool {
        let queue_eligible = outcome.is_none_or(|outcome| {
            outcome.requeued && !outcome.retry_capped && !outcome.preparation_held
        });
        completion_guard.note_terminal_projection_settled(true);
        completion_guard.note_terminal_disposition_settled(queue_eligible);
        schedule_retry_if_eligible(outcome, shared, provider, channel_id, reason)
    }
}

fn schedule_retry_if_eligible(
    outcome: Option<FollowupRequeueOutcome>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) -> bool {
    let Some(outcome) = outcome else {
        return false;
    };
    if !outcome.requeued || outcome.retry_capped || outcome.preparation_held {
        return false;
    }
    super::super::schedule_deferred_idle_queue_kickoff(
        shared.clone(),
        provider.clone(),
        channel_id,
        reason,
    );
    true
}

/// One submission that failed before reaching the pane: its turn and the bridge-active time it
/// cost, frozen once when the stream loop ended.
#[derive(Clone, Copy)]
pub struct BusyAttempt<'a> {
    pub turn_id: &'a str,
    pub cost: std::time::Duration,
}

pub async fn requeue_if_needed(
    outcome: &mut Option<FollowupRequeueOutcome>,
    flags: (bool, bool),
    context: (&Arc<SharedData>, &ProviderKind, ChannelId),
    inflight_state: &InflightTurnState,
    dispatch_id: Option<&str>,
    adk_session_key: Option<&str>,
    attempt: BusyAttempt<'_>,
) {
    let (requeue_candidate, already_pending) = flags;
    let (shared_owned, provider, channel_id) = context;
    if !requeue_candidate
        || already_pending
        || inflight_state
            .managed_submission
            .as_ref()
            .is_some_and(|record| !record.is_waiting())
        || inflight_state
            .managed_submission_capability()
            .is_some_and(|cap| cap.idle_stash_entered())
    {
        return;
    }
    *outcome = Some(
        requeue_claude_tui_followup_pre_submit_timeout(
            shared_owned,
            provider,
            channel_id,
            inflight_state,
            dispatch_id,
            adk_session_key,
            attempt,
        )
        .await,
    );
}

mod attempt;
pub(in crate::services::discord) mod preparation_notice;
pub use attempt::requeue_claude_tui_followup_pre_submit_timeout;

pub mod draft_release;
use draft_release::watch_draft_release;
#[cfg(any(test, feature = "test-support"))]
pub use draft_release::{DRAFT_RELEASE_POLL, draft_release_watches};

/// Re-protects saved panes, resolving legacy holds through the current watcher binding.
/// Holds without a binding keep their input and budget for a later recovery.
pub fn rewatch_draft_holds(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    live_queue_ids: &std::collections::HashMap<ChannelId, std::collections::HashSet<u64>>,
) {
    rewatch_matching_draft_holds(shared, provider, live_queue_ids, false);
}

/// Legacy holds can acquire their current pane binding only after watcher restoration.
#[cfg(unix)]
pub async fn rewatch_legacy_draft_holds(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let live_queue_ids = super::super::mailbox_ops::collect_live_queue_message_ids(shared).await;
    rewatch_matching_draft_holds(shared, provider, &live_queue_ids, true);
}

fn rewatch_matching_draft_holds(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    live_queue_ids: &std::collections::HashMap<ChannelId, std::collections::HashSet<u64>>,
    legacy_only: bool,
) {
    use crate::services::claude_tui::composer_lock::{DraftGuard, guard_draft};
    let held = super::super::busy_followup_retry_store::draft_held_inputs(provider);
    for (channel, input, session) in held {
        if legacy_only && session.is_some() {
            continue;
        }
        let channel_id = ChannelId::new(channel);
        if live_queue_ids
            .get(&channel_id)
            .is_some_and(|ids| ids.contains(&input))
        {
            let _binding_guard = super::super::tmux_watcher_registry::lock_tmux_watcher_registry();
            let legacy = session.is_none();
            let Some(session) = session.or_else(|| {
                shared
                    .tmux_watchers
                    .channel_binding(&channel_id)
                    .filter(|binding| binding.owner_channel_id == channel_id)
                    .map(|binding| binding.tmux_session_name)
            }) else {
                continue;
            };
            if legacy
                && super::super::busy_followup_retry_store::bind_legacy_draft_session(
                    provider, channel, input, &session,
                )
                .is_err()
            {
                continue;
            }
            guard_draft(&session, DraftGuard::RecoveryRequired);
            watch_draft_release(shared.clone(), provider.clone(), channel_id, session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry;

    /// A failed attempt that cost no bridge time.
    fn attempt(turn_id: &str) -> BusyAttempt<'_> {
        BusyAttempt {
            turn_id,
            cost: std::time::Duration::ZERO,
        }
    }

    struct ScopedRuntimeRoot {
        _lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl Drop for ScopedRuntimeRoot {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
        }
    }

    fn scoped_runtime_root() -> ScopedRuntimeRoot {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        let temp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        ScopedRuntimeRoot {
            _lock: lock,
            _temp: temp,
            previous,
        }
    }

    fn bind_watch_session(session: &str, path: &std::path::Path) {
        if !path.exists() {
            std::fs::write(
                path,
                "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"sessionId\":\"s\"}\n",
            )
            .unwrap();
        }
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            session,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("s".into()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        crate::services::claude_tui::readiness::test_support::pre_source(session, path);
    }

    fn inflight(channel_id: ChannelId, message_id: MessageId) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            channel_id.get(),
            Some("adk-cc".to_string()),
            42,
            message_id.get(),
            message_id.get() + 1,
            "queued follow-up".to_string(),
            Some("session-4248".to_string()),
            Some("AgentDesk-claude-4248".to_string()),
            Some("/tmp/agentdesk-4248.jsonl".to_string()),
            None,
            0,
        )
    }

    #[test]
    fn persistence_failure_is_not_reported_as_requeued() {
        let outcome = crate::services::discord::MailboxEnqueueOutcome {
            persistence_error: Some("pending queue write failed".to_string()),
            ..Default::default()
        };

        assert!(
            !retry_present_or_accepted(&outcome),
            "a failed queue write must preserve inflight rather than report requeue success"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pre_submit_retry_reaction_failure_emits_exactly_one_referenced_fallback() {
        let _root = scoped_runtime_root();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .expect("fresh shared data")
            .turn_view_reconciler =
            crate::services::discord::turn_view_reconciler::TurnViewReconciler::with_test_deliveries(
                vec![crate::services::discord::turn_view_reconciler::TurnViewDelivery::Failed],
            );
        shared
            .http
            .cached_bot_token
            .set("Bot test-token".to_string())
            .expect("test bot token");
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_004_248_003);
        let message_id = MessageId::new(100_000_004_248_004);
        let inflight = inflight(channel_id, message_id);
        assert!(
            crate::services::discord::outbound::reaction_control::take_test_reply_deliveries()
                .is_empty()
        );

        assert!(
            requeue_claude_tui_followup_pre_submit_timeout(
                &shared,
                &provider,
                channel_id,
                &inflight,
                None,
                None,
                attempt("turn-4248-reaction-failure"),
            )
            .await
            .requeued
        );

        assert_eq!(
            crate::services::discord::outbound::reaction_control::take_test_reply_deliveries(),
            vec![crate::services::discord::outbound::reaction_control::ReactionControlReplyReason::QueueReactionFailed],
            "failed follow-up requeue reaction must emit exactly one referenced fallback"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retry_cap_preserves_entry_and_stops_auto_kickoff_4888() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_004_888_001);
        let message_id = MessageId::new(100_000_004_888_002);
        let inflight = inflight(channel_id, message_id);

        super::super::super::busy_followup_retry_store::bind_notice_if_absent(
            &provider,
            channel_id.get(),
            message_id.get(),
            inflight.current_msg_id,
        )
        .expect("bind busy notice");
        for _ in 1..super::super::super::busy_followup_retry_store::MAX_BUSY_RETRY_COUNT {
            let decision = super::super::super::busy_followup_retry_store::record_busy_retry(
                &provider,
                channel_id.get(),
                message_id.get(),
                inflight.current_msg_id,
            )
            .expect("seed retry budget");
            assert!(!decision.capped);
        }

        let outcome = requeue_claude_tui_followup_pre_submit_timeout(
            &shared,
            &provider,
            channel_id,
            &inflight,
            None,
            None,
            attempt("turn-4888-cap"),
        )
        .await;
        assert!(outcome.requeued);
        assert!(outcome.retry_capped);
        let (boundary, ()) = TerminalProjectionSettled::after(async {}).await;
        let completion_guard = super::guards::CompletionGuard::for_completion_test(
            shared.clone(),
            channel_id,
            message_id.get(),
        );
        assert!(
            !boundary.release_completion_admission(
                &completion_guard,
                Some(outcome),
                &shared,
                &provider,
                channel_id,
                "test_capped_busy_retry_after_terminal_projection",
            ),
            "a capped retry must not arm a successor after terminal delivery"
        );
        assert_eq!(
            outcome.notice_message_id,
            Some(MessageId::new(inflight.current_msg_id))
        );
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(snapshot.intervention_queue[0].message_id, message_id);
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the cap-reaching call itself must not schedule an automatic kickoff"
        );
        assert!(
            !shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id),
            "the cap-reaching call itself must not register a deferred kickoff task"
        );
        let retry = super::super::super::busy_followup_retry_store::load(
            &provider,
            channel_id.get(),
            message_id.get(),
        )
        .expect("retry state");
        assert_eq!(
            retry.busy_retry_count,
            super::super::super::busy_followup_retry_store::MAX_BUSY_RETRY_COUNT
        );
    }

    /// An idle Claude pane: `status` above the composer box, an empty composer, the bypass footer.
    #[cfg(unix)]
    fn idle_pane(status: &str) -> String {
        idle_pane_with(status, "\u{276f}\u{a0}")
    }

    /// An idle Claude pane whose composer shows `row`.
    #[cfg(unix)]
    fn idle_pane_with(status: &str, row: &str) -> String {
        let border = "\u{2500}".repeat(60);
        let footer = "  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)";
        format!("\u{23fa} Done.\n\n{status}\n{border}\n{row}\n{border}\n{footer}\n")
    }

    /// The real follow-up submit over a scripted pane; returns its result and the pane writes.
    #[cfg(unix)]
    fn submit_follow_up(
        session: &str,
        pane: &str,
        prompt: &str,
    ) -> (Result<(), String>, Vec<String>) {
        use crate::services::claude_tui::host_input::{SpyGuard, SpyState};
        use crate::services::claude_tui::input::submission::tests::ScriptedTmux;
        let captures = std::iter::repeat_n(pane, 3)
            .chain(["\u{2733} Architecting\u{2026}"])
            .map(|capture| Some(capture.to_string()))
            .collect();
        let _spy = SpyGuard::install(SpyState {
            captures,
            ..SpyState::default()
        });
        let tmux = ScriptedTmux::new(pane);
        let submitted =
            crate::services::claude_tui::input::send_warm_followup(session, prompt, None);
        (submitted, tmux.sends())
    }

    /// A failure whose retry budget cannot be written, or whose record cannot be read, is not
    /// requeued as a fresh retry: the inflight turn is kept and nothing is queued or kicked.
    #[tokio::test(flavor = "current_thread")]
    async fn an_unrecorded_failure_keeps_the_inflight_turn_instead_of_requeueing() {
        use crate::services::discord::busy_followup_retry_store as retries;
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_006_897_301);
        let (unsaved, unreadable) = (100_000_006_897_302, 100_000_006_897_303);
        let root = crate::services::discord::runtime_store::discord_busy_followup_retries_root();
        let dir = root.unwrap().join(format!("claude/{}", channel_id.get()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{unreadable}.json")), "{").unwrap();
        for (id, fail_saves) in [(unsaved, true), (unreadable, false)] {
            retries::fail_saves_for_tests(fail_saves);
            let state = inflight(channel_id, MessageId::new(id));
            let outcome = requeue_claude_tui_followup_pre_submit_timeout(
                &shared,
                &provider,
                channel_id,
                &state,
                None,
                None,
                attempt("turn-6897-unrecorded"),
            )
            .await;
            retries::fail_saves_for_tests(false);
            assert!(!outcome.requeued && !outcome.retry_capped, "{id}");
            let reason = "test_unrecorded_busy_retry";
            let kicked =
                schedule_retry_if_eligible(Some(outcome), &shared, &provider, channel_id, reason);
            assert!(!kicked, "{id}");
        }
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.intervention_queue.is_empty());
        assert_eq!(
            std::fs::read(dir.join(format!("{unreadable}.json"))).unwrap(),
            b"{"
        );
    }
}
