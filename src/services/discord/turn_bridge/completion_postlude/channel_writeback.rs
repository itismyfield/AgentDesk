//! #4658 F1 and #5464 T5 completion-side channel-effect isolation.
//!
//! The scheduled-snapshot turn START path already cold-starts an isolated
//! session (isolated `session_key`, no channel severance). The COMPLETION path
//! must be isolated too: at turn end `run_completion_postlude` writes the turn's
//! provider `session_id` and its user/assistant history back into the channel's
//! shared in-memory session (`data.sessions[channel_id]`). For a suppressed turn
//! that writeback would leak the snapshot session into the live channel, so the
//! next live user turn would silently RESUME the snapshot session instead of the
//! real conversation (the #4634 bug class, completion side).
//!
//! [`apply_channel_turn_writeback`] performs that writeback for a normal turn
//! and SKIPS every channel-session mutation for a suppressed turn, leaving both
//! `.history` and the provider `session_id` byte-for-byte unchanged.
//!
//! # Isolation invariant (single source of truth)
//!
//! `run_completion_postlude` combines scheduled-snapshot isolation and the per-run
//! pin of a headless routine run with a fresh `ChannelEpisodeScope` decision. A turn whose session key is isolated, whose
//! mailbox is foreign, whose ownership is unprovable, or whose protected request
//! is held or unclassified by the replay policy must produce ZERO
//! channel-scoped side-effects that a LATER LIVE TURN can observe. Every such
//! effect is gated on the combined `channel_effects_suppressed` predicate:
//!   1. sessions-map writeback — provider `session_id` + history into
//!      `data.sessions[channel_id]` (live intake resumes it). Guarded inside
//!      [`apply_channel_turn_writeback`].
//!   2. legacy memento reflect request creation. The Memento backend currently
//!      rejects automatic transcript-derived persistence; the isolation gate
//!      still prevents even constructing the cross-session request.
//!   3. memory capture scheduling. Raw-turn capture is disabled for Memento and
//!      retained only for the file backend.
//!   4. voluntary tool_feedback reminder stash — `store_voluntary_feedback_reminder`
//!      writes a (provider, channel_id) KV that the NEXT live intake takes and
//!      injects into the model prompt (`response_format.rs`). Gated via
//!      [`feedback_reminder_to_stash`].
//!   5. api-friction memory — `record_api_friction_reports` calls
//!      `backend.remember(..)`, landing in the agent's memento memory that a live
//!      turn's recall can surface.
//!   6. turn-end WIP warning stash — a provider/channel KV consumed by next intake.
//!
//! Final session status, watcher resume, turn-start removal, restart-report clear,
//! and mailbox recovery-marker clear use fresh ownership conjuncts at their own
//! effect groups rather than this helper predicate.
//!
//! Turn-OWN or observability-only effects are intentionally NOT gated: transcript,
//! analytics, quality and metric emits (dashboards, never read back into a live
//! prompt), plus identity-guarded inflight lifecycle and queued-turn drain. Provider
//! session clear is destructive state under `adk_session_key`; key separation does
//! not prove ownership for `Foreign`/`Unprovable`, so it uses the combined suppression
//! predicate. Provider session save already requires unsuppressed writeback output.
//!
//! # F-2 (documented limitation, non-blocking)
//!
//! The scheduled-snapshot operand of `channel_effects_suppressed` is RECOMPUTED
//! at completion rather than threading a start-time boolean (which would require a hotfile
//! `turn_bridge/mod.rs` logic change). If `session.channel_name` changes
//! mid-turn — a manual rebind (`recovery_engine/manual_rebind/episode_handoff.rs`)
//! or a `/session` rename (`commands/session.rs`) concurrent with a channel
//! rename — a NORMAL turn's recomputed canonical key could differ from its
//! start-time `adk_session_key` and be wrongly treated as isolated, skipping its
//! channel writeback. The window is extremely narrow and skip-in-rebind is safe
//! (no corruption, only a dropped writeback that self-heals next turn), so it is
//! recorded here, not re-architected.

