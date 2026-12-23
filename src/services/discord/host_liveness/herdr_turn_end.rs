//! Read-only evidence for releasing a cancelled Herdr mailbox token.

use super::{Arc, CancelToken, ProviderKind, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
use crate::services::discord::inflight::save_store::identity_gate::runtime_stamp::herdr_terminal_admission::observed_own_terminal;
use crate::services::provider::cancel_token_claude_interrupt::HerdrSubmission;
use crate::services::session_host::{herdr_endpoints, registry::CoreExecution};

pub(in crate::services::discord) async fn confirmed(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    token: &Arc<CancelToken>,
) -> Option<()> {
    let state = token.herdr_interrupt_state()?;
    let owner = &state.owner;
    if owner.provider != provider.as_str()
        || owner.channel_id != channel.to_string()
        || owner.discord_token_hash != shared.token_hash
        || token.tmux_session_name().as_deref() != Some(owner.logical_key.as_str())
        || token.turn_nonce().is_none()
    {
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

    let pool = shared.pg_pool.as_ref()?;
    let lookup = crate::services::claude::herdr_turn::load(pool, owner).await;
    let HostedLookup::Found(found) = lookup else {
        return None;
    };
    let HostedRecord::Known(record) = found.record else {
        return None;
    };
    if record.owner != *owner
        || record.execution_nonce != nonce
        || record.state == HostedState::Pending
    {
        return None;
    }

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
        HostedState::Retired if CoreExecution::of(&record).is_none() => {
            let probe = herdr_endpoints().retired_probe(&record)?;
            tokio::task::spawn_blocking(move || probe.observe().ok().map(|_| ()))
                .await
                .ok()?
        }
        HostedState::Bound | HostedState::Retired => {
            (execution_end(*record).await == ExecutionEnd::Ended).then_some(())
        }
        HostedState::Pending => None,
    }
}
