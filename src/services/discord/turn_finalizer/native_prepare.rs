#[cfg(any(test, feature = "test-support"))]
pub use super::terminal_handler::native_supply::source_binding::BindingRoot;
pub(in crate::services::discord) use super::terminal_handler::native_supply::source_binding::pin_channel_source;
use super::*;
use crate::services::tui_input::human_frame::history::v2::native::Ticket;

pub async fn prepare_channel_input(
    shared: &Arc<SharedData>,
    key: TurnKey,
    actor: Option<&Arc<CancelToken>>,
    namespace: &str,
    ticket: &Ticket,
    owner: &super::native_effects::ChannelOwner,
) -> Result<(), String> {
    if let Some(actor) = actor {
        let current = shared.mailbox(key.channel_id).snapshot().await;
        if key.generation != shared.restart.current_generation
            || current.active_user_message_id.map(|id| id.get()) != Some(key.user_msg_id)
            || !key.matches_episode_nonce(current.active_turn_nonce.as_deref())
            || !current
                .cancel_token
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, actor))
        {
            return Err("native primary actor changed".into());
        }
    }
    bind_hosted_row(shared, key, actor, ticket).await?;
    pin_channel_source(shared, namespace, ticket, owner).await?;
    if actor.is_some() {
        verify_v4_primary_row(key, ticket, &shared.token_hash)?;
    }
    Ok(())
}

