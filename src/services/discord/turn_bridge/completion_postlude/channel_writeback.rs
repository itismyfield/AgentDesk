use super::super::super::DiscordSession;
use super::super::memory_lifecycle::TurnEndMemoryPlan;
use crate::services::discord::channel_effects;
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
    let isolated = key_isolated || channel_effects::for_rows(&[Some(inflight)]).suppressed();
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
    (shared, generation): (&crate::services::discord::SharedData, Option<u64>),
) {
    use crate::services::discord::adk_session;
    if let Some(session_key) = provider_session_clear_key(
        channel_effects_suppressed,
        clear_provider_session,
        adk_session_key,
    ) {
        adk_session::clear_provider_session_id(session_key, shared.api_port).await;
    } else if let (Some(session_key), Some(persisted_sid)) =
        (adk_session_key, session_id_to_persist)
    {
        if let (Some(pool), Some(generation)) = (&shared.pg_pool, generation) {
            if let Err(error) = Box::pin(adk_session::save_headless_selector(
                pool,
                (&shared.token_hash, channel_id),
                async {
                    let core = shared.core.lock().await;
                    core.sessions.get(&channel_id).is_some_and(|session| {
                        session.selector_generation == generation
                            && session.session_id.as_deref() == Some(persisted_sid)
                    })
                },
                provider,
                session_key,
                persisted_sid,
                raw_provider_session_id,
            ))
            .await
            {
                tracing::warn!(%error, "headless selector writeback failed");
            }
            return;
        }
        adk_session::save_provider_session_id(
            session_key,
            persisted_sid,
            raw_provider_session_id,
            provider,
            channel_id,
            shared.api_port,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded_channel_session() -> DiscordSession {
        DiscordSession {
            session_id: Some("live-channel-session".to_string()),
            memento_context_loaded: false,
            selector_generation: 0,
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
}