use super::super::super::DiscordSession;
use super::super::memory_lifecycle::TurnEndMemoryPlan;
use crate::db::session_transcripts::SessionTranscriptEvent;
use crate::services::discord::scheduled_turn;
use crate::services::scheduled_messages::turn_completion::{self, ScheduledTurnOutcome};
use crate::ui::ai_screen::{HistoryItem, HistoryType};

/// A held or unclassified protected request keeps its session and takes no ordinary outcome.
pub(super) async fn replay_withheld(
    shared: &super::super::super::SharedData,
    token: &crate::services::provider::CancelToken,
    inflight: &crate::services::discord::inflight::InflightTurnState,
) -> bool {
    let pool = shared.pg_pool.as_ref();
    !crate::services::discord::replay_policy::ordinary_outcome(pool, token, inflight).await
}

/// Re-admission authorizes only the isolated attempt's own transcript;
/// it grants no channel effects and the postlude also rejects cancelled turns.
/// A scheduled snapshot turn is isolated by its launch mark as well, so a
/// renamed channel or a restart kickoff cannot re-admit its channel writeback.
pub(in crate::services::discord) async fn resolve_completion_scope(
    shared: &std::sync::Arc<super::super::super::SharedData>,
    channel_id: poise::serenity_prelude::ChannelId,
    provider: &crate::services::provider::ProviderKind,
    turn_key: Option<&str>,
    turn_id: &str,
    inflight: &crate::services::discord::inflight::InflightTurnState,
) -> (bool, bool) {
    let canonical =
        super::super::super::adk_session::build_adk_session_key(shared, channel_id, provider, None)
            .await;
    let key_isolated = turn_key.is_some_and(|key| canonical.as_deref() != Some(key));
    completion_scope(shared, channel_id, turn_id, inflight, key_isolated).await
}

#[cfg(unix)]
pub(in crate::services::discord) async fn native_completion_scope(
    shared: &std::sync::Arc<super::super::super::SharedData>,
    channel_id: poise::serenity_prelude::ChannelId,
    turn_id: &str,
    inflight: &crate::services::discord::inflight::InflightTurnState,
) -> (bool, bool) {
    use crate::services::provider::ProviderKind;
    let provider = ProviderKind::Claude;
    let key = inflight.session_key.as_deref();
    if let Some(key) = key
        && let Some(pool) = shared.pg_pool.as_ref()
    {
        // Startup has no channel names yet. Use the durable channel's primary or promoted alias.
        let owned = super::super::super::session_locator::owns_completion_key(
            pool,
            &shared.token_hash,
            &provider,
            channel_id.get(),
            key,
        )
        .await;
        if !matches!(owned, Ok(None)) {
            return completion_scope(
                shared,
                channel_id,
                turn_id,
                inflight,
                !matches!(owned, Ok(Some(true))),
            )
            .await;
        }
    }
    resolve_completion_scope(shared, channel_id, &provider, key, turn_id, inflight).await
}

async fn completion_scope(
    shared: &super::super::super::SharedData,
    channel_id: poise::serenity_prelude::ChannelId,
    turn_id: &str,
    inflight: &crate::services::discord::inflight::InflightTurnState,
    key_isolated: bool,
) -> (bool, bool) {
    let isolated = key_isolated
        || scheduled_turn::channel_effects(shared.pg_pool.as_ref(), &[Some(inflight)])
            .await
            .suppressed();
    let routine = isolated
        && crate::db::session_transcripts::routine_attempt_owns_turn_pg(
            shared.pg_pool.as_ref(),
            turn_id,
            &channel_id.get().to_string(),
        )
        .await;
    (isolated, routine)
}

/// An isolated routine run records only its own transcript, and only when its routine attempt owns
/// the turn, whatever the channel session holds. `None` leaves a shared turn to the channel's plan.
pub(super) fn isolated_run_transcript(
    inflight: &crate::services::discord::inflight::InflightTurnState,
    routine_attempt_owns_turn: bool,
    should_record_final_turn: bool,
) -> Option<bool> {
    inflight
        .routine_presentation
        .isolated_run()
        .then_some(routine_attempt_owns_turn && should_record_final_turn)
}

