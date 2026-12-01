//! DL `turn_bridge` 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[cfg(unix)]
#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests/background_child_ordering_tests.rs"]
mod background_child_ordering_tests;

#[cfg(unix)]
#[path = "turn_bridge/before_start_stop_tests.rs"]
pub(super) mod before_start_stop_tests;

#[path = "turn_bridge/entry_abort_mailbox_tests.rs"]
mod entry_abort_mailbox_tests;

#[path = "turn_bridge/headless_delivery/production_seam_tests.rs"]
mod production_seam_tests;

#[path = "turn_bridge/tmux_runtime/stop_host_tests.rs"]
mod stop_host_tests;

#[cfg(unix)]
#[path = "turn_bridge/runtime_handoff_loop/codex_replacement_tests.rs"]
mod codex_replacement_tests;

#[cfg(unix)]
#[path = "turn_bridge/runtime_handoff_loop/thread_follow_up_claim_tests.rs"]
mod thread_follow_up_claim_tests;

#[cfg(unix)]
#[path = "turn_bridge/tmux_runtime/codex_stop_delivery_tests.rs"]
mod codex_stop_delivery_tests;

#[path = "turn_bridge/stream_tick/footer_retirement_raw_history_tests.rs"]
mod footer_retirement_raw_history_tests;

#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/settled_delivery_tests.rs"]
mod settled_delivery_tests;

#[cfg(unix)]
#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests/o_after_done_chain_tests.rs"]
mod o_after_done_chain_tests;

#[cfg(unix)]
#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests/o_stream_regression_tests.rs"]
mod o_stream_regression_tests;

#[cfg(unix)]
#[path = "turn_bridge/tmux_runtime/herdr_stop_pane_tests.rs"]
mod herdr_stop_pane_tests;

#[cfg(test)]
#[cfg(unix)]
mod followup_draft_kickoff_tests {
    use std::sync::Arc;

    use poise::serenity_prelude::{ChannelId, MessageId};

    use crate::services::discord::busy_followup_retry_store::draft_release_watch::draft_release_watches;
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::turn_bridge::followup_requeue::draft_release::DRAFT_RELEASE_POLL;
    use crate::services::discord::turn_bridge::followup_requeue::{
        BusyAttempt, requeue_claude_tui_followup_pre_submit_timeout,
    };
    use crate::services::provider::ProviderKind;

    /// A failed attempt that cost no bridge time.
    fn attempt(turn_id: &str) -> BusyAttempt<'_> {
        BusyAttempt {
            turn_id,
            cost: std::time::Duration::ZERO,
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

    /// An idle Claude pane: `status` above the composer box, an empty composer, the bypass footer.
    fn idle_pane(status: &str) -> String {
        idle_pane_with(status, "\u{276f}\u{a0}")
    }

    /// An idle Claude pane whose composer shows `row`.
    fn idle_pane_with(status: &str, row: &str) -> String {
        let border = "\u{2500}".repeat(60);
        let footer = "  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)";
        format!("\u{23fa} Done.\n\n{status}\n{border}\n{row}\n{border}\n{footer}\n")
    }

    /// The real follow-up submit over a scripted pane; returns its result and the pane writes.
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

    /// Each input a kickoff dispatched, with its pane writes, in order.
    type Dispatched = Arc<std::sync::Mutex<Vec<(MessageId, Vec<String>)>>>;

    /// One automatic dispatch per kickoff: the next eligible input leaves the queue and goes through
    /// the real follow-up submit over a scripted pane.
    fn dispatch_on_kickoff(
        channel_id: ChannelId,
        session: String,
        pane: String,
    ) -> (
        Dispatched,
        crate::services::discord::queue_io::IdleQueueKickHookResetForTests,
    ) {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = sent.clone();
        let hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(
            Arc::new(move |shared, provider, channel, _reason| {
                let (record, session, pane) = (record.clone(), session.clone(), pane.clone());
                Box::pin(async move {
                    if channel != channel_id {
                        return None;
                    }
                    let taken = crate::services::discord::mailbox_take_next_automatic_intervention(
                        &shared, &provider, channel,
                    )
                    .await;
                    let started = taken.intervention.is_some();
                    if let Some(input) = taken.intervention {
                        let (ended, writes) = submit_follow_up(&session, &pane, &input.text);
                        assert_eq!(ended, Ok(()));
                        record.lock().unwrap().push((input.message_id, writes));
                        let lease = taken.dispatch_lease.expect("automatic dequeue lease");
                        crate::services::discord::mailbox_abandon_unclaimed_dispatch_after_success(
                            &shared,
                            &provider,
                            channel,
                            input.message_id,
                            lease,
                        )
                        .await;
                    }
                    Some(crate::services::discord::IdleQueueKickoffChannelOutcome { started })
                })
            }),
        );
        (sent, hook)
    }

    /// A draft-held input is watched from its first retry. Its attempts' cost reaches the cap, and
    /// the watch alone, reading the pane, lifts it; it is sent once and leaves the queue.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_held_input_capped_while_queued_is_sent_once_after_the_watch_sees_the_draft_gone() {
        use crate::services::claude_tui::composer_lock::{DraftGuard, draft_guarded, guard_draft};
        use crate::services::claude_tui::host_input::FakeDraftPane;
        use crate::services::discord::busy_followup_retry_store as retries;
        use crate::services::discord::queue_dispatch::{
            AutomaticQueueProgression, automatic_progression,
        };
        let temp = tempfile::tempdir().expect("temp runtime root");
        let _root = crate::config::set_agentdesk_root_for_test(temp.path());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_005_845_101);
        let held_id = MessageId::new(100_000_005_845_102);
        let busy_id = MessageId::new(100_000_005_845_103);
        let session = format!("draft-watch-{}", uuid::Uuid::new_v4().simple());
        let dir = tempfile::tempdir().expect("transcript dir");
        let idle = dir.path().join("idle.jsonl");
        let turn = r#"{"type":"system","subtype":"turn_duration","sessionId":"s"}"#;
        std::fs::write(&idle, format!("{turn}\n")).expect("idle transcript");
        bind_watch_session(&session, &idle);
        let t0 = 1_800_000_000_000;
        retries::set_clock_for_tests(Some(t0));
        // Rows Claude Code 2.1.292 draws: the draft stashed, back in the composer, then the idle
        // placeholder once the person sent it.
        let stashed = idle_pane(&format!("{:>58}", "\u{203a} stashed"));
        let drafted = idle_pane_with("", "\x1b[39m\u{276f}\u{a0}human draft A");
        let placeholder = "\x1b[39m\u{276f}\u{a0}\x1b[2mTry \"refactor <filepath>\"\x1b[0m";
        let recovered = idle_pane_with("", placeholder);
        guard_draft(&session, DraftGuard::RecoveryRequired);
        let pane = FakeDraftPane::new(&session);
        pane.show(&stashed);

