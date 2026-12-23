//! Read-only evidence for releasing a cancelled Herdr mailbox token.

use super::{Arc, CancelToken, ProviderKind, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrInterruptState, HerdrSubmission, HerdrTurnStart,
};
use crate::services::session_host::herdr_endpoints;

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
        HostedState::Bound => {
            let target = herdr_endpoints().target(&record)?;
            (execution_end(target, *record).await == ExecutionEnd::Ended).then_some(())
        }
        HostedState::Retired => {
            let probe = herdr_endpoints().retired_probe(&record)?;
            tokio::task::spawn_blocking(move || probe.observe().ok().map(|_| ()))
                .await
                .ok()?
        }
        HostedState::Pending => None,
    }
}

/// Reads a token's own terminal for mailbox recovery.
fn observed_own_terminal(
    channel: u64,
    logical: &str,
    provider: &ProviderKind,
    state: &HerdrInterruptState,
    actor: &Arc<CancelToken>,
) -> Option<()> {
    let start = state.turn_start.get()?;
    crate::services::session_host::with_tmux_source_authority(logical, |_| {
        if !crate::services::discord::turn_stop::herdr_marked(logical) {
            return None;
        }
        let source = canonical_source(channel, logical, provider, start)?;
        let mut file = std::fs::File::open(&source.path).ok()?;
        let meta = file.metadata().ok()?;
        let opened = opened_identity(&meta);
        if opened != Some((source.dev, source.ino))
            || start.file.is_some_and(|file| Some(file) != opened)
            || meta.len() <= start.offset
        {
            return None;
        }
        if *provider == ProviderKind::Codex
            && let Some(seen) = state.seen_turn_id()
            && start.codex_own_turn().ok()?.turn_id != seen
        {
            return None;
        }
        let replayed = replayed_start(provider, &mut file, start, meta.len(), actor)?;
        let named = std::fs::metadata(&source.path).ok()?;
        (replayed >= start.offset && opened_identity(&named) == opened).then_some(())
    })
}

/// The pane's latest logged Source when this token's execution logged it; a later Pending, refusal
/// or another execution's record leaves none.
fn canonical_source(
    channel: u64,
    logical: &str,
    provider: &ProviderKind,
    start: &HerdrTurnStart,
) -> Option<crate::services::tui_prompt_dedupe::binding_events::SourceId> {
    use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, binding_events_since};
    let events = binding_events_since(channel, 0).ok()?;
    let event = events.into_iter().rev().find(|event| {
        event.tmux_session == logical && !matches!(event.new, BindingTarget::Rejected { .. })
    })?;
    if event.execution_nonce.as_deref() != Some(start.execution_nonce.as_str())
        || event.provider != provider.as_str()
    {
        return None;
    }
    let source = match event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
        _ => return None,
    };
    let canonical = |path: &std::path::Path| std::fs::canonicalize(path).ok();
    (canonical(&start.source)? == canonical(&source.path)?).then_some(source)
}

fn opened_identity(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

/// Where this token's turn starts when the provider's reader policy replays it to a terminal.
fn replayed_start(
    provider: &ProviderKind,
    file: &mut std::fs::File,
    start: &HerdrTurnStart,
    len: u64,
    actor: &Arc<CancelToken>,
) -> Option<u64> {
    match provider {
        ProviderKind::Codex => {
            let decoder =
                crate::services::codex_tui::rollout_tail::RolloutRecordDecoder::replay_herdr_turn;
            decoder(file, start.offset, len, actor).map(|_| start.offset)
        }
        ProviderKind::Claude => {
            let replay = crate::services::claude::herdr_turn::replay_herdr_turn;
            replay(file, start.submitted_at?, len).map(|(start, ..)| start)
        }
        _ => None,
    }
}