/// A finished isolated run never resumes its session: its own row is marked ended and removed,
/// so it neither reads as an active turn nor piles up. No other turn's row is ever touched.
pub(super) async fn close_isolated_run_session(
    shared: &super::super::super::SharedData,
    provider: &crate::services::provider::ProviderKind,
    channel_id: poise::serenity_prelude::ChannelId,
    session_key: Option<&str>,
    inflight: &crate::services::discord::inflight::InflightTurnState,
) {
    let Some(session_key) = session_key.filter(|_| inflight.routine_presentation.isolated_run())
    else {
        return;
    };
    crate::services::discord::post_adk_session_status_with_canonical_identity(
        Some(session_key),
        None,
        None,
        "disconnected",
        provider,
        None,
        None,
        None,
        None,
        None,
        Some(channel_id),
        None,
        &shared.token_hash,
        true,
        shared.api_port,
    )
    .await;
    if let Err(error) = super::super::super::internal_api::delete_session(session_key).await {
        tracing::warn!(channel_id = channel_id.get(), %error, "isolated run session row not removed");
    }
}

/// What this completion proved about its turn, for the scheduled delivery.
pub(in crate::services::discord::turn_bridge) struct ScheduledCompletion<'a> {
    /// The final answer was committed and recorded (not cancelled).
    pub(in crate::services::discord::turn_bridge) answer_committed: bool,
    pub(in crate::services::discord::turn_bridge) empty_response: bool,
    pub(in crate::services::discord::turn_bridge) full_response: &'a str,
    pub(in crate::services::discord::turn_bridge) transcript_events: &'a [SessionTranscriptEvent],
    pub(in crate::services::discord::turn_bridge) provider_failure: bool,
}

impl ScheduledCompletion<'_> {
    /// The outcome mirrored with the delivery commit wins, so this completion and a
    /// restart recovery of the same row settle identically.
    fn outcome(
        &self,
        inflight: &crate::services::discord::inflight::InflightTurnState,
    ) -> Option<ScheduledTurnOutcome> {
        if self.empty_response {
            return Some(ScheduledTurnOutcome::EmptyResponse);
        }
        if !self.answer_committed {
            return inflight
                .scheduled
                .outcome()
                .filter(|_| !inflight.terminal_delivery_committed);
        }
        inflight.scheduled.outcome().or_else(|| {
            turn_completion::classify(
                self.full_response,
                turn_completion::terminal_error_event(self.transcript_events),
                self.provider_failure,
            )
        })
    }
}

/// Settle this turn's scheduled delivery before the inflight row is
/// dropped. A cancelled or replay-withheld turn takes no ordinary outcome.
pub(in crate::services::discord::turn_bridge) async fn record_scheduled_completion(
    shared: &super::super::super::SharedData,
    token: &crate::services::provider::CancelToken,
    inflight: &crate::services::discord::inflight::InflightTurnState,
    completion: ScheduledCompletion<'_>,
) {
    if !inflight.scheduled.may_settle()
        || super::super::should_suppress_headless_delivery_for_cancel(Some(token))
    {
        return;
    }
    let Some(outcome) = completion.outcome(inflight) else {
        return;
    };
    if replay_withheld(shared, token, inflight).await {
        return;
    }
    scheduled_turn::settle(shared.pg_pool.as_ref(), inflight, Some(outcome)).await;
}

/// Outcome of the end-of-turn channel-session writeback.
pub(in crate::services::discord::turn_bridge) struct ChannelTurnWriteback {
    /// Provider `session_id` to persist to the DB under the turn's own
    /// `session_key`. `None` when the writeback was skipped (suppressed turn) or
    /// the session held no id.
    pub(in crate::services::discord::turn_bridge) session_id_to_persist: Option<String>,
    /// Whether this turn's transcript should be persisted.
    pub(in crate::services::discord::turn_bridge) persist_transcript: bool,
}

