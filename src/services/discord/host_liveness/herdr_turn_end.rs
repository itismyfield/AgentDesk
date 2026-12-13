//! Read-only evidence for releasing a cancelled Herdr mailbox token.

use super::{Arc, CancelToken, ProviderKind, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedRecord, HostedState,
};
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
use crate::services::discord::inflight::save_store::identity_gate::runtime_stamp::herdr_terminal_admission::observed_own_terminal;
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrInterruptState, HerdrSubmission, HerdrTurnStart,
};
use crate::services::session_host::herdr_endpoints;

fn matches_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    token: &CancelToken,
    state: &HerdrInterruptState,
    nonce: &str,
) -> bool {
    state.owner.provider == provider.as_str()
        && state.owner.channel_id == channel.to_string()
        && state.owner.discord_token_hash == shared.token_hash
        && token.tmux_session_name().as_deref() == Some(state.owner.logical_key.as_str())
        && token.turn_nonce() == Some(nonce)
}

async fn matching_execution(
    shared: &SharedData,
    state: &HerdrInterruptState,
    nonce: &str,
) -> Option<HostedExecution> {
    let pool = shared.pg_pool.as_ref()?;
    let HostedLookup::Found(found) =
        crate::services::claude::herdr_turn::load(pool, &state.owner).await
    else {
        return None;
    };
    let HostedRecord::Known(record) = found.record else {
        return None;
    };
    (record.owner == state.owner
        && record.execution_nonce == nonce
        && record.state != HostedState::Pending)
        .then_some(record)
}

enum Witness {
    Running,
    Ended,
}

async fn read_witness(record: HostedExecution, witness: Witness) -> bool {
    let Some(target) = herdr_endpoints().target(&record) else {
        return false;
    };
    match witness {
        Witness::Running => tokio::task::spawn_blocking(move || target.execution_alive())
            .await
            .unwrap_or(false),
        Witness::Ended => execution_end(target, record).await == ExecutionEnd::Ended,
    }
}

pub async fn running(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    token: &CancelToken,
    state: &HerdrInterruptState,
    (session, nonce): (&str, Option<&str>),
) -> Option<HerdrTurnStart> {
    let nonce = nonce?;
    if state.owner.logical_key != session
        || !matches_owner(shared, provider, channel, token, state, nonce)
    {
        return None;
    }
    let start = state.turn_start.get()?;
    if start.execution_nonce.is_empty() {
        return None;
    }
    let record = matching_execution(shared, state, &start.execution_nonce).await?;
    (record.state == HostedState::Bound && read_witness(record, Witness::Running).await)
        .then(|| start.clone())
}

pub(in crate::services::discord) async fn confirmed(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    token: &Arc<CancelToken>,
) -> Option<()> {
    let state = token.herdr_interrupt_state()?;
    if !matches_owner(
        shared,
        provider,
        channel,
        token,
        &state,
        token.turn_nonce()?,
    ) {
        return None;
    }
    let (execution, submitted) = {
        let input = state.submission.lock().ok()?;
        (
            input.execution.clone(),
            input.submission == HerdrSubmission::Submitted,
        )
    };
    let start_nonce = state
        .turn_start
        .get()
        .map(|start| start.execution_nonce.as_str());
    if start_nonce
        .zip(execution.as_deref())
        .is_some_and(|(start, input)| start != input)
    {
        return None;
    }
    let nonce = start_nonce
        .or(execution.as_deref())
        .filter(|nonce| !nonce.is_empty())?;

    let record = matching_execution(shared, &state, nonce).await?;

    if submitted && start_nonce.is_some() {
        let (provider, token, state) = (provider.clone(), token.clone(), state.clone());
        #[cfg(any(test, feature = "test-support"))]
        let root = crate::services::tui_prompt_dedupe::binding_events::test_root();
        let terminal = tokio::task::spawn_blocking(move || {
            #[cfg(any(test, feature = "test-support"))]
            let _scope = crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::TestBindingRoot::enter(root.as_deref());
            observed_own_terminal(channel, &state.owner.logical_key, &provider, &state, &token)
        })
        .await
        .ok()?;
        if terminal.is_some() {
            return terminal;
        }
    }

    // The execution's exit is separate evidence from its transcript or composer.
    match record.state {
        HostedState::Bound => read_witness(record, Witness::Ended).await.then_some(()),
        HostedState::Retired => {
            let probe = herdr_endpoints().retired_probe(&record)?;
            tokio::task::spawn_blocking(move || probe.observe().ok().map(|_| ()))
                .await
                .ok()?
        }
        HostedState::Pending => None,
    }
}
