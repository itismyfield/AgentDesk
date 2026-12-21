//! Create-time refusal when another turn's durable inflight row holds the channel. Each turn
//! mints a fresh nonce, so that row would abort this turn's bridge at entry and drop the prompt.

use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::HeadlessTurnStartError;
use crate::services::discord::inflight::{CreateNewInflightError, InflightTurnState};
use crate::services::discord::live_bridge::defer_unstarted_turn;
use crate::services::discord::{SharedData, receipt_settle};
use crate::services::provider::{CancelToken, ProviderKind};

fn legacy_conflict(created: &Result<(), CreateNewInflightError>, channel: u64) -> bool {
    matches!(created, Err(CreateNewInflightError::AlreadyExists))
        && !crate::services::tui_o::cutover::owns_output(channel)
}

/// Logs the create outcome; true when another turn's durable row holds the channel.
fn held_by_another_turn(
    created: Result<(), CreateNewInflightError>,
    provider: &ProviderKind,
    state: &InflightTurnState,
) -> bool {
    if !legacy_conflict(&created, state.channel_id) {
        super::intake_turn::inflight_create_log::log_create_new_inflight_outcome(
            created, provider, state,
        );
        return false;
    }
    tracing::warn!(
        provider = %provider.as_str(),
        channel_id = state.channel_id,
        user_msg_id = state.user_msg_id,
        "turn start refused: another turn's durable inflight row holds the channel"
    );
    true
}

#[derive(Debug)]
pub(super) enum Headless<T> {
    Proceed(T),
    Queued,
}

pub(super) async fn admit_headless(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    cancel_token: &Arc<CancelToken>,
    mut created: Result<(), CreateNewInflightError>,
    http_input: bool,
) -> Result<Headless<bool>, HeadlessTurnStartError> {
    if legacy_conflict(&created, state.channel_id)
        && receipt_settle::settle_marked_row(shared, provider, state.channel_id).await
    {
        created = crate::services::discord::inflight::save_inflight_state_create_new(state);
    }
    if http_input && let Err(CreateNewInflightError::Internal(error)) = &created {
        crate::services::discord::mailbox_finish::unwind_unstarted_turn(
            shared,
            ChannelId::new(state.channel_id),
            cancel_token,
        )
        .await;
        return Err(HeadlessTurnStartError::Internal(error.clone()));
    }
    let saved = created.is_ok();
    if !held_by_another_turn(created, provider, state) {
        if !saved && state.agy_imessage_source_sha256.is_some() {
            crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                shared,
                ChannelId::new(state.channel_id),
                cancel_token,
            )
            .await;
            return Err(HeadlessTurnStartError::Internal(
                "agy iMessage inflight not persisted".into(),
            ));
        }
        return Ok(Headless::Proceed(saved));
    }
    if http_input {
        defer_foreign(shared, provider, state, cancel_token)
            .await
            .map_err(HeadlessTurnStartError::Internal)?;
        return Ok(Headless::Queued);
    }
    let channel = ChannelId::new(state.channel_id);
    crate::services::discord::mailbox_finish::unwind_unstarted_turn(shared, channel, cancel_token)
        .await;
    Err(HeadlessTurnStartError::Conflict(format!(
        "another turn's durable inflight row holds channel {}",
        state.channel_id
    )))
}

/// Intake turn: a marked row is recorded and removed, then `create` runs once more under the claim.
/// A foreign row releases the claim and front-requeues the prompt. `Ok(false)` stops before spawn.
pub(super) async fn admit(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &mut InflightTurnState,
    cancel_token: &Arc<CancelToken>,
    mut create: impl FnMut(&mut InflightTurnState) -> Result<(), CreateNewInflightError>,
) -> Result<bool, String> {
    let mut created = create(state);
    if legacy_conflict(&created, state.channel_id)
        && receipt_settle::settle_marked_row(shared, provider, state.channel_id).await
    {
        created = create(state);
    }
    if !held_by_another_turn(created, provider, state) {
        return Ok(true);
    }
    defer_foreign(shared, provider, state, cancel_token).await?;
    Ok(false)
}

