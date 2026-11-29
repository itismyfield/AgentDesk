//! A retired execution can release only its own primary row with durable no-key evidence.
use super::{
    ChannelId, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation, HostedState,
    PgPool, ProviderKind, SharedData, hosted_execution,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::{
    self, GuardedClearOutcome, GuardedSaveOutcome, InflightEpisodePin, InflightTurnState,
    PersistedHostLocator,
};
use crate::services::session_host::HostKind;
use crate::services::tui_input::human_frame::history::v2::{Registry, native::Episode};
use serde_json::{Value, json};

pub(super) async fn settle(
    shared: &SharedData,
    pool: &PgPool,
    provider: &ProviderKind,
    channel: ChannelId,
    observed: &HostedObservation,
    record: &HostedExecution,
) -> Result<(), String> {
    let Some(mut snapshot) =
        inflight::load_inflight_state_read_only_result(provider, channel.get())?
    else {
        return Ok(());
    };
    let history = Registry::runtime()?;
    prove(&history, provider, &snapshot, channel, observed, record)?;

    let key = snapshot
        .session_key
        .as_deref()
        .ok_or("inflight session key missing")?;
    if hosted_execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await
        != HostedLookup::Found(observed.clone())
    {
        return Err("inflight session key changed or unreadable".into());
    }

    // The PG lock pins the execution while the file store compares the captured row version.
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let current: Option<Option<Value>> = sqlx::query_scalar(
        "SELECT hosted_execution FROM sessions
         WHERE id = $1 AND provider = $2 AND identity_kind = 'discord_channel'
           AND discord_token_hash = $3 AND channel_id = $4 FOR SHARE",
    )
    .bind(observed.session_id())
    .bind(&record.owner.provider)
    .bind(&record.owner.discord_token_hash)
    .bind(&record.owner.channel_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    if current.flatten() != Some(serde_json::to_value(record).map_err(|error| error.to_string())?) {
        return Err("retired record changed before inflight settlement".into());
    }
    super::admission_quiet(&record.owner.logical_key)?;

    if snapshot.restart_mode.is_some() {
        let result = inflight::consume_stale_restart_marker_if_identity_unchanged(
            provider,
            &snapshot,
            shared.restart.current_generation,
        );
        if result != GuardedSaveOutcome::Saved {
            return Err(format!("retired inflight restart marker held: {result:?}"));
        }
        let fresh = inflight::load_inflight_state_read_only_result(provider, channel.get())?
            .ok_or("retired inflight disappeared after marker consumption")?;
        if !InflightEpisodePin::from_state(&snapshot).matches_state(&fresh)
            || fresh.session_key != snapshot.session_key
        {
            return Err("retired inflight episode changed after marker consumption".into());
        }
        prove(&history, provider, &fresh, channel, observed, record)?;
        snapshot = fresh;
    }
    let (outcome, detail) =
        GuardedClearOutcome::for_native_snapshot_with_detail(provider, &snapshot, false);
    if !matches!(
        (outcome, detail.reason),
        (GuardedClearOutcome::Cleared, _) | (GuardedClearOutcome::Missing, "not_found")
    ) {
        return Err(format!("retired inflight unlink held: {}", detail.reason));
    }
    tx.commit().await.map_err(|error| error.to_string())
}

fn prove(
    history: &Registry,
    provider: &ProviderKind,
    row: &InflightTurnState,
    channel: ChannelId,
    observed: &HostedObservation,
    record: &HostedExecution,
) -> Result<(), String> {
    if *provider != ProviderKind::Claude
        || row.provider != provider.as_str()
        || row.channel_id != channel.get()
        || record.state != HostedState::Retired
        || row.hosted_record_id != Some(observed.session_id())
        || row.hosted_execution_nonce.as_deref() != Some(record.execution_nonce.as_str())
        || row.tmux_session_name.as_deref() != Some(record.owner.logical_key.as_str())
        || row.runtime_kind != Some(RuntimeHandoffKind::ClaudeTui)
        || row.runtime_kind_unknown_on_disk
        || row.rebind_origin
        || row.readopted_from_inflight
        || row.terminal_delivery_committed
        || row.terminal_receipt.is_some()
        || row.herdr_before_start_stop.is_some()
        || row.replay_rerun_blocked()
        || row.request_owner_user_id == 0
        || row.request_owner_user_id
            == crate::services::discord::tui_direct_pending_start::TUI_DIRECT_SYNTHETIC_OWNER_USER_ID
        || row.user_msg_id == 0
        || row.born_generation == 0
        || row.started_at.is_empty()
    {
        return Err("retired inflight lacks exact managed episode".into());
    }
    let location = record
        .location
        .as_ref()
        .ok_or("retired pane location missing")?;
    if !matches!(row.host_locator.as_ref(), Some(PersistedHostLocator::Known(at))
        if at.host_kind == HostKind::Herdr
            && at.host_session_id == location.named_session
            && at.execution_node.as_deref() == Some(location.execution_node.as_str())
            && at.pane.as_deref() == Some(location.pane_id.as_str()))
    {
        return Err("retired inflight pane differs".into());
    }
    let nonce = row
        .turn_nonce
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or("retired inflight has no turn nonce")?;
    let session = row
        .session_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or("retired inflight has no transcript session")?;
    let path = row
        .output_path
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or("retired inflight has no transcript path")?;
    let episode = Episode {
        user_message_id: row.effective_finalizer_turn_id(),
        turn_nonce: nonce.to_owned(),
        generation: row.born_generation,
        extra: Default::default(),
    };
    let target = json!({
        "host": "herdr",
        "owner": record.owner.logical_key,
        "root": location.socket_addr,
        "execution_nonce": record.execution_nonce,
    });
    history.try_retired_not_sent(
        &format!("{}/{}", provider.as_str(), record.owner.discord_token_hash),
        channel.get(),
        &episode,
        &target,
        (session, path),
    )
}