        // An ordinary busy input on the same channel already sits at its cap.
        let mut busy = inflight(channel_id, busy_id);
        busy.tmux_session_name = Some(format!("{session}-busy"));
        busy.user_text = "busy follow-up".to_string();
        for _ in 1..retries::MAX_BUSY_RETRY_COUNT {
            retries::record_busy_retry(&provider, channel_id.get(), busy_id.get(), 9)
                .expect("seed busy budget");
        }
        let requeue = |state: InflightTurnState, turn: &'static str| {
            let shared = shared.clone();
            let provider = provider.clone();
            async move {
                requeue_claude_tui_followup_pre_submit_timeout(
                    &shared,
                    &provider,
                    channel_id,
                    &state,
                    None,
                    None,
                    attempt(turn),
                )
                .await
            }
        };
        assert!(requeue(busy, "turn-busy-cap").await.retry_capped);

        // The held input is refused twice; the second attempt spends the 300s budget, and the
        // second watch request is a no-op.
        let mut held = inflight(channel_id, held_id);
        held.tmux_session_name = Some(session.clone());
        for (turn_id, secs) in [("turn-held-1", 0), ("turn-held-2", 300)] {
            let cost = std::time::Duration::from_secs(secs);
            let outcome = requeue_claude_tui_followup_pre_submit_timeout(
                &shared,
                &provider,
                channel_id,
                &held,
                None,
                None,
                BusyAttempt { turn_id, cost },
            )
            .await;
            assert!(outcome.requeued, "{turn_id}");
            assert!(
                !outcome.retry_capped && outcome.preparation_held,
                "{turn_id}"
            );
        }
        let watch = (channel_id.get(), session.clone());
        assert!(draft_release_watches().contains(&watch));
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        let blocked = AutomaticQueueProgression::BlockedByUnreadableRetryState;
        let progression = automatic_progression(&shared, &provider, channel_id, &snapshot);
        assert_eq!(progression, blocked);

        let (sent, _hook) = dispatch_on_kickoff(channel_id, session.clone(), idle_pane(""));
        let backlog = || {
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let poll = DRAFT_RELEASE_POLL + std::time::Duration::from_millis(1);
        // The watch reads the pane itself: still stashed, then the person's text back in place.
        for shown in [&stashed, &stashed, &drafted, &drafted] {
            pane.show(shown);
            let reads = pane.draft_reads();
            tokio::time::sleep(poll).await;
            assert_eq!(pane.draft_reads(), reads + 1, "one watch read the pane");
            assert!(draft_release_watches().contains(&watch));
            assert!(draft_guarded(&session));
            assert_eq!(backlog(), 0);
        }
        pane.show(&recovered);
        tokio::time::sleep(poll).await;
        assert!(!draft_release_watches().contains(&watch));
        assert!(!draft_guarded(&session));
        let held_retry = retries::load(&provider, channel_id.get(), held_id.get()).expect("held");
        let spent = (held_retry.busy_retry_count, held_retry.active_retry_ms);
        assert_eq!(
            (spent, held_retry.capped, held_retry.draft_hold),
            ((0, 0), false, false)
        );
        assert!(retries::is_capped(
            &provider,
            channel_id.get(),
            busy_id.get()
        ));
        assert_eq!(backlog(), 1, "the lifted protection kicks the queue once");

        // The kickoff dispatches the held input once; later polls and the backstop add nothing.
        tokio::time::sleep(std::time::Duration::from_secs(60 * 10)).await;
        let submit = vec!["load".to_string(), "paste".to_string(), "Enter".to_string()];
        assert_eq!(*sent.lock().unwrap(), vec![(held_id, submit)]);
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        let queued: Vec<_> = snapshot
            .intervention_queue
            .iter()
            .map(|i| i.message_id)
            .collect();
        assert_eq!(queued, vec![busy_id]);
        retries::set_clock_for_tests(None);
        crate::services::tui_prompt_dedupe::remove_discord_originated_prompt(
            "claude",
            &session,
            "queued follow-up",
        );
    }
}

#[path = "turn_bridge/finalize_epilogue/r1_transition_busy_tests.rs"]
mod r1_transition_busy_tests;
