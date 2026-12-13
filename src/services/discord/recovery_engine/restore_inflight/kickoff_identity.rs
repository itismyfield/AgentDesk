use super::*;
use crate::services::discord::host_liveness;
use crate::services::discord::inflight::KeyedTeardown;
use crate::services::platform::tmux::PaneLiveness;
use crate::services::provider::session_probe::SessionLiveness;
use std::num::NonZeroU64;

pub(super) struct RecoveryKickoffIdentity {
    pub(super) request_owner: UserId,
    pub(super) user_message_id: Option<MessageId>,
}

pub(super) async fn reader_kickoff(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    session: &str,
    output_path: &str,
) -> Option<RecoveryKickoffIdentity> {
    let Some(identity) = recovery_kickoff_identity(state) else {
        dispose_ownerless_row(http, shared, provider, state, session, output_path).await;
        return None;
    };
    if restart_notice::confirmed_provider(provider, state).is_none() {
        return Some(identity);
    }
    let marker = interrupted_recovery_message(state, "");
    let outcome = relay_recovery_body_notice(http, shared, provider, state, &marker).await;
    dispose_recovery_relay_outcome(
        shared,
        provider,
        state,
        outcome,
        false,
        "recovery_interrupted_tui",
        "interrupted_tui",
        &state.full_response,
        false,
    )
    .await;
    None
}

/// `None` when the row has no Discord request owner (watcher-reacquired rows).
/// Binds the finalizer key so a row without a Discord message id is still released.
pub(super) fn recovery_kickoff_identity(
    state: &inflight::InflightTurnState,
) -> Option<RecoveryKickoffIdentity> {
    Some(RecoveryKickoffIdentity {
        request_owner: UserId::new(NonZeroU64::new(state.request_owner_user_id)?.get()),
        user_message_id: inflight::opt_message_id(state.effective_finalizer_turn_id()),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OwnerlessDeadPanePlan {
    pub(super) stop_source: &'static str,
    pub(super) branch: &'static str,
    pub(super) tmux_alive: bool,
    pub(super) best_response: String,
    pub(super) notice_text: String,
}

/// Plans the interrupted notice for an ownerless row whose pane is not live;
/// `None` for a live pane, which keeps its row for the watcher.
pub(super) fn plan_ownerless_dead_pane_row(
    state: &inflight::InflightTurnState,
    liveness: PaneLiveness,
    output_path: &str,
) -> Option<OwnerlessDeadPanePlan> {
    let tmux_alive = match liveness {
        PaneLiveness::Live => return None,
        PaneLiveness::DeadOrAbsent => false,
        // A failed probe is not proof of death, so budget exhaustion must not clear the row.
        PaneLiveness::ProbeError => true,
    };
    // Read from this turn's start so a reacquired row does not replay earlier turns.
    let extracted = extract_response_from_output(output_path, state.turn_start_offset.unwrap_or(0));
    let best_response = if extracted.trim().is_empty() {
        state.full_response.clone()
    } else {
        extracted
    };
    Some(OwnerlessDeadPanePlan {
        stop_source: "recovery_ownerless_dead_pane",
        branch: "ownerless_dead_pane",
        tmux_alive,
        notice_text: interrupted_recovery_message(state, &best_response),
        best_response,
    })
}

/// Whether tmux confirms the row's pane dead and the host guard admits that answer.
pub async fn ownerless_pane_dead_admitted(
    shared: &SharedData,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    tmux_session_name: &str,
) -> bool {
    let (name, row) = (tmux_session_name.to_string(), state.clone());
    let observe = move || host_liveness::observe_liveness(&name, Some(&row));
    let observed = tokio::task::spawn_blocking(observe).await;
    let observed = observed.unwrap_or(SessionLiveness::ProbeFailed);
    let (channel, caller) = (state.channel_id, "recovery_ownerless_dead_pane");
    if observed != SessionLiveness::Missing {
        return false;
    }
    let gate = host_liveness::tmux_verdict_gate(
        shared,
        provider,
        channel,
        tmux_session_name,
        observed,
        caller,
    );
    match gate.await {
        // An ownerless row is watcher-reacquired: no turn start ever wrote its sessions row.
        KeyedTeardown::Cleared(_) | KeyedTeardown::RowMissing => true,
        KeyedTeardown::Kept => false,
    }
}

/// Ownerless rows get no mailbox turn: notify and dispose a dead pane, keep a live one.
/// A failed probe or another host keeps the row as a live pane does.
pub async fn dispose_ownerless_row(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    tmux_session_name: &str,
    output_path: &str,
) {
    if !ownerless_pane_dead_admitted(shared, provider, state, tmux_session_name).await {
        return;
    }
    let dead = PaneLiveness::DeadOrAbsent;
    let Some(plan) = plan_ownerless_dead_pane_row(state, dead, output_path) else {
        return;
    };
    let outcome =
        relay_recovery_body_notice(http, shared, provider, state, &plan.notice_text).await;
    apply_ownerless_dead_pane_outcome(shared, provider, state, &plan, outcome).await;
}

pub(super) async fn apply_ownerless_dead_pane_outcome(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    plan: &OwnerlessDeadPanePlan,
    outcome: RecoveryRelayOutcome,
) {
    tracing::warn!(
        provider = %provider.as_str(),
        channel_id = state.channel_id,
        tmux_alive = plan.tmux_alive,
        ?outcome,
        "recovery: ownerless inflight row has no kickoff owner; disposing without a mailbox turn"
    );
    dispose_recovery_relay_outcome(
        shared,
        provider,
        state,
        outcome,
        plan.tmux_alive,
        plan.stop_source,
        plan.branch,
        &plan.best_response,
        false,
    )
    .await;
}

pub async fn finish_recovered_turn_mailbox(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    stop_source: &'static str,
) {
    // #3016 phase 4: route the recovery terminal through the single-authority
    // finalizer. The recovered turn is channel-scoped here (the caller did not
    // thread its real `user_msg_id`), so we submit `user_msg_id == 0` — the
    // finalizer resolves it to the channel's single live entry (or finalizes
    // the orphan directly) and runs the SAME channel-scoped `mailbox_finish_turn`
    // + gated counter decrement + watchdog-override clear + dispatch_thread_parents
    // retain + role-override cleanup + queue kickoff this code did inline. The
    // ledger phase gate keeps a racing watcher/bridge terminal exactly-once safe.
    // `FinalizeContext::monitor` reproduces the inline side-effect set (no
    // inflight clear, no completion-cleanup, kick off backlog).
    //
    // Recovery is single-turn-per-channel (the channel is being recovered, not
    // running a fresh turn), so id-0 here is safe: the finalizer's id-0 guard
    // makes an AMBIGUOUS submission (a recently-Finalized entry AND a different
    // live turn) a NO-OP — it never releases a newer turn's token — and the
    // unambiguous case (the recovered turn is the single live entry) finalizes
    // it exactly as the inline code did. This reproduces the prior
    // channel-scoped `mailbox_finish_turn` semantics, now ledger-gated.
    let _ =
        finish_recovered_turn_mailbox_with_snapshot(shared, provider, channel_id, 0, None).await;
    let _ = stop_source;
}
