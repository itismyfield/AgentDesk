use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    load_hosted_execution_pg,
};
use crate::services::session_host::{PaneProvider, PaneReading, herdr_endpoints};
use crate::services::{agent_protocol::RuntimeHandoffKind, provider::ProviderKind};

pub(super) fn bound_execution_probe(
    record: &HostedExecution,
) -> Option<impl Fn() -> bool + Send + use<>> {
    if record.state != HostedState::Bound {
        return None;
    }
    let evidence = herdr_endpoints().view(record).zip(record.expected.clone());
    Some(move || {
        evidence.as_ref().is_some_and(|(view, expected)| {
            matches!(
                view.read_execution(),
                PaneReading::Present { root, provider: PaneProvider::Execution(provider) }
                    if root == expected.root && provider == expected.provider_process
            )
        })
    })
}

pub(super) async fn verified_session(
    provider: &ProviderKind,
    channel: u64,
    tmux: Option<&str>,
    hosted: Option<(&sqlx::PgPool, &str, &str)>,
) -> Option<(std::path::PathBuf, String)> {
    use crate::services::tui_prompt_dedupe::{
        binding_context as context, runtime_binding_for_tmux_session,
    };
    let name = tmux?.trim();
    let kind = crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str())?;
    if name.is_empty() {
        return None;
    }
    let hosted_nonce = if crate::services::discord::host_liveness::local_tmux(name, None) {
        crate::services::tmux_diagnostics::tmux_session_has_live_pane(name).then_some(())?;
        None
    } else {
        let (pool, key, token_hash) = hosted?;
        let HostedLookup::Found(row) =
            load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await
        else {
            return None;
        };
        let HostedRecord::Known(record) = row.record else {
            return None;
        };
        if kind != RuntimeHandoffKind::CodexTui
            || record.owner.logical_key != name
            || record.owner.channel_id != channel.to_string()
            || record.owner.provider != provider.as_str()
            || record.owner.discord_token_hash != token_hash
            || !herdr_endpoints().stale_turn_target_matches(&record, None)
            || !tokio::task::spawn_blocking(bound_execution_probe(&record)?)
                .await
                .ok()?
        {
            return None;
        }
        Some(record.execution_nonce)
    };
    let binding = runtime_binding_for_tmux_session(name)?;
    let id = binding.session_id?.trim().to_owned();
    let path = std::path::PathBuf::from(binding.output_path);
    if binding.runtime_kind != kind || id.is_empty() || !path.is_file() {
        return None;
    }
    if let RuntimeHandoffKind::CodexTui = kind {
        let context::SpawnNonceMarker::Known(nonce) = context::observe_spawn_nonce_marker(name)
        else {
            return None;
        };
        if let Some(expected) = hosted_nonce {
            if nonce != expected {
                return None;
            }
            let (source, _) =
                crate::services::codex::herdr_turn::verified_start(channel, name, &nonce).ok()?;
            if source.session_id != id || source.path != path {
                return None;
            }
        }
        let launch = context::execution_context(provider.as_str(), &nonce).ok()?;
        let meta = crate::services::codex_tui::rollout_index::read_rollout_session_meta(&path)?;
        if !meta.is_tui_compatible()
            || meta.id.as_ref() != Some(&id)
            || launch.channel_id != Some(channel)
            || launch.tmux_session != name
            || launch.owner_runtime_root
                != crate::services::session_host::current_tmux_owner_marker()
            || launch
                .expected_native_session_id
                .as_ref()
                .is_some_and(|expected| expected != &id)
            || launch
                .provider_root
                .is_some_and(|root| !path.starts_with(root))
            || crate::services::session_host::execution_closing(&nonce)
        {
            return None;
        }
    }
    Some((path, id))
}
