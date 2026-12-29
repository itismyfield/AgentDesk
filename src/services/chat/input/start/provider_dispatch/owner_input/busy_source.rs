use crate::domain::ids::ChannelId;
use crate::services::chat::queue::input_owner::claude_handoff::bound_pane;
use crate::services::turn_host::TurnHost;
use crate::{domain::provider::ProviderKind, services::provider::CancelToken};
use std::sync::Arc;

#[derive(Clone)]
pub struct RunningTarget {
    pub channel: u64,
    pub session: String,
    pub key: Option<String>,
    pub token: Option<Arc<CancelToken>>,
}
use crate::services::agent_protocol::RuntimeHandoffKind;

pub fn bound_codex_hosted(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
) -> Option<(String, String)> {
    let TurnHost::Hosted(plan) = host else {
        return None;
    };
    if *provider != ProviderKind::Codex || bound_pane(plan).is_none() {
        return None;
    }
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
        .filter(|binding| binding.runtime_kind == RuntimeHandoffKind::CodexTui)
        .filter(|binding| !binding.output_path.trim().is_empty())?;
    let native = binding
        .session_id
        .filter(|native| !native.trim().is_empty())?;
    Some((binding.output_path, native))
}

pub async fn survived_restart(
    shared: Option<&Arc<crate::services::chat::SharedData>>,
    provider: &ProviderKind,
    channel: u64,
    active: &mut Option<u64>,
) -> Option<RunningTarget> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    use crate::services::chat::finish::active_supply::canonical_host;

    if !crate::services::tui_o::cutover::owns_output(channel) {
        return None;
    }
    let shared = shared?;
    let pool = shared.pg_pool.as_ref()?;
    let id = ChannelId::new(channel);
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(channel).await.ok()??;
    let open_turns: Vec<_> = {
        let state = owner.lock().await;
        let settlement = state.settlement();
        settlement
            .attempts()
            .filter_map(|(attempt, _)| settlement.control_fence(attempt))
            .collect()
    };
    if open_turns.is_empty()
        || crate::services::chat::recovery::session_reader::first_input_hold(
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
    let running = open_turns.iter().find(|f| {
        record.state == HostedState::Bound && f.execution_nonce() == record.execution_nonce
    })?;
    *active = running.episode().map(|e| e.user_message_id).or(*active);
    let session = record.owner.logical_key.clone();
    let key = row.session_key().map(str::to_owned);
    let host =
        crate::services::turn_host::for_turn(Some(pool), provider, channel, key.as_deref()).await;
    provider_turn_open(&shared.token_hash, provider, channel, &host, &session).then_some(
        RunningTarget {
            channel,
            session,
            key,
            token: None,
        },
    )
}

pub(super) fn provider_turn_open(
    token_hash: &str,
    provider: &ProviderKind,
    channel: u64,
    host: &TurnHost,
    session: &str,
) -> bool {
    use crate::services::chat::queue::input_owner::claude_handoff::observe_busy;
    use crate::services::claude_tui::host_input::busy::BusyState;
    use crate::services::codex_tui::busy_inject::{TurnVerdict, read_turn};
    match provider {
        ProviderKind::Claude => {
            observe_busy(channel, session, host, token_hash).state() == BusyState::Busy
        }
        ProviderKind::Codex => {
            bound_codex_hosted(provider, host, session).is_some_and(|(path, _)| {
                matches!(
                    read_turn(std::path::Path::new(&path)),
                    Some(TurnVerdict::KnownModelTurn(_) | TurnVerdict::NonSteerable(_))
                )
            })
        }
        _ => false,
    }
}
