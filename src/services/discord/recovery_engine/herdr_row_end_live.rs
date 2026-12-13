use super::super::o_delivery_progress::{self, Action, Proof};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::http_force::disconnect_retired_pg;
use crate::services::discord::herdr_terminate::{TerminationResult, capture_turn, settle_captured};
use crate::services::provider::CancelToken;
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrInterruptState, HerdrTurnStart, herdr_turn,
};
use crate::services::tui_o::store::restart_end::Appended;

/// This process's one Herdr state for the row's own turn, while no terminal kind or receipt owns it.
pub(super) fn live_target(
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    current: u64,
) -> Option<Arc<HerdrInterruptState>> {
    let open = row.tui_terminal_kind.is_none() && row.herdr_before_start_stop.is_none();
    if !hosted_provider(provider) || !open || !inflight::row_is_current_generation(row, current) {
        return None;
    }
    let nonce = row
        .turn_nonce
        .as_deref()
        .filter(|nonce| !nonce.is_empty())?;
    let logical = recovery_tmux_session_name(provider, row)?;
    herdr_turn(&logical, nonce).filter(|state| state.owner.logical_key == logical)
}

/// The captured actor's turn ends only once its pinned execution reads as ended (E) and its own
/// source, read after E, shows no terminal of it. The channel's transition is held throughout.
pub(super) async fn end_live(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    picked: InflightTurnState,
) -> Option<()> {
    let channel = ChannelId::new(picked.channel_id);
    if picked.herdr_turn_start.is_some()
        && let Some(mailbox) = shared.mailbox_peek(channel)
        && mailbox
            .try_snapshot()
            .await
            .is_ok_and(|state| state.queue_depth() > 0)
        && super::super::herdr_stale_turn::release_if_idle(shared, provider, channel).await
            == Some(true)
    {
        return Some(());
    }
    let _transition = shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned()
        .ok()?;
    let fresh = inflight::load_inflight_state_read_only(provider, picked.channel_id);
    let same = |row: &InflightTurnState| {
        row.turn_nonce == picked.turn_nonce && row.save_generation == picked.save_generation
    };
    let row = fresh.filter(same)?;
    let state = live_target(provider, &row, shared.restart.current_generation)?;
    let turn = capture_turn(shared, provider, channel).await.ok()??;
    if turn.nonce() != row.turn_nonce.as_deref()
        || !turn
            .token
            .herdr_interrupt_state()
            .is_some_and(|own| Arc::ptr_eq(&own, &state))
    {
        return None;
    }
    let nonce = state
        .submission
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .execution
        .clone()?;
    let pool = shared.pg_pool.as_ref()?;
    let root = crate::config::runtime_root()?;
    let (observation, record, fresh_end) =
        execution_gone(pool, &shared.token_hash, provider, &row, &nonce).await?;
    #[cfg(any(test, feature = "test-support"))]
    super::row_end_hook_tests::hook("live_after_end").await;
    let start = own_start(&state, &row, &nonce).or_else(|| source_unread(&state, &turn.token))?;
    let reader_root = root.clone();
    let (kind, begin, actor, logical) = (
        provider.clone(),
        start.clone(),
        turn.token.clone(),
        state.owner.logical_key.clone(),
    );
    let end_id = format!("live-{}-{}", &nonce, row.save_generation);
    let read = tokio::task::spawn_blocking(move || {
        o_delivery_progress::read(
            &reader_root,
            &kind,
            channel.get(),
            &logical,
            &begin,
            &actor,
            end_id,
        )
    })
    .await
    .ok()
    .flatten();
    let Some(Proof::Delivery {
        source,
        binding,
        body,
        window,
        candidate,
    }) = read
    else {
        return match read {
            Some(Proof::Terminal) => None,
            Some(Proof::Mixed) => keep(&row, "execution ended, mixed native source"),
            _ => source_unread(&state, &turn.token),
        };
    };
    let notice_key = (nonce.clone(), row.save_generation);
    let notices = || {
        state
            .recovery_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    };
    let mut next = o_delivery_progress::action(body, window, notices().contains(&notice_key));
    if matches!(next, Action::Hold) {
        return keep(&row, "execution ended, body delivery unconfirmed");
    }
    let same_turn = || async {
        let (now, _) = hosted_record(pool, &shared.token_hash, provider, &row)
            .await
            .ok()?;
        if now != observation {
            return None;
        }
        let active = shared.mailbox_peek(channel)?.try_snapshot().await.ok()?;
        let fresh = inflight::load_inflight_state_read_only(provider, row.channel_id)?;
        let own = live_target(provider, &fresh, shared.restart.current_generation)?;
        let current_nonce = state
            .submission
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .execution
            .clone();
        (Arc::ptr_eq(&own, &state)
            && active.active_turn_nonce == row.turn_nonce
            && active
                .cancel_token
                .is_some_and(|active| Arc::ptr_eq(&active, &turn.token))
            && fresh.save_generation == row.save_generation
            && own_start(&own, &fresh, &nonce).as_ref() == Some(&start)
            && current_nonce.as_deref() == Some(nonce.as_str())
            && source.is_current(&start.source)
            && binding.is_current())
        .then_some(())
    };
    same_turn()
        .await
        .or_else(|| keep(&row, "execution ended, delivery evidence changed"))?;
    if matches!(next, Action::DeliverNotice) {
        let http = shared.serenity_http_or_token_fallback()?;
        let placeholder = inflight::opt_message_id(row.current_msg_id);
        let outcome = relay_recovery_body_to_placeholder(
            &http,
            shared,
            &row,
            channel,
            placeholder,
            super::super::state_extractors::RecoveryPayload::LiveExecutionEnded,
            None,
        )
        .await;
        if outcome != RecoveryRelayOutcome::Delivered {
            return keep(&row, "execution ended, notice not delivered");
        }
        notices().insert(notice_key);
        #[cfg(any(test, feature = "test-support"))]
        super::row_end_hook_tests::hook("live_after_notice").await;
        same_turn()
            .await
            .or_else(|| keep(&row, "execution changed after notice delivery"))?;
        next = o_delivery_progress::action(body, window, true);
    }
    match next {
        Action::WriteWitness => {
            return match candidate?.publish(&root) {
                Ok(Appended::Durable) => None,
                Ok(Appended::PublishedUnsynced(_)) | Err(_) => {
                    keep(&row, "physical end not durable")
                }
            };
        }
        Action::Settle => {}
        _ => return None,
    }
    #[cfg(any(test, feature = "test-support"))]
    super::row_end_hook_tests::hook("live_before_settle").await;
    same_turn()
        .await
        .or_else(|| keep(&row, "execution changed before settlement"))?;
    if fresh_end {
        let retired = retire_confirmed(pool, &observation, &record).await;
        retired
            .ok()
            .or_else(|| keep(&row, "the ended execution's retire did not land"))?;
    }
    if release_hold(&nonce) != HoldRelease::Released {
        return keep(&row, "retired, hold release incomplete");
    }
    disconnect_ended(pool, &observation, &record).await;
    let token = turn.token.clone();
    let settled = settle_captured(shared, provider, Some(turn)).await;
    if settled != TerminationResult::Retired {
        return keep(&row, "retired, settlement unconfirmed");
    }
    // Watchers read the cleanup first, so the cancel below reads as a finished turn.
    token.mark_completion_cleanup();
    token.cancelled.store(true, Ordering::Release);
    Some(())
}