/// Apply the end-of-turn writeback to the channel's shared live session.
///
/// For a normal turn this pushes the user/assistant turn into `session.history`
/// and restores (or clears) the provider `session_id`, exactly as the inline
/// block did before extraction.
///
/// When `channel_effects_suppressed` is `true` — because the session key is
/// isolated or fresh mailbox ownership is foreign/unprovable — the channel
/// session MUST be left completely unchanged. Every mutation is skipped so the
/// turn can never leak its provider `session_id` or text into a live conversation
/// it does not own.
pub(in crate::services::discord::turn_bridge) fn apply_channel_turn_writeback(
    session: &mut DiscordSession,
    channel_effects_suppressed: bool,
    routine_attempt_owns_turn: bool,
    plan: &TurnEndMemoryPlan,
    user_text: &str,
    full_response: &str,
    new_session_id: Option<&str>,
) -> ChannelTurnWriteback {
    // #4658 F1 isolation guard: a suppressed turn never touches the channel
    // session. Removing this early return re-introduces the completion-side
    // leak (covered by `scheduled_snapshot_turn_leaves_channel_session_untouched`).
    if channel_effects_suppressed {
        return ChannelTurnWriteback {
            session_id_to_persist: None,
            persist_transcript: routine_attempt_owns_turn && plan.persist_transcript,
        };
    }

    let mut persist_transcript = false;
    if plan.persist_transcript {
        session.history.push(HistoryItem {
            item_type: HistoryType::User,
            content: user_text.to_string(),
        });
        session.history.push(HistoryItem {
            item_type: HistoryType::Assistant,
            content: full_response.to_string(),
        });
        persist_transcript = true;
    }
    if plan.clear_provider_session {
        session.clear_provider_session();
    } else if let Some(sid) = new_session_id {
        session.restore_provider_session(Some(sid.to_string()));
    }
    ChannelTurnWriteback {
        session_id_to_persist: session.session_id.clone(),
        persist_transcript,
    }
}

/// Select the provider session key only when this completion owns channel effects
/// and the turn-end memory plan requests a destructive provider-session clear.
pub(in crate::services::discord::turn_bridge) fn provider_session_clear_key<'a>(
    channel_effects_suppressed: bool,
    clear_provider_session: bool,
    session_key: Option<&'a str>,
) -> Option<&'a str> {
    (!channel_effects_suppressed && clear_provider_session)
        .then_some(session_key)
        .flatten()
}

/// Persist or clear provider session_id in DB so fresh-session transitions
/// survive dcserver restarts and idle cleanup.
pub(in crate::services::discord::turn_bridge) async fn persist_provider_session(
    channel_effects_suppressed: bool,
    clear_provider_session: bool,
    adk_session_key: Option<&str>,
    (session_id_to_persist, raw_provider_session_id): (Option<&str>, Option<&str>),
    provider: &crate::services::provider::ProviderKind,
    channel_id: crate::services::discord::ChannelId,
    api_port: u16,
) {
    use crate::services::discord::adk_session;
    if let Some(session_key) = provider_session_clear_key(
        channel_effects_suppressed,
        clear_provider_session,
        adk_session_key,
    ) {
        adk_session::clear_provider_session_id(session_key, api_port).await;
    } else if let (Some(session_key), Some(persisted_sid)) =
        (adk_session_key, session_id_to_persist)
    {
        adk_session::save_provider_session_id(
            session_key,
            persisted_sid,
            raw_provider_session_id,
            provider,
            channel_id,
            api_port,
        )
        .await;
    }
}