async fn defer_foreign(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    cancel_token: &Arc<CancelToken>,
) -> Result<(), String> {
    let reason = "foreign_row_start_deferred";
    if defer_unstarted_turn(shared, provider, state, cancel_token, true, reason).await {
        crate::services::discord::live_bridge::wake_after_foreign_row(
            shared,
            provider,
            ChannelId::new(state.channel_id),
        );
        crate::services::agent_recovery::recovery_wakeup(provider).notify_one();
        return Ok(());
    }
    Err(format!(
        "another turn's durable inflight row holds channel {}; retry enqueue refused",
        state.channel_id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::{
        idle_queue_take_next_soft_if_ready, inflight, mailbox_enqueue_intervention,
        mailbox_snapshot, mailbox_try_start_turn,
    };
    use crate::services::turn_orchestrator::{
        Intervention, InterventionMode, SourceMessageQueuedGeneration,
    };
    use poise::serenity_prelude::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    const PROMPT: &str = "iMessage: are you there?";

    async fn promote_and_admit(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        message: MessageId,
        sources: &[MessageId],
        retry: MessageId,
        text: &str,
    ) -> (Arc<CancelToken>, Result<bool, String>) {
        let create =
            |state: &mut InflightTurnState| inflight::save_inflight_state_create_new(state);
        promote_and_admit_with(shared, (channel, message), sources, retry, text, create).await
    }

    /// The kickoff's dequeue, then what intake does from its claim to the row create verdict.
    async fn promote_and_admit_with(
        shared: &Arc<SharedData>,
        (channel, message): (ChannelId, MessageId),
        sources: &[MessageId],
        retry: MessageId,
        text: &str,
        create: impl FnMut(&mut InflightTurnState) -> Result<(), CreateNewInflightError>,
    ) -> (Arc<CancelToken>, Result<bool, String>) {
        let provider = shared.provider.clone();
        let taken = idle_queue_take_next_soft_if_ready(shared, &provider, channel).await;
        let (item, _, _lease) = taken.into_intervention().expect("queued head");
        assert_eq!(item.message_id, message);
        let token = Arc::new(CancelToken::new());
        assert!(
            mailbox_try_start_turn(shared, channel, token.clone(), UserId::new(7), message).await
        );
        let mut state = InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            7,
            message.get(),
            0,
            text.to_string(),
            None,
            None,
            None,
            None,
            0,
        );
        state.turn_nonce = token.turn_nonce().map(str::to_owned);
        state.source_message_ids = sources.iter().map(|id| id.get()).collect();
        state.busy_followup_retry_user_msg_id = retry.get();
        state.set_followup_requeue_context(None, false, false, Vec::new(), true);
        let verdict = admit(shared, &provider, &mut state, &token, create).await;
        (token, verdict)
    }

    /// The intervention deliver queues, or a merged head carrying every absorbed id.
    fn queued(message: MessageId, sources: &[MessageId]) -> Intervention {
        let generation = crate::services::discord::runtime_store::process_generation();
        Intervention {
            author_id: UserId::new(7),
            author_is_bot: false,
            message_id: message,
            queued_generation: generation,
            source_message_ids: sources.to_vec(),
            source_message_queued_generations: sources
                .iter()
                .map(|id| SourceMessageQueuedGeneration::user_instruction(*id, generation))
                .collect(),
            source_text_segments: Vec::new(),
            text: PROMPT.to_string(),
            mode: InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn queued_ids(queue: &[Intervention]) -> Vec<u64> {
        queue.iter().map(|item| item.message_id.get()).collect()
    }

    #[tokio::test]
    async fn owned_headless_start_survives_restart_with_a_foreign_row() {
        use crate::services::discord::{router::turn_start, runtime_store};
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _birth = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(6_245_311);
        let _owner = crate::services::tui_o::cutover::test_override::force_channels(&[(
            channel.get(),
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )]);
        let provider = ProviderKind::Claude;
        crate::services::discord::health::seed_external_turn_row_for_tests(
            &provider,
            channel.get(),
        );
        let _restart = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let reservation = turn_start::reserve_headless_turn();
        let (_transition, token) = turn_start::claim_reserved_headless_turn(
            &shared,
            channel,
            UserId::new(7),
            &reservation,
            (provider.clone(), None),
            None,
        )
        .await
        .unwrap();
        let mut state = InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            7,
            reservation.user_msg_id().get(),
            0,
            PROMPT.into(),
            None,
            None,
            None,
            None,
            0,
        );
        state.turn_nonce = token.turn_nonce().map(str::to_owned);
        let created = inflight::save_inflight_state_create_new(&state);
        let result = admit_headless(&shared, &provider, &state, &token, created, true).await;
        assert!(
            result.is_ok(),
            "headless start refused after restart: {result:?}"
        );
        assert_eq!(
            mailbox_snapshot(&shared, channel)
                .await
                .active_user_message_id,
            Some(reservation.user_msg_id())
        );
        let original = inflight::load_inflight_state_read_only(&provider, channel.get()).unwrap();
        assert_eq!(original.turn_source, inflight::TurnSource::ExternalInput);
    }

    #[tokio::test]
    async fn owned_turn_keeps_its_claim_without_replacing_or_requeueing_a_foreign_row() {
        use crate::services::discord::runtime_store;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _birth = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(6_245_309);
        let message = MessageId::new(6_245_310);
        let _owner = crate::services::tui_o::cutover::test_override::force_channels(&[(
            channel.get(),
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )]);
        crate::services::discord::health::seed_external_turn_row_for_tests(
            &ProviderKind::Claude,
            channel.get(),
        );
        let _restart = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = &shared.provider;
        let enqueue =
            mailbox_enqueue_intervention(&shared, provider, channel, queued(message, &[message]))
                .await;
        assert!(enqueue.enqueued);
        let (token, start) =
            promote_and_admit(&shared, channel, message, &[message], message, PROMPT).await;
        assert_eq!(start, Ok(true));
        let mailbox = mailbox_snapshot(&shared, channel).await;
        assert!(mailbox.intervention_queue.is_empty());
        assert!(
            mailbox
                .cancel_token
                .as_ref()
                .is_some_and(|held| Arc::ptr_eq(held, &token))
        );
        let original = inflight::load_inflight_state_read_only(provider, channel.get()).unwrap();
        assert_eq!(original.turn_source, inflight::TurnSource::ExternalInput);
    }

    #[tokio::test]
    async fn an_external_row_requeues_the_promoted_input_and_starts_it_once_after_clear() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = shared.provider.clone();
        let channel = ChannelId::new(6_245_301);
        let message = MessageId::new(6_245_302);
        crate::services::discord::health::seed_external_turn_row_for_tests(
            &provider,
            channel.get(),
        );
        let enqueued =
            crate::services::discord::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
                mailbox_enqueue_intervention(
                    &shared,
                    &provider,
                    channel,
                    queued(message, &[message]),
                ),
            )
            .await;
        assert!(enqueued.enqueued);

        let (kicks, _hook) = {
            let kicks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = kicks.clone();
            let hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(
                Arc::new(move |_, _, candidate, _| {
                    let seen = seen.clone();
                    Box::pin(async move {
                        if candidate == channel {
                            seen.fetch_add(1, Ordering::SeqCst);
                        }
                        None
                    })
                }),
            );
            (kicks, hook)
        };
        // The kickoff promotes it while the external row is still on disk.
        let (token, verdict) =
            promote_and_admit(&shared, channel, message, &[message], message, PROMPT).await;
        let snapshot = mailbox_snapshot(&shared, channel).await;
        let row = inflight::load_inflight_state_read_only(&provider, channel.get());
        assert_eq!(
            (
                verdict,
                snapshot.cancel_token.is_none(),
                token.cancelled.load(Ordering::Relaxed),
                queued_ids(&snapshot.intervention_queue),
                snapshot
                    .intervention_queue
                    .first()
                    .map(|item| item.text.clone()),
                row.map(|row| (row.user_msg_id, row.turn_source)),
            ),
            (
                Ok(false),
                true,
                true,
                vec![message.get()],
                Some(PROMPT.to_string()),
                Some((0, inflight::TurnSource::ExternalInput)),
            ),
            "no spawn, claim released, prompt requeued once, external row kept"
        );

        // After the external row clears, the same prompt starts exactly once.
        {
            tokio::task::yield_now().await;
            assert_eq!(kicks.load(Ordering::SeqCst), 0);
        }
        assert!(inflight::clear_inflight_state(&provider, channel.get()));
        crate::test_support::wait::poll_within(
            async || {
                (kicks.load(Ordering::SeqCst) == 1)
                    .then_some(())
                    .ok_or_else(|| "foreign row unlink has not kicked".to_owned())
            },
            crate::test_support::wait::WAIT_CAP,
            "front requeue wakes on matching foreign row unlink",
        )
        .await
        .unwrap();
        let (_token, verdict) =
            promote_and_admit(&shared, channel, message, &[message], message, PROMPT).await;
        let snapshot = mailbox_snapshot(&shared, channel).await;
        assert_eq!(
            (verdict, queued_ids(&snapshot.intervention_queue)),
            (Ok(true), Vec::new())
        );
    }

    /// A marked row whose receipt still fails to record, or a successor's row written between the
    /// settle and the retried create, still refuses: that row stays, the prompt is requeued once.
    #[tokio::test]
    async fn a_marked_row_left_unsettled_or_taken_by_a_successor_still_refuses() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        for (channel, blocked) in [(6_245_601, true), (6_245_602, false)] {
            let pool = sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(50))
                .connect_lazy("postgres://agentdesk@127.0.0.1:1/blocked")
                .unwrap();
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                blocked.then_some(pool),
            );
            let provider = shared.provider.clone();
            let (channel, message) = (ChannelId::new(channel), MessageId::new(channel + 1));
            let row = |user_msg_id| {
                let mut row = InflightTurnState::new(
                    provider.clone(),
                    channel.get(),
                    None,
                    7,
                    user_msg_id,
                    0,
                    "earlier".into(),
                    None,
                    None,
                    None,
                    None,
                    0,
                );
                row.turn_nonce = Some(format!("turn-{user_msg_id}"));
                row
            };
            let mut marked = row(9);
            marked.input_origin_ids = vec!["G-unsettled".into()];
            marked.terminal_receipt = Some(inflight::TerminalReceiptStamp {
                outcome: crate::db::turns::TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            });
            inflight::save_inflight_state_create_new(&marked).unwrap();
            let waiting = queued(message, &[message]);
            let enqueued = mailbox_enqueue_intervention(&shared, &provider, channel, waiting);
            assert!(enqueued.await.enqueued);
            let mut creates = 0;
            let create = |state: &mut InflightTurnState| {
                creates += 1;
                if creates == 2 && !blocked {
                    inflight::save_inflight_state_create_new(&row(77)).unwrap();
                }
                inflight::save_inflight_state_create_new(state)
            };
            let (token, verdict) = promote_and_admit_with(
                &shared,
                (channel, message),
                &[message],
                message,
                PROMPT,
                create,
            )
            .await;
            let snapshot = mailbox_snapshot(&shared, channel).await;
            let kept = inflight::load_inflight_state_read_only(&provider, channel.get())
                .map(|row| (row.user_msg_id, row.terminal_receipt.is_some()));
            let case = if blocked { "unsettled" } else { "successor" };
            assert_eq!(
                (
                    verdict,
                    snapshot.cancel_token.is_none(),
                    token.cancelled.load(Ordering::Relaxed),
                    queued_ids(&snapshot.intervention_queue),
                    kept,
                    creates,
                ),
                (
                    Ok(false),
                    true,
                    true,
                    vec![message.get()],
                    Some(if blocked { (9, true) } else { (77, false) }),
                    if blocked { 1 } else { 2 },
                ),
                "{case}: no spawn, claim released, prompt requeued, row kept, at most one retry"
            );
        }
    }
}
