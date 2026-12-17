use super::super::o_delivery_progress::{Body, Proof};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::http_force::disconnect_retired_pg;
use crate::services::discord::herdr_terminate::{
    TerminationResult, capture_turn, retire_with_turn, settle_captured,
};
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
    let open = (row.tui_terminal_kind.is_none()
        || (*provider == ProviderKind::Claude
            && row.tui_terminal_kind == Some(NativeTerminalKind::Completed)))
        && row.herdr_before_start_stop.is_none();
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

pub(super) fn can_collect(provider: &ProviderKind, queue_depth: usize) -> bool {
    *provider == ProviderKind::Claude || queue_depth > 0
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
            .is_ok_and(|state| can_collect(provider, state.queue_depth()))
        && super::super::herdr_stale_turn::release_if_idle(shared, provider, channel).await
            == Some(true)
    {
        return Some(());
    }
    if picked.tui_terminal_kind.is_some() {
        return None;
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
    let row = fresh
        .filter(same)
        .filter(|row| row.tui_terminal_kind.is_none())?;
    let state = live_target(provider, &row, shared.restart.current_generation)?;
    let turn = capture_turn(shared, provider, channel).await.ok()??;
    if turn.nonce() != row.turn_nonce.as_deref()
        || turn.dispatch_id != row.dispatch_id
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
    let root = runtime_root().ok()?;
    let (observation, record, fresh_end, event) =
        execution_gone(pool, &shared.token_hash, provider, &row, &nonce).await?;
    if record.owner != state.owner {
        return None;
    }
    seal_ended_native(shared, provider, channel, &record.owner.logical_key, &nonce).await;
    log_exit(&state, &record, event);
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
    let writer = o_owns_output(&row)?;
    let end_id = format!("live-{nonce}-{}", row.turn_nonce.as_deref()?);
    let read = tokio::task::spawn_blocking(move || {
        super::super::herdr_stale_turn::read_ended_turn(
            &reader_root,
            &kind,
            channel.get(),
            writer.then_some(logical.as_str()),
            &begin,
            &actor,
            end_id,
        )
    })
    .await
    .ok()
    .flatten();
    let mut delivery = match read {
        Some(Proof::Delivery(delivery)) => delivery,
        Some(Proof::Terminal) => return None,
        Some(Proof::Mixed) => return keep(&row, "execution ended, mixed native source"),
        None => return source_unread(&state, &turn.token),
    };
    let candidate = delivery.candidate.take();
    let notices = || {
        state
            .recovery_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    };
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
            && active.active_user_message_id.map(|id| id.get())
                == Some(row.effective_finalizer_turn_id())
            && active
                .cancel_token
                .is_some_and(|active| Arc::ptr_eq(&active, &turn.token))
            && fresh.save_generation == row.save_generation
            && fresh.dispatch_id == row.dispatch_id
            && own_start(&own, &fresh, &nonce).as_ref() == Some(&start)
            && current_nonce.as_deref() == Some(nonce.as_str())
            && o_owns_output(&fresh) == Some(writer)
            && delivery.is_current(&start.source))
        .then_some(())
    };
    same_turn()
        .await
        .or_else(|| keep(&row, "execution ended, delivery evidence changed"))?;
    let noticed = notices().contains(&nonce);
    if delivery.body == Body::Notice && !noticed {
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
        notices().insert(nonce.clone());
        same_turn()
            .await
            .or_else(|| keep(&row, "execution changed after notice delivery"))?;
    }
    if let Some(end) = candidate {
        let published = tokio::task::spawn_blocking(move || end.publish(&root)).await;
        if !matches!(published, Ok(Ok(Appended::Durable))) {
            return keep(&row, "physical end not durable");
        }
    }
    if delivery.body == Body::Pending {
        return keep(&row, "execution ended, body delivery unconfirmed");
    }
    #[cfg(any(test, feature = "test-support"))]
    super::row_end_hook_tests::hook("live_before_settle").await;
    same_turn()
        .await
        .or_else(|| keep(&row, "execution changed before settlement"))?;
    let dispatch = row.dispatch_id.as_deref();
    if fresh_end {
        let retired = retire_with_turn(pool, &observation, &record, Some(dispatch)).await;
        retired
            .ok()
            .or_else(|| keep(&row, "the ended execution's retire did not land"))?;
    }
    if release_hold(&nonce) != HoldRelease::Released {
        return keep(&row, "retired, hold release incomplete");
    }
    if !fresh_end {
        let id = observation.session_id();
        if let Err(error) = disconnect_retired_pg(pool, id, &record, dispatch, true).await {
            tracing::warn!(row_id = id, %error, "ended Herdr row disconnect failed");
        }
    }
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

/// The pinned execution's end with whether this pass must still retire it (`false` once it is
/// already retired); another execution, or an unconfirmed end, is `None`.
async fn execution_gone(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    row: &InflightTurnState,
    nonce: &str,
) -> Option<(HostedObservation, HostedExecution, bool, &'static str)> {
    let (found, record) = hosted_record(pool, token_hash, provider, row)
        .await
        .map_err(|reason| diagnostics::held(provider, row, reason))
        .ok()?;
    if record.execution_nonce != nonce {
        diagnostics::held(provider, row, "execution_unpinned");
        return None;
    }
    if record.state == HostedState::Retired {
        // A retire this pass or an earlier one made; the notice and settlement still follow.
        return Some((found, record, false, "execution_retired"));
    }
    let target = herdr_endpoints().target(&record).or_else(|| {
        diagnostics::held(provider, row, "endpoint_unavailable");
        None
    })?;
    let event = crate::services::discord::herdr_terminate::read_end(target, record.clone())
        .await
        .ok()?;
    Some((found, record, true, event))
}

pub(super) fn log_exit(state: &HerdrInterruptState, record: &HostedExecution, herdr_event: &str) {
    let Some(expected) = record
        .expected
        .as_ref()
        .filter(|e| e.binding_nonce == record.execution_nonce)
    else {
        return;
    };
    if record.owner != state.owner || state.exit_logged.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::info!(
        event = "herdr_provider_exit",
        channel_id = %record.owner.channel_id,
        provider = %record.owner.provider,
        execution_nonce = %record.execution_nonce,
        provider_pid = expected.provider_process.pid,
        provider_start = %expected.provider_process.start,
        exit_code = "unknown",
        signal = "unknown",
        status_source = if herdr_event == "execution_retired" { "hosted_execution" } else { "herdr_pane_snapshot" },
        herdr_event,
        "provider execution ended"
    );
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
        resolve(Failure::IntegrityUnproved, |alarm| {
            tracing::warn!(
                event = "herdr_turn_held",
                logical,
                turn_nonce = nonce,
                hold_reason = reason,
                ?alarm,
                "Herdr turn remains held"
            )
        });
    }
    None
}