/// Installs the canonical physical identity before a primary's first key, under the row CAS.
pub(in crate::services::discord) async fn bind_hosted_row(
    shared: &Arc<SharedData>,
    key: TurnKey,
    actor: Option<&Arc<CancelToken>>,
    ticket: &Ticket,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    let target = &ticket.key["attempt"]["target"];
    if actor.is_none() || target["host"] != "herdr" {
        return Ok(());
    }
    let Some(row) = super::super::inflight::load_inflight_state_read_only_result(
        &ProviderKind::Claude,
        key.channel_id.get(),
    )?
    else {
        return Ok(());
    };
    if let Some(nonce) = &row.hosted_execution_nonce {
        return (target["execution_nonce"] == *nonce)
            .then_some(())
            .ok_or_else(|| "native hosted row nonce changed".into());
    }
    if key.generation != shared.restart.current_generation
        || row.provider != "claude"
        || row.channel_id != key.channel_id.get()
        || row.effective_finalizer_turn_id() != key.user_msg_id
        || row.born_generation != key.generation
        || !key.matches_episode_nonce(row.turn_nonce.as_deref())
        || row.hosted_record_id.is_some()
        || row.host_locator.is_some()
    {
        return Err("native hosted row episode changed".into());
    }
    let current = shared.mailbox(key.channel_id).snapshot().await;
    if current.active_user_message_id.map(|id| id.get()) != Some(key.user_msg_id)
        || !key.matches_episode_nonce(current.active_turn_nonce.as_deref())
        || !current
            .cancel_token
            .as_ref()
            .zip(actor)
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    {
        return Err("native hosted actor changed".into());
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native hosted row pool unavailable")?;
    let HostedLookup::Found(observed) = load_hosted_execution_pg(
        pool,
        HostedLookupKey::SessionKey(row.session_key.as_deref().ok_or("native row key missing")?),
    )
    .await
    else {
        return Err("native hosted row unreadable".into());
    };
    let HostedRecord::Known(record) = &observed.record else {
        return Err("native hosted row unknown".into());
    };
    let at = record
        .location
        .as_ref()
        .ok_or("native hosted location missing")?;
    if !matches!(record.state, HostedState::Pending | HostedState::Bound)
        || record.expected.is_none()
        || record.owner.provider != "claude"
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != key.channel_id.get().to_string()
        || target["owner"] != record.owner.logical_key
        || target["execution_nonce"] != record.execution_nonce
        || target["root"] != at.socket_addr
        || at.host != "herdr"
    {
        return Err("native hosted target changed".into());
    }
    let source = &ticket.key["attempt"]["source"];
    let session = source["session_id"]
        .as_str()
        .or_else(|| source["expected_session_id"].as_str())
        .ok_or("native hosted session missing")?;
    let path = source["transcript"]
        .as_str()
        .or_else(|| source["expected_transcript"].as_str())
        .ok_or("native hosted transcript missing")?;
    let mut next = row.clone();
    next.hosted_record_id = Some(observed.session_id());
    next.hosted_execution_nonce = Some(record.execution_nonce.clone());
    next.host_locator = Some(
        serde_json::from_value(serde_json::json!({
            "host_kind":"herdr", "host_session_id":at.named_session,
            "pane":at.pane_id, "execution_node":at.execution_node,
        }))
        .map_err(|e| e.to_string())?,
    );
    next.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    next.tmux_session_name = Some(record.owner.logical_key.clone());
    next.session_id = Some(session.into());
    next.output_path = Some(path.into());
    // The PG lock pins the canonical record while the file CAS preserves any successor row.
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let raw: Option<Option<serde_json::Value>> =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE id = $1 FOR SHARE")
            .bind(observed.session_id())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    if raw.flatten().as_ref() != Some(&serde_json::to_value(record).map_err(|e| e.to_string())?) {
        return Err("native hosted record superseded".into());
    }
    let expected = super::super::inflight::InflightTurnIdentity::from_state(&row);
    let outcome = super::super::inflight::stamp_runtime_handoff_if_matches_identity(
        (&row, &mut next),
        &expected,
        "native_prepare::bind_hosted_row",
    );
    tx.commit().await.map_err(|e| e.to_string())?;
    (outcome == super::super::inflight::GuardedSaveOutcome::Saved)
        .then_some(())
        .ok_or_else(|| format!("native hosted row CAS refused: {outcome:?}"))
}

fn verify_v4_primary_row(key: TurnKey, ticket: &Ticket, token_hash: &str) -> Result<(), String> {
    use crate::services::discord::inflight;
    let root = inflight::inflight_runtime_root().ok_or("native runtime root missing")?;
    let path = inflight::inflight_state_path(&root, &ProviderKind::Claude, key.channel_id.get());
    let _lock = inflight::try_lock_inflight_state_path(&path)?;
    let row = inflight::load_inflight_state_read_only_result(
        &ProviderKind::Claude,
        key.channel_id.get(),
    )?
    .ok_or("native primary projection missing before first key")?;
    let execution = ticket.key["attempt"]["target"]["execution_nonce"]
        .as_str()
        .filter(|nonce| !nonce.is_empty())
        .ok_or("native primary execution missing before first key")?;
    if row.provider != "claude"
        || inflight::row_removed::projection_token(&row) != Some(token_hash)
        || row.channel_id != key.channel_id.get()
        || row.effective_finalizer_turn_id() != key.user_msg_id
        || row.born_generation != key.generation
        || !key.matches_episode_nonce(row.turn_nonce.as_deref())
        || row.hosted_execution_nonce.as_deref() != Some(execution)
        || row.rebind_origin
        || row.restart_mode.is_some()
    {
        return Err("native primary projection changed before first key".into());
    }
    Ok(())
}

pub async fn ingress_ready(shared: &SharedData, channel: ChannelId) -> bool {
    if shared.provider != ProviderKind::Claude {
        return true;
    }
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return !crate::services::tui_o::writer::host::channel_accepts(channel.get());
    };
    match owners.existing(channel.get()).await {
        Ok(Some(owner)) => !owner.lock().await.restart_holds_ingress(),
        Ok(None) => true,
        Err(_) => false,
    }
}

pub(super) fn owns_attempt(
    state: &crate::services::turn_orchestrator::native_settlement::ChannelSettlement,
    key: TurnKey,
) -> Option<bool> {
    use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
    state
        .attempts()
        .filter_map(|(_, attempt)| {
            let episode = attempt.attribution.as_ref()?.owning_episode.as_ref()?;
            (episode.generation == key.generation
                && (key.user_msg_id == 0 || episode.user_message_id == key.user_msg_id)
                && key.matches_episode_nonce(Some(&episode.turn_nonce)))
            .then(|| {
                matches!(
                    attempt.phase,
                    AttemptPhase::Planned { .. }
                        | AttemptPhase::Bound { .. }
                        | AttemptPhase::Keyed { .. }
                        | AttemptPhase::Receipted { .. }
                        | AttemptPhase::Barriered { .. }
                        | AttemptPhase::OutcomeCommitted { .. }
                )
            })
        })
        .reduce(|left, right| left || right)
}

