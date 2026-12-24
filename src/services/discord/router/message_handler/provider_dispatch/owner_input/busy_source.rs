//! The transcript a busy front registers with: the running turn's native source as its host
//! proved it, read before the front's registration is observed.
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;

/// The transcript path and native session a busy front on `session` registers with, owned.
pub(super) fn live_source(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
    row: &InflightTurnState,
) -> Option<(String, Option<String>)> {
    if let Some(bound) = bound_codex_herdr(provider, host, session) {
        return Some(bound);
    }
    row.output_path
        .as_ref()
        .map(|path| (path.clone(), row.session_id.clone()))
}

/// A Bound Herdr Codex row reads the binding its attach proved names the new source, so a binding
/// a clear left is never read; its row path stays empty until the turn ends, and tmux keeps it.
pub(super) fn bound_codex_herdr(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
) -> Option<(String, Option<String>)> {
    let TurnHost::Herdr(plan) = host else {
        return None;
    };
    if *provider != ProviderKind::Codex || bound_herdr(plan).is_none() {
        return None;
    }
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
        .filter(|binding| binding.runtime_kind == RuntimeHandoffKind::CodexTui)
        .filter(|binding| !binding.output_path.trim().is_empty())?;
    let native = binding
        .session_id
        .filter(|native| !native.trim().is_empty())?;
    Some((binding.output_path, Some(native)))
}

pub(super) async fn survived_restart(
    shared: Option<&Shared>,
    provider: &ProviderKind,
    channel: u64,
) -> Option<RunningTarget> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    use crate::services::discord::turn_finalizer::active_supply::canonical_host;

    if !crate::services::tui_o::cutover::owns_output(channel) {
        return None;
    }
    let shared = shared?;
    let pool = shared.pg_pool.as_ref()?;
    let id = ChannelId::new(channel);
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(channel).await.ok()??;
    let open_turns: Vec<String> = {
        let state = owner.lock().await;
        let settlement = state.settlement();
        settlement
            .attempts()
            .filter_map(|(attempt, _)| settlement.control_fence(attempt))
            .map(|fence| fence.execution_nonce().to_owned())
            .collect()
    };
    if open_turns.is_empty()
        || crate::services::discord::recovery_engine::herdr_reader::first_input_hold(
            shared, provider, id, None,
        )
        .await
        .is_some()
    {
        return None;
    }
    let HostedLookup::Found(row) = canonical_host(shared, pool, id).await else {
        return None;
    };
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    if record.state != HostedState::Bound || !open_turns.contains(&record.execution_nonce) {
        return None;
    }
    let session = record.owner.logical_key.clone();
    let key = row.session_key().map(str::to_owned);
    let host =
        crate::services::turn_host::for_turn(Some(pool), provider, channel, key.as_deref()).await;
    provider_turn_open(shared, provider, channel, &host, &session).then_some(RunningTarget {
        channel,
        session,
        key,
        token: None,
        row: None,
    })
}

fn provider_turn_open(
    shared: &Shared,
    provider: &ProviderKind,
    channel: u64,
    host: &TurnHost,
    session: &str,
) -> bool {
    use crate::services::claude_tui::host_input::busy::BusyState;
    use crate::services::codex_tui::busy_inject::{TurnVerdict, read_turn};
    use crate::services::discord::queue_io::input_owner::claude_handoff::observe_busy;
    match provider {
        ProviderKind::Claude => {
            observe_busy(channel, session, host, &shared.token_hash).state() == BusyState::Busy
        }
        ProviderKind::Codex => {
            bound_codex_herdr(provider, host, session).is_some_and(|(path, _)| {
                matches!(
                    read_turn(std::path::Path::new(&path)),
                    Some(TurnVerdict::KnownModelTurn(_) | TurnVerdict::NonSteerable(_))
                )
            })
        }
        _ => false,
    }
}
