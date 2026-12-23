#[cfg(any(test, feature = "test-support"))]
pub use super::terminal_handler::native_supply::source_binding::BindingRoot;
pub(in crate::services::discord) use super::terminal_handler::native_supply::source_binding::pin_channel_source;
use super::*;
use crate::services::discord::queue_io::input_owner::refusal::NoKey;
use crate::services::tui_input::human_frame::history::v2::native::{RestoredRecord, Ticket};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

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
        verify_hosted_target(shared, key, ticket, &context).await?;
    }
    pin_channel_source(shared, namespace, ticket, owner).await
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
    let target = ticket.key.target();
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
    for record in history
        .iter()
        .chain(&custody)
        .filter(|record| record.namespace == active.namespace())
    {
        let channel = record.settlement.ticket.channel_id;
        if writer.is_hosted(channel) {
            return Err(StoreError::Unconfirmed(format!(
                "legacy native writer still holds channel {channel}"
            )));
        }
    }
    active.adopt_legacy_queues(|channel| writer.is_hosted(channel), |_| None)
}

fn revision_index(name: &std::ffi::OsStr) -> Option<u32> {
    name.to_str()?.strip_prefix("rev-")?.parse().ok()
}

fn native_activation_custody<E: From<String>>(
    base: &Path,
    provider: &ProviderKind,
    confirm: impl Fn(&Path) -> Result<(), E>,
) -> Result<Vec<RestoredRecord>, E> {
    use std::fs;
    let refuse = |detail: &str| E::from(detail.to_owned());
    let sha = |bytes: &[u8]| hex::encode(Sha256::digest(bytes));
    let custody = base.join("runtime/discord_custody").join(provider.as_str());
    for parent in custody.ancestors().take_while(|dir| *dir != base) {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if !metadata.is_dir() => {
                return Err(refuse("native custody root escaped its owner"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string().into()),
        }
    }
    match custody.canonicalize() {
        Ok(actual) if actual == custody => {}
        Ok(_) => return Err(refuse("native custody root escaped its owner")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string().into()),
    }
    let mut records = Vec::new();
    for episode in fs::read_dir(custody).map_err(|e| e.to_string())? {
        let episode = episode.map_err(|e| e.to_string())?;
        let kind = episode.file_type().map_err(|e| e.to_string())?;
        if !kind.is_dir() {
            if kind.is_file() && episode.file_name() == ".DS_Store" {
                continue;
            }
            return Err(refuse("native custody episode is not a directory"));
        }
        let mut revisions: Vec<_> = fs::read_dir(episode.path())
            .and_then(Iterator::collect)
            .map_err(|e| e.to_string())?;
        revisions.sort_by_key(|entry| std::cmp::Reverse(revision_index(&entry.file_name())));
        for revision in revisions {
            if !revision.file_name().to_string_lossy().starts_with("rev-") {
                continue;
            }
            if !revision.file_type().map_err(|e| e.to_string())?.is_dir() {
                return Err(refuse("native custody revision is not a directory"));
            }
            let manifest = revision.path().join("manifest.json");
            match fs::symlink_metadata(&manifest) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => return Err(refuse("native custody manifest is not a file")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    for file in fs::read_dir(revision.path()).map_err(|e| e.to_string())? {
                        if file
                            .map_err(|e| e.to_string())?
                            .file_name()
                            .to_string_lossy()
                            .ends_with("-native_input.json")
                        {
                            return Err(refuse("native custody manifest missing"));
                        }
                    }
                    continue;
                }
                Err(error) => return Err(error.to_string().into()),
            }
            let value: Value =
                serde_json::from_slice(&fs::read(&manifest).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let entries = value["entries"]
                .as_array()
                .ok_or_else(|| refuse("native custody entries missing"))?;
            for entry in entries.iter().filter(|e| e["kind"] == "native_input") {
                if value["complete"] != true || !entry["error"].is_null() {
                    return Err(refuse("native custody copy incomplete"));
                }
                let name = entry["copy"]
                    .as_str()
                    .ok_or_else(|| refuse("native custody copy missing"))?;
                if Path::new(name).components().count() != 1
                    || !name.ends_with("-native_input.json")
                {
                    return Err(refuse("native custody copy path invalid"));
                }
                let copy = revision.path().join(name);
                if !fs::symlink_metadata(&copy)
                    .map_err(|e| e.to_string())?
                    .is_file()
                {
                    return Err(refuse("native custody copy is not a file"));
                }
                let bytes = fs::read(&copy).map_err(|e| format!("{}: {e}", copy.display()))?;
                if entry["sha256"].as_str() != Some(sha(&bytes).as_str()) {
                    return Err(refuse("native custody digest mismatch"));
                }
                let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                let record = RestoredRecord::decode_for_activation(value)?;
                let ticket = &record.settlement.ticket;
                let message = ticket
                    .owning_episode
                    .as_ref()
                    .map(|e| e.user_message_id)
                    .or_else(|| ticket.key.primary())
                    .ok_or_else(|| refuse("native custody identity missing"))?;
                let key = json!({ "provider": provider.as_str(), "channel_id": ticket.channel_id,
                    "anchor_id": message, "anchorless": null });
                if ticket.key.provider() != Some(provider.as_str())
                    || episode.file_name().to_str()
                        != Some(sha(key.to_string().as_bytes()).as_str())
                {
                    return Err(refuse("native custody episode mismatch"));
                }
                confirm(&copy)?;
                confirm(&manifest)?;
                records.push(record);
            }
        }
    }
    Ok(records)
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