pub(in crate::services::discord) async fn episode(
    shared: &SharedData,
    key: TurnKey,
) -> Result<Option<bool>, String> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(None);
    };
    let Some(owner) = owners.existing(key.channel_id.get()).await? else {
        return Ok(None);
    };
    Ok(owns_attempt(owner.lock().await.settlement(), key))
}

pub(super) fn holds_finalizer(shared: &SharedData, provider: &ProviderKind, key: TurnKey) -> bool {
    if *provider != ProviderKind::Claude {
        return false;
    }
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return false;
    };
    let channel = key.channel_id.get();
    match owners.opened(channel) {
        Some(owner) => owner.try_lock().map_or(true, |store| {
            owns_attempt(store.settlement(), key).is_some()
        }),
        None => owners.knows(channel),
    }
}

pub async fn holds_row(
    shared: &SharedData,
    row: &super::super::inflight::InflightTurnState,
) -> bool {
    if row.provider != ProviderKind::Claude.as_str() {
        return false;
    }
    let key = TurnKey::new(
        ChannelId::new(row.channel_id),
        row.effective_finalizer_turn_id(),
        row.born_generation,
    )
    .with_episode_nonce(row.turn_nonce.as_deref());
    !matches!(episode(shared, key).await, Ok(None))
}

pub fn legacy_quiescent(
    owned: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    base: &std::path::Path,
    namespace: &str,
) -> Result<(), String> {
    use crate::services::discord::inflight::native_activation_custody;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_input::human_frame::history::v2::native::{
        Disposition, Settlement, legacy_activation_records,
    };
    use crate::services::tui_o::writer::host::process_readiness;
    use crate::services::turn_orchestrator::native_settlement::boot::{
        confirm_legacy_file, legacy_queue_quiescent,
    };

    let base = base.canonicalize().map_err(|error| error.to_string())?;
    if !owned.covers(&base) || !namespace.starts_with("claude/") {
        return Err("legacy native settlement scope mismatch".into());
    }
    let history_path = base.join("runtime/injected_frames.json");
    let history = match std::fs::symlink_metadata(&history_path) {
        Ok(metadata) if metadata.is_file() => {
            if history_path
                .canonicalize()
                .map_err(|error| error.to_string())?
                != history_path
            {
                return Err("legacy native history not owned".into());
            }
            let history = legacy_activation_records(&history_path, "claude")?;
            confirm_legacy_file(&base, &history_path)?;
            history
        }
        Ok(_) => return Err("legacy native history not a file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.to_string()),
    };
    let custody = native_activation_custody(owned, &base, &ProviderKind::Claude)?;
    let writer = process_readiness();
    let complete = |saved: &Settlement| {
        if saved.not_sent() {
            return saved.outcome.is_none()
                && !saved.cleanup_complete
                && saved.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
                && !saved.extra.contains_key("control_intent");
        }
        saved.cleanup_complete
            && saved
                .outcome
                .as_ref()
                .is_some_and(|outcome| match &outcome.disposition {
                    Disposition::WithdrawnNotExecuted => saved.withdrawal_notice,
                    Disposition::TransferredUnverified => false,
                    _ => true,
                })
    };
    let outstanding =
        |channel| format!("legacy native settlement still owes work in channel {channel}");
    let same_identity = |current: &Settlement, captured: &Settlement| {
        let (exact, old) = (&current.ticket, &captured.ticket);
        exact.channel_id == old.channel_id
            && exact.key == old.key
            && exact.owning_episode == old.owning_episode
            && exact.extra == old.extra
            && old
                .source
                .as_ref()
                .is_none_or(|source| exact.source.as_ref() == Some(source))
            && captured
                .outcome
                .as_ref()
                .is_none_or(|outcome| current.outcome.as_ref() == Some(outcome))
            && (!captured.not_sent() || current.not_sent())
            && (captured.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
                || !current.not_sent())
    };
    let mut exact = std::collections::BTreeMap::new();
    let key = |scope: &str, saved: &Settlement| {
        serde_json::to_string(&saved.ticket.key)
            .map(|attempt| (scope.to_owned(), saved.ticket.channel_id, attempt))
            .map_err(|error| error.to_string())
    };
    for record in &history {
        let saved = &record.settlement;
        let channel = saved.ticket.channel_id;
        if writer.is_hosted(channel)
            || !complete(saved)
            || exact
                .insert(key(&record.namespace, saved)?, saved)
                .is_some()
        {
            return Err(outstanding(channel));
        }
    }
    for record in custody.iter().filter(|row| complete(&row.settlement)) {
        let saved = &record.settlement;
        match exact.entry(key(&record.namespace, saved)?) {
            std::collections::btree_map::Entry::Occupied(mut current) => {
                if !same_identity(current.get(), saved) {
                    if !same_identity(saved, current.get()) {
                        return Err(outstanding(saved.ticket.channel_id));
                    }
                    current.insert(saved);
                }
            }
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(saved);
            }
        }
    }
    for record in &custody {
        let saved = &record.settlement;
        let channel = saved.ticket.channel_id;
        let captured = exact.get(&key(&record.namespace, saved)?);
        if writer.is_hosted(channel)
            || !captured.is_some_and(|current| same_identity(current, saved))
        {
            return Err(outstanding(channel));
        }
    }
    let settled = exact
        .into_iter()
        .filter(|((scope, _, _), _)| scope == namespace)
        .map(|(_, saved)| (saved.ticket.channel_id, saved.ticket.key.clone()))
        .collect::<Vec<_>>();
    legacy_queue_quiescent(owned, &base, namespace, &settled, |channel| {
        writer.is_hosted(channel)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) mod fixtures {
    use super::*;
    use crate::services::turn_orchestrator::native_settlement::{AttemptId, boot::ActivationRoot};
    use crate::services::turn_orchestrator::{
        PendingQueueItem, queued_head::v2_types::PreparedPayload,
    };
    use std::path::Path;

    pub fn activate(shared: &SharedData, base: &Path) {
        use super::super::native_effects::ChannelOwners;
        let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(base).unwrap();
        let namespace = format!("claude/{}", shared.token_hash);
        let active = ActivationRoot::activate(&root, base, &namespace, || Ok(())).unwrap();
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );
    }

    pub async fn keyed(shared: &SharedData, ticket: &Ticket, nonce: &str) -> AttemptId {
        use crate::services::tui_input::human_frame::history::v2::native::Intent;
        use sha2::{Digest, Sha256};
        let source = ticket.source.as_ref().unwrap();
        let channel = ChannelId::new(ticket.channel_id);
        let episode = ticket.owning_episode.clone().unwrap();
        let identity = serde_json::json!({
            "author_id": 7, "message_id": episode.user_message_id, "channel_id": ticket.channel_id,
            "queued_generation": 1, "text": "한국어 원본 입력"
        });
        let original: PendingQueueItem = serde_json::from_value(identity).unwrap();
        let attempt = serde_json::from_value(serde_json::json!({
            "nonce": nonce, "provider": "claude", "target": source.target,
            "source": {"kind": "existing", "session_id": source.session_id,
                "transcript": source.transcript, "file": source.file, "offset": source.offset}
        }))
        .unwrap();
        let mailbox = shared.mailbox(channel);
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared,
            &ProviderKind::Claude,
            channel,
        );
        mailbox
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let item = original.clone();
        let key = mailbox
            .v2_request(move |slot| {
                let slot = slot.as_mut().unwrap();
                assert!(slot.enqueue(&item)?);
                let digest = hex::encode(Sha256::digest(item.text.as_bytes()));
                slot.reserve(
                    attempt,
                    PreparedPayload {
                        frame: item.text,
                        digest,
                        attribution: Intent::Primary(episode).attribution(&[]),
                        followers: Vec::new(),
                    },
                )
            })
            .await
            .unwrap();
        let owners = shared.restart.native_channel_owners.get().unwrap();
        let owner = owners.channel(channel.get()).await.unwrap();
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let (id, permit) = owner
            .lock()
            .await
            .prepare_first_key(&mailbox, &key, &original, now)
            .await
            .unwrap();
        drop(permit.consume(&key).unwrap());
        owners
            .bind_source_for_tests(channel.get(), &id, source.clone(), 1)
            .await
            .unwrap();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .approve_native_first_key(&key, &|| now)
            })
            .await
            .unwrap();
        let mut store = owner.lock().await;
        store.authorize_first_key(&id).await.unwrap();
        store.retain_native_custody(&mailbox, &id).await.unwrap();
        id
    }
}
