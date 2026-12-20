#[cfg(any(test, feature = "test-support"))]
pub use super::terminal_handler::native_supply::source_binding::BindingRoot;
pub(in crate::services::discord) use super::terminal_handler::native_supply::source_binding::pin_channel_source;
use super::*;
use crate::services::discord::queue_io::input_owner::refusal::NoKey;
use crate::services::tui_input::human_frame::history::v2::native::Ticket;

pub async fn prepare_channel_input(
    shared: &Arc<SharedData>,
    key: TurnKey,
    actor: Option<&Arc<CancelToken>>,
    namespace: &str,
    ticket: &Ticket,
    owner: &crate::services::discord::native_owners::ChannelOwner,
) -> Result<(), NoKey> {
    if let Some(actor) = actor {
        let current = shared.mailbox(key.channel_id).snapshot().await;
        if ticket.channel_id != key.channel_id.get()
            || ticket.owning_episode.as_ref().is_none_or(|episode| {
                episode.user_message_id != key.user_msg_id
                    || episode.generation != key.generation
                    || !key.matches_episode_nonce(Some(episode.turn_nonce.as_str()))
            })
            || key.generation != shared.restart.current_generation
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
    if let Some(episode) = &ticket.owning_episode
        && let Some(context) = episode.extra.get("execution")
    {
        verify_hosted_target(shared, key, ticket, context).await?;
    }
    pin_channel_source(shared, namespace, ticket, owner).await
}

pub fn unwind_untouched_start(
    provider: &ProviderKind,
    channel: u64,
    anchor: u64,
    token: &CancelToken,
    context: Option<&serde_json::Value>,
) {
    use crate::services::discord::inflight::{
        InflightTurnIdentity, clear_store::identity::clear_episode_with,
    };
    let Some(nonce) = token.turn_nonce().filter(|n| !n.is_empty()) else {
        return;
    };
    if !crate::services::provider::herdr_before_start::seal_untouched_exit(token) {
        return;
    }
    let generation = crate::services::discord::runtime_store::process_generation();
    let outcome = clear_episode_with(
        provider,
        channel,
        |row| InflightTurnIdentity {
            user_msg_id: anchor,
            ..InflightTurnIdentity::from_state(row)
        },
        Some(nonce),
        |row| {
            row.born_generation == generation
                && context.is_none_or(|ctx| {
                    ctx["started_at"].as_str() == Some(row.started_at.as_str())
                        && ctx["tmux_session_name"].as_str() == row.tmux_session_name.as_deref()
                        && ctx["turn_start_offset"].as_u64() == row.turn_start_offset
                })
        },
    );
    tracing::info!(
        channel_id = channel,
        turn_nonce = nonce,
        ?outcome,
        "herdr start held before its first key: own row rewind"
    );
}

async fn verify_hosted_target(
    shared: &SharedData,
    key: TurnKey,
    ticket: &Ticket,
    context: &serde_json::Value,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    let target = &ticket.key["attempt"]["target"];
    if target["host"] != "herdr" {
        return Ok(());
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native hosted row pool unavailable")?;
    let HostedLookup::Found(observed) = load_hosted_execution_pg(
        pool,
        HostedLookupKey::SessionKey(
            context["session_key"]
                .as_str()
                .ok_or("native session key missing")?,
        ),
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
        || record.owner.provider != shared.provider.as_str()
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != key.channel_id.get().to_string()
        || target["owner"] != record.owner.logical_key
        || target["execution_nonce"] != record.execution_nonce
        || target["root"] != at.socket_addr
        || at.host != "herdr"
    {
        return Err("native hosted target changed".into());
    }
    Ok(())
}

pub async fn ingress_ready(shared: &SharedData, channel: ChannelId) -> bool {
    if !matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex) {
        return true;
    }
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return !crate::services::tui_o::writer::host::channel_accepts(channel.get());
    };
    match owners.existing(channel.get()).await {
        Ok(Some(owner)) => owner
            .lock()
            .await
            .settlement()
            .clear_fence()
            .is_none_or(|clear| clear.confirmed()),
        Ok(None) => true,
        Err(_) => false,
    }
}

pub fn adopt_legacy(
    active: &crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot,
) -> Result<(), crate::services::turn_orchestrator::native_settlement::StoreError> {
    use crate::services::discord::inflight::native_activation_custody;
    use crate::services::tui_input::human_frame::history::v2::native::legacy_activation_records;
    use crate::services::tui_o::writer::host::process_readiness;
    use crate::services::turn_orchestrator::native_settlement::{
        StoreError, boot::confirm_legacy_file,
    };
    let base = active.legacy_root()?;
    let history_path = base.join("runtime/injected_frames.json");
    let history = match std::fs::symlink_metadata(&history_path) {
        Ok(metadata) if metadata.is_file() => {
            confirm_legacy_file(base, &history_path)?;
            legacy_activation_records(&history_path, "claude").map_err(StoreError::Reservation)?
        }
        Ok(_) => {
            return Err(StoreError::Corrupt(
                "legacy native history not a file".into(),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(StoreError::Unconfirmed(error.to_string())),
    };
    let custody = native_activation_custody(base, &ProviderKind::Claude, |file| {
        confirm_legacy_file(base, file).map_err(LegacyCustodyError)
    })
    .map_err(|error| error.0)?;
    let writer = process_readiness();
    let mut records = std::collections::BTreeMap::new();
    for record in history
        .iter()
        .chain(&custody)
        .filter(|record| record.namespace == active.namespace())
    {
        let saved = &record.settlement;
        let channel = saved.ticket.channel_id;
        if writer.is_hosted(channel) {
            return Err(StoreError::Unconfirmed(format!(
                "legacy native writer still holds channel {channel}"
            )));
        }
        let slot = records
            .entry((channel, saved.ticket.key.to_string()))
            .or_insert(Some(record));
        if saved.outcome.is_some() || saved.cleanup_complete || saved.not_sent() {
            *slot = None;
        }
    }
    let mut live = std::collections::BTreeMap::new();
    for record in records.into_values().flatten() {
        let saved = &record.settlement;
        let ticket = &saved.ticket;
        let channel = ticket.channel_id;
        if saved.extra.get("any_key") == Some(&serde_json::Value::Bool(true))
            && !saved.extra.contains_key("control_intent")
            && let Ok(evidence) = record.evidence()
            && evidence.candidate
            && evidence.barrier.is_none()
            && let Ok(Some(_)) =
                super::active_supply::capture_row(&ProviderKind::Claude, channel, ticket)
            && let Some(ordinal) =
                super::terminal_handler::native_supply::source_binding::legacy_ordinal(ticket)
        {
            live.entry(channel)
                .and_modify(|entry| *entry = None)
                .or_insert(Some((evidence, ordinal)));
        }
    }
    active.adopt_legacy_queues(
        |channel| writer.is_hosted(channel),
        |channel| live.remove(&channel).flatten(),
    )
}

struct LegacyCustodyError(crate::services::turn_orchestrator::native_settlement::StoreError);

impl From<String> for LegacyCustodyError {
    fn from(reason: String) -> Self {
        Self(crate::services::turn_orchestrator::native_settlement::StoreError::Reservation(reason))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;
    use crate::services::turn_orchestrator::native_settlement::{AttemptId, boot::ActivationRoot};
    use crate::services::turn_orchestrator::{
        PendingQueueItem, queued_head::v2_types::PreparedPayload,
    };
    use std::path::Path;

    pub fn activate(shared: &SharedData, base: &Path) {
        use crate::services::discord::shared_state::ChannelOwners;
        let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(base).unwrap();
        let namespace = format!("{}/{}", shared.provider.as_str(), shared.token_hash);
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