fn keep<T>(row: &InflightTurnState, why: &str) -> Option<T> {
    kept(row, why);
    None
}

/// The row disconnects only while it still records this retired execution and no dispatch; the
/// provider session id stays for a resume. A row that moved on is left as it is.
async fn disconnect_ended(
    pool: &sqlx::PgPool,
    observation: &HostedObservation,
    record: &HostedExecution,
) {
    let id = observation.session_id();
    match disconnect_retired_pg(pool, id, record, None, true).await {
        Ok(true) => {}
        Ok(false) => tracing::info!(row_id = id, "ended Herdr row moved on; not disconnected"),
        Err(error) => tracing::warn!(row_id = id, %error, "ended Herdr row disconnect failed"),
    }
}

/// The pinned execution's end with whether this pass must still retire it (`false` once it is
/// already retired); another execution, or an unconfirmed end, is `None`.
async fn execution_gone(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    row: &InflightTurnState,
    nonce: &str,
) -> Option<(HostedObservation, HostedExecution, bool)> {
    let (found, record) = hosted_record(pool, token_hash, provider, row).await.ok()?;
    if record.execution_nonce != nonce {
        return None;
    }
    if record.state == HostedState::Retired {
        // A retire this pass or an earlier one made; the notice and settlement still follow.
        return Some((found, record, false));
    }
    let target = herdr_endpoints().target(&record)?;
    let ended = execution_end(target, record.clone()).await == ExecutionEnd::Ended;
    ended.then_some((found, record, true))
}

fn own_start(
    state: &HerdrInterruptState,
    row: &InflightTurnState,
    execution: &str,
) -> Option<HerdrTurnStart> {
    let start = state.turn_start.get()?;
    let saved = row.herdr_turn_start.as_ref()?;
    if row.turn_nonce.as_deref() != Some(saved.turn_nonce.as_str())
        || start.execution_nonce != execution
        || saved.start.file.is_none()
    {
        return None;
    }
    let live = HerdrTurnStart {
        file: start.file.or(saved.start.file),
        ..start.clone()
    };
    (live == saved.start).then_some(live)
}

/// The first unread source after E is logged; a Codex one never published names that.
fn source_unread<T>(state: &HerdrInterruptState, token: &CancelToken) -> Option<T> {
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    if !std::mem::replace(&mut input.source_unknown_logged, true) {
        let reason = match state.turn_start.get() {
            None => "execution_ended_source_unknown",
            Some(_) => "execution_ended_source_unread",
        };
        let (logical, nonce) = (&state.owner.logical_key, token.turn_nonce());
        tracing::info!(
            event = "herdr_turn_held",
            logical,
            turn_nonce = nonce,
            hold_reason = reason,
            "Herdr turn remains held"
        );
    }
    None
}
