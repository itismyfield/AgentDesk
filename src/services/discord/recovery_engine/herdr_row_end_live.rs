use super::*;
use crate::db::dispatched_sessions::hosted_execution::http_force::disconnect_retired_pg;
use crate::services::claude::herdr_turn::EndedTurn;
use crate::services::discord::herdr_terminate::{TerminationResult, capture_turn, settle_captured};
use crate::services::provider::CancelToken;
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrInterruptState, HerdrTurnStart, herdr_turn,
};
use crate::services::provider::herdr_before_start::HerdrInputState;
use crate::services::tui_o::shadow::capture::Fingerprint;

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
    // Only the mailbox actor holding this very state is settled here.
    let turn = capture_turn(shared, provider, channel).await.ok()??;
    let own = turn.token.herdr_interrupt_state();
    own.filter(|own| Arc::ptr_eq(own, &state))?;
    let pin = |input: &HerdrInputState| input.execution.clone();
    let nonce = pin(&state.submission.lock().unwrap_or_else(|e| e.into_inner()))?;
    let pool = shared.pg_pool.as_ref()?;
    let http = shared.serenity_http_or_token_fallback()?;
    let (observation, record, fresh_end) =
        execution_gone(pool, &shared.token_hash, provider, &row, &nonce).await?;
    #[cfg(any(test, feature = "test-support"))]
    super::row_end_hook_tests::hook("live_after_end").await;
    let (kind, held, actor) = (provider.clone(), state.clone(), turn.token.clone());
    let owned = o_owns_output(&row)? && row.restart_mode.is_none();
    let pinned = nonce.clone();
    let read = tokio::task::spawn_blocking(move || {
        let start = held.turn_start.get()?;
        if start.execution_nonce != pinned {
            return None;
        }
        let (end, stamp) = read_ended(&kind, start, &actor)?;
        Some(match end {
            EndedTurn::Terminal | EndedTurn::Mixed => None,
            EndedTurn::NoTerminal if owned && stamp.len > start.offset => {
                exit_notice(&kind, channel.get(), &held.owner.logical_key, start, &stamp)
            }
            EndedTurn::NoTerminal => Some(true),
        })
    });
    let Some(notice) = read.await.ok().flatten() else {
        return source_unread(&state, &turn.token);
    };
    let notice = notice?;
    if fresh_end {
        let retired = retire_confirmed(pool, &observation, &record).await;
        retired
            .ok()
            .or_else(|| keep(&row, "the ended execution's retire did not land"))?;
    }
    if release_hold(&nonce) != HoldRelease::Released {
        return keep(&row, "retired, hold release incomplete");
    }
    let notice_key = (nonce, row.save_generation);
    let notices = || {
        state
            .recovery_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    };
    // The channel transition serializes delivery and recording across live ticks.
    let noticed = notices().contains(&notice_key);
    if notice && !noticed {
        // This marker owns no response anchor or delivery frontier.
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
            return keep(&row, "retired, notice not delivered");
        }
        notices().insert(notice_key);
    }
    // Before the settlement wakes the reader, so its late active status finds the row ended.
    disconnect_ended(pool, &observation, &record).await;
    #[cfg(any(test, feature = "test-support"))]
    super::row_end_hook_tests::hook("live_before_settle").await;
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

/// After E, whether the turn's own source from its input shows its terminal; `None` while the
/// source is unknown, unreadable, another file, or cut below the input.
fn read_ended(
    provider: &ProviderKind,
    start: &HerdrTurnStart,
    actor: &Arc<CancelToken>,
) -> Option<(EndedTurn, Fingerprint)> {
    use crate::services::claude::herdr_turn::ended_turn;
    use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder as Codex;
    let mut file = std::fs::File::open(&start.source).ok()?;
    let meta = file.metadata().ok()?;
    if start.file != Some((meta.dev(), meta.ino())) || meta.len() < start.offset {
        return None;
    }
    let read = match provider {
        ProviderKind::Claude => ended_turn(&mut file, start.submitted_at?, meta.len()).ok(),
        _ => Codex::replay_ended_herdr_turn(&mut file, start.offset, meta.len(), actor),
    };
    Some((read?, Fingerprint::of(&meta).ok()?))
}

fn exit_notice(
    provider: &ProviderKind,
    channel: u64,
    logical: &str,
    start: &HerdrTurnStart,
    stamp: &Fingerprint,
) -> Option<bool> {
    use super::super::{o_delivery_progress::physical_delivery, witness};
    use crate::services::discord::inflight::removal::custody_notice::output_replay::Verdict;
    use crate::services::tui_o::store::restart_end;
    let root = crate::config::runtime_root()?;
    let bound = witness::bound(provider, channel, logical).ok()??;
    if bound.execution_nonce != start.execution_nonce {
        return None;
    }
    let id = format!("exit-{}-{}", start.execution_nonce, start.offset);
    let (end, bytes) = witness::prepare(bound, id).ok()??;
    let source = &end.source;
    if source.path != start.source
        || (source.dev, source.ino) != start.file?
        || end.open_after <= start.offset
        || bytes.len() as u64 != stamp.len
    {
        return None;
    }
    let status = physical_delivery(&root, &end, &bytes, start.offset)?;
    let previous = restart_end::read_durable(&root, channel)
        .ok()?
        .into_iter()
        .find(|saved| saved.end_id == end.end_id);
    if &Fingerprint::path(source).ok()? != stamp
        || previous.as_ref().is_some_and(|saved| saved != &end)
    {
        return None;
    }
    match status {
        Verdict::Posted => Some(previous.is_none()),
        Verdict::Pending if previous.is_none() => {
            restart_end::append(&root, &end).ok()?;
            None
        }
        _ => None,
    }
}

/// The first unread source after E is logged; a Codex one never published names that.
fn source_unread(state: &HerdrInterruptState, token: &CancelToken) -> Option<()> {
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