/// #4658 F1: gate the voluntary tool_feedback reminder stash on channel
/// ownership. `store_voluntary_feedback_reminder` writes a (provider,
/// channel_id) KV that the NEXT live intake takes and injects into the model
/// prompt (`response_format.rs`), so a scheduled-snapshot turn stashing a
/// reminder would leak its recall/feedback output into the live conversation's
/// next turn (same F1-invariant class as the sessions-map writeback).
///
/// Returns the reminder to stash ONLY for a channel-owning turn; a suppressed turn
/// (`channel_effects_suppressed`) yields `None` so nothing is written to the shared
/// channel KV.
pub(in crate::services::discord::turn_bridge) fn feedback_reminder_to_stash(
    channel_effects_suppressed: bool,
    reminder: Option<String>,
) -> Option<String> {
    // #4658 F1 isolation guard: removing this early return re-introduces the
    // completion-side reminder leak (covered by
    // `scheduled_snapshot_turn_does_not_stash_feedback_reminder`).
    if channel_effects_suppressed {
        return None;
    }
    reminder
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded_channel_session() -> DiscordSession {
        DiscordSession {
            session_id: Some("live-channel-session".to_string()),
            memento_context_loaded: false,
            memento_reflected: false,
            current_path: None,
            history: vec![
                HistoryItem {
                    item_type: HistoryType::User,
                    content: "live-u1".to_string(),
                },
                HistoryItem {
                    item_type: HistoryType::Assistant,
                    content: "live-a1".to_string(),
                },
            ],
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(42),
            channel_name: Some("live-channel".to_string()),
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: 0,
        }
    }

    fn persist_plan() -> TurnEndMemoryPlan {
        TurnEndMemoryPlan {
            session_end_reason: None,
            clear_provider_session: false,
            persist_transcript: true,
            analyze_recall_feedback: false,
            spawn_capture: false,
        }
    }

    fn history_snapshot(session: &DiscordSession) -> Vec<(HistoryType, String)> {
        session
            .history
            .iter()
            .map(|item| (item.item_type, item.content.clone()))
            .collect()
    }

    #[test]
    fn an_isolated_run_decides_its_transcript_without_the_channel_session() {
        let shared_row = crate::services::discord::inflight::InflightTurnState::new(
            crate::services::provider::ProviderKind::Claude,
            8_117_401,
            None,
            7,
            1,
            2,
            "routine prompt".to_string(),
            None,
            None,
            None,
            None,
            0,
        );
        let mut isolated_row = shared_row.clone();
        isolated_row.routine_presentation = isolated_row.routine_presentation.isolate_run();
        for (owns, record, persist) in [
            (true, true, true),
            (true, false, false),
            (false, true, false),
            (false, false, false),
        ] {
            // A shared turn is left to the channel session's own plan.
            assert_eq!(isolated_run_transcript(&shared_row, owns, record), None);
            assert_eq!(
                isolated_run_transcript(&isolated_row, owns, record),
                Some(persist)
            );
        }
    }

    #[test]
    fn sa2_suppressed_transcript_requires_attempt_and_plan() {
        for routine in [false, true] {
            for persist in [false, true] {
                let mut session = seeded_channel_session();
                let before = session.clone();
                let mut plan = persist_plan();
                plan.persist_transcript = persist;
                plan.clear_provider_session = true;
                let outcome = apply_channel_turn_writeback(
                    &mut session,
                    true,
                    routine,
                    &plan,
                    "격리",
                    "NO_REPLY",
                    Some("foreign"),
                );
                assert_eq!(outcome.persist_transcript, routine && persist);
                assert_eq!(outcome.session_id_to_persist, None);
                assert_eq!(history_snapshot(&session), history_snapshot(&before));
                assert_eq!(session.session_id, before.session_id);
            }
        }
    }

    /// Mutation proof: a scheduled-snapshot turn (isolated session key) must
    /// leave the channel's live in-memory session byte-for-byte unchanged.
    /// Deleting the isolation guard in `apply_channel_turn_writeback` makes this
    /// FAIL on the `session_id` / history assertions (not a compile error).
    #[tokio::test]
    async fn scheduled_snapshot_turn_leaves_channel_session_untouched() {
        let mut session = seeded_channel_session();
        let before_session_id = session.session_id.clone();
        let before_history = history_snapshot(&session);

        let outcome = apply_channel_turn_writeback(
            &mut session,
            true, // isolated scheduled-snapshot turn
            false,
            &persist_plan(),
            "snapshot-turn-user",
            "snapshot-turn-assistant",
            Some("snapshot-provider-session"),
        );

        assert_eq!(
            session.session_id, before_session_id,
            "suppressed turn must not overwrite the channel's provider session_id"
        );
        assert_eq!(
            history_snapshot(&session),
            before_history,
            "suppressed turn must not append its turn text to the channel history"
        );
        assert!(
            !outcome.persist_transcript,
            "suppressed turn must not drive channel-session transcript persistence"
        );
        assert_eq!(
            outcome.session_id_to_persist, None,
            "suppressed turn must not persist a session_id read from the channel session"
        );
    }

    #[test]
    fn foreign_completion_cannot_select_provider_session_clear() {
        assert_eq!(
            provider_session_clear_key(true, true, Some("host:live-channel")),
            None,
            "Foreign/Unprovable completion must not call clear_provider_session_id"
        );
        assert_eq!(
            provider_session_clear_key(false, true, Some("host:live-channel")),
            Some("host:live-channel")
        );
        assert_eq!(
            provider_session_clear_key(false, false, Some("host:live-channel")),
            None
        );
    }

    /// Mutation proof (F-1): a scheduled-snapshot turn must NOT stash a
    /// voluntary tool_feedback reminder into the channel-scoped KV — otherwise
    /// the next live intake would inject it into the live prompt. Deleting the
    /// isolation guard in `feedback_reminder_to_stash` makes this FAIL on the
    /// `is_none()` assertion (not a compile error).
    #[test]
    fn scheduled_snapshot_turn_does_not_stash_feedback_reminder() {
        let reminder = Some("please leave tool_feedback for your recall".to_string());

        let stashed = feedback_reminder_to_stash(true, reminder.clone());
        assert!(
            stashed.is_none(),
            "suppressed turn must not stash a feedback reminder into the channel KV"
        );

        // A normal (channel-owning) turn still stashes so live coverage stays.
        let stashed_normal = feedback_reminder_to_stash(false, reminder.clone());
        assert_eq!(
            stashed_normal, reminder,
            "normal turn must still stash the feedback reminder for next-turn injection"
        );
    }

    /// Guardrail: a normal turn still writes back into the channel session so
    /// the isolation guard cannot silently suppress the live path.
    #[tokio::test]
    async fn normal_turn_writes_back_into_channel_session() {
        let mut session = seeded_channel_session();

        let outcome = apply_channel_turn_writeback(
            &mut session,
            false, // normal live turn
            false,
            &persist_plan(),
            "live-u2",
            "live-a2",
            Some("new-provider-session"),
        );

        assert_eq!(
            session.session_id.as_deref(),
            Some("new-provider-session"),
            "normal turn must restore the fresh provider session_id"
        );
        assert_eq!(
            session.history.len(),
            4,
            "normal turn must append the user+assistant pair to channel history"
        );
        assert!(outcome.persist_transcript);
        assert_eq!(
            outcome.session_id_to_persist.as_deref(),
            Some("new-provider-session")
        );
    }

    #[tokio::test]
    async fn retired_long_body_outcome_lost_to_db_outage_is_recorded_by_postlude_pg() {
        use crate::services::discord::scheduled_turn::{ScheduledTurnMark, settle, settle_retired};
        use crate::services::scheduled_messages::turn_completion::tests::{
            launch_agent_delivery, stored_outcome,
        };
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let turn = "retired-long-turn";
        launch_agent_delivery(&pool, "retired-long", turn, false, "push_raw").await;
        let outage = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://agentdesk@127.0.0.1:1/unreachable")
            .unwrap();
        let body = "x".repeat(crate::domain::message_split::DISCORD_MSG_LIMIT + 10);
        let mut inflight = crate::services::discord::inflight::InflightTurnState::new(
            crate::services::provider::ProviderKind::Claude,
            51,
            None,
            7,
            52,
            53,
            "scheduled prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        inflight.scheduled = ScheduledTurnMark::Scheduled {
            turn_id: turn.into(),
            isolated: false,
            outcome: None,
        };
        inflight.full_response = body.clone();
        settle_retired(
            Some(&outage),
            &mut inflight,
            ScheduledTurnOutcome::EmptyResponse,
        )
        .await;
        let completion = ScheduledCompletion {
            answer_committed: false,
            empty_response: false,
            full_response: &body,
            transcript_events: &[],
            provider_failure: false,
        };
        settle(Some(&pool), &inflight, completion.outcome(&inflight)).await;
        assert_eq!(
            stored_outcome(&pool, turn).await.as_deref(),
            Some("empty_response")
        );
        pool.close().await;
        db.drop().await;
    }
}
