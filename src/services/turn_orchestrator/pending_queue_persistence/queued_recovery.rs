use super::super::queued_head::{
    compat::{self, SnapshotRead},
    v2::file,
};
use super::{
    ChannelId, Instant, MessageId, PendingQueueRecovery, ProviderKind, RECOVERY_LOG_TARGET,
    STALE_PENDING_QUEUE_TMP_AGE, SystemTime, cleanup_stale_pending_queue_tmp_files_in_dir, fs,
    pending_dispatch_marker_channel_id, pending_queue_items_to_interventions, pending_queue_root,
};
use crate::logging::observation::{Change, Observations, log_observation};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::LazyLock;

#[cfg(test)]
#[path = "queued_recovery_tests.rs"]
mod tests;

#[derive(Default)]
pub struct SnapshotCatalog {
    pub snapshots: HashMap<ChannelId, SnapshotRead>,
    pub(crate) quarantined: Vec<(ChannelId, String)>,
    pub(crate) scan_errors: Vec<String>,
}

pub(crate) enum QuarantineReason {
    ReadOnlyV2(usize),
    FileError(String),
}

pub fn load_pending_queues_checked(
    provider: &ProviderKind,
    token_hash: &str,
) -> PendingQueueRecovery {
    // V1 recovery clears stale writer temp files just before its scan; the catalog itself only reads.
    if let Some(root) = pending_queue_root() {
        let _ = cleanup_stale_pending_queue_tmp_files_in_dir(
            provider,
            token_hash,
            &root.join(provider.as_str()).join(token_hash),
            SystemTime::now(),
            STALE_PENDING_QUEUE_TMP_AGE,
        );
    }
    let catalog = read_catalog(provider, token_hash);
    let mut recovery = PendingQueueRecovery {
        quarantined: catalog
            .quarantined
            .into_iter()
            .map(|(channel, error)| (channel, QuarantineReason::FileError(error)))
            .collect(),
        scan_errors: catalog.scan_errors,
        ..Default::default()
    };
    let reference_instant = Instant::now();
    let reference_wall_time = SystemTime::now();
    for (channel, snapshot) in catalog.snapshots {
        let items = match snapshot {
            SnapshotRead::Legacy(items, meta) => {
                if items.is_empty() && meta.as_deref().is_some_and(super::SnapshotMeta::is_set) {
                    tracing::debug!(%channel, "metadata-only queue remains in recovery catalog");
                }
                items
            }
            // Only retained inputs no owner owes leave this file input-free; any other V2 file
            // keeps its quarantine report as before.
            SnapshotRead::ReadOnlyV2(ref v2)
                if (!v2.retained_inputs.is_empty()
                    || !v2.refused_inputs.is_empty()
                    || !v2.refused_fronts.is_empty()
                    || v2.unfinished_handoff.is_some())
                    && !snapshot.v2_holds_input() =>
            {
                recovery.v2_idle.push(channel);
                continue;
            }
            SnapshotRead::ReadOnlyV2(snapshot) => {
                recovery.quarantined.push((
                    channel,
                    QuarantineReason::ReadOnlyV2(snapshot.retained_inputs.len()),
                ));
                continue;
            }
        };
        if let Some(override_id) = items.iter().find_map(|item| item.override_channel_id) {
            recovery
                .overrides
                .insert(channel, ChannelId::new(override_id));
        }
        let interventions =
            pending_queue_items_to_interventions(items, reference_wall_time, reference_instant);
        if !interventions.is_empty() {
            recovery.queues.insert(channel, interventions);
        }
    }
    recovery
}

/// Channels whose V2 queue file still holds an input, or for Claude a pre-key source pin, for the
/// boot recovery that re-adopts them. Any other file stays untouched until the channel's next input.
#[cfg(unix)]
pub fn v2_channels(provider: &ProviderKind, token_hash: &str) -> Vec<ChannelId> {
    // Receipts and the admission sequence are history the untouched file keeps for that owner.
    read_catalog(provider, token_hash)
        .snapshots
        .into_iter()
        .filter_map(|(channel, snapshot)| v2_boots(provider, &snapshot).then_some(channel))
        .collect()
}

#[cfg(unix)]
fn v2_boots(provider: &ProviderKind, snapshot: &SnapshotRead) -> bool {
    snapshot.v2_holds_input()
        || has_clear_postprocess(snapshot)
        || (*provider == ProviderKind::Claude
            && (snapshot.unfinished_claude_handoff() || snapshot.v2_owes_source_ack()))
}

fn has_clear_postprocess(snapshot: &SnapshotRead) -> bool {
    matches!(snapshot, SnapshotRead::ReadOnlyV2(v2) if v2.has_clear_postprocess())
}

pub fn clear_replay_channels(
    provider: &ProviderKind,
    token_hash: &str,
) -> std::collections::HashSet<ChannelId> {
    let catalog = read_catalog(provider, token_hash);
    catalog
        .snapshots
        .into_iter()
        .filter_map(|(channel, snapshot)| has_clear_postprocess(&snapshot).then_some(channel))
        .chain(catalog.quarantined.into_iter().map(|(channel, _)| channel))
        .collect()
}

/// The boot census includes unreadable files. Until they can be read, they might still owe
/// clear replay and cannot be omitted merely because the earlier read failed.
#[cfg(unix)]
pub fn v2_boot_channels(provider: &ProviderKind, token_hash: &str) -> Vec<ChannelId> {
    let catalog = read_catalog(provider, token_hash);
    catalog
        .snapshots
        .into_iter()
        .filter_map(|(channel, snapshot)| {
            let native = *provider == ProviderKind::Claude
                && matches!(&snapshot, SnapshotRead::ReadOnlyV2(v2) if !v2.refused_inputs.is_empty() || !v2.unkeyed_attempts.is_empty());
            (v2_boots(provider, &snapshot) || native).then_some(channel)
        })
        .chain(catalog.quarantined.into_iter().map(|(channel, _)| channel))
        .collect()
}

/// A visible obligation is enough to defer replay. A missing file has no obligation and an
/// unreadable file cannot authorize replay. Completion still requires the owner's durable view.
pub fn clear_replay_blocked(provider: &ProviderKind, token_hash: &str, channel: ChannelId) -> bool {
    let Some(path) = super::pending_queue_file_path(provider, token_hash, channel) else {
        return true;
    };
    match fs::read_to_string(path) {
        Ok(raw) => compat::inspect(&raw).map_or(true, |snapshot| has_clear_postprocess(&snapshot)),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// Source IDs supported by a confirmed V2 snapshot.
#[derive(Default)]
pub struct V2HeldSources {
    /// Queued, attempted or retained inputs the owner still owes a delivery.
    pub owed: Vec<u64>,
    /// Inputs settled, refused for good, or retained after the owner's delivery obligation ended.
    pub delivered: Vec<u64>,
}

pub fn v2_held_sources(
    provider: &ProviderKind,
    token_hash: &str,
    channel: ChannelId,
) -> Result<V2HeldSources, String> {
    let Some(SnapshotRead::ReadOnlyV2(snapshot)) = confirmed_queue(provider, token_hash, channel)?
    else {
        return Ok(V2HeldSources::default());
    };
    Ok(v2_held_sources_in(&snapshot))
}

pub fn v2_held_sources_in(
    snapshot: &super::super::queued_head::v2_types::SnapshotV2,
) -> V2HeldSources {
    let ids = |item: &super::PendingQueueItem| match item.source_message_ids.as_slice() {
        [] => vec![item.message_id],
        ids => ids.to_vec(),
    };
    let attempted = snapshot
        .head_injection
        .iter()
        .flat_map(|input| input.members());
    let mut owed: Vec<u64> = snapshot
        .items
        .iter()
        .chain(attempted)
        .flat_map(ids)
        .collect();
    let mut delivered = Vec::new();
    for entry in &snapshot.retained_inputs {
        let held = if entry.owed_to_owner() {
            &mut owed
        } else {
            &mut delivered
        };
        held.extend(entry.input.members().flat_map(ids));
    }
    let settled = snapshot.terminal_identities.iter();
    let refused = (snapshot.refused_inputs.iter().flat_map(|r| &r.members))
        .chain(snapshot.refused_fronts.iter().flat_map(|r| &r.members));
    let settled = (settled.map(|terminal| &terminal.identity))
        .chain(refused.map(|member| &member.identity))
        .flat_map(|identity| identity.sources.iter().map(|s| s.message_id));
    // An id still owed stays owed even when an earlier delivery of it settled.
    delivered.extend(settled);
    delivered.retain(|id| !owed.contains(id));
    V2HeldSources { owed, delivered }
}

pub fn queue_holds_source(
    provider: &ProviderKind,
    token_hash: &str,
    channel: ChannelId,
    message: MessageId,
) -> Result<bool, String> {
    let snapshot = confirmed_queue(provider, token_hash, channel)?;
    Ok(match snapshot {
        Some(SnapshotRead::Legacy(items, _)) => items.iter().any(|item| {
            item.message_id == message.get() || item.source_message_ids.contains(&message.get())
        }),
        Some(SnapshotRead::ReadOnlyV2(v2)) => v2_source_held(&v2),
        None => false,
    })
}

pub(in crate::services::turn_orchestrator) fn v2_source_held(
    snapshot: &super::super::queued_head::v2_types::SnapshotV2,
) -> bool {
    snapshot.holds_input()
        || snapshot.unfinished_handoff.is_some()
        || !snapshot.source_bindings.is_empty()
}

fn confirmed_queue(
    provider: &ProviderKind,
    token_hash: &str,
    channel: ChannelId,
) -> Result<Option<SnapshotRead>, String> {
    let path = super::pending_queue_file_path(provider, token_hash, channel)
        .ok_or("pending queue root unavailable")?;
    file::confirmed_snapshot(&path, &format!("{}/{token_hash}", provider.as_str()))
}

pub fn read_catalog(provider: &ProviderKind, token_hash: &str) -> SnapshotCatalog {
    let mut recovery = SnapshotCatalog::default();
    let Some(root) = pending_queue_root() else {
        return recovery;
    };
    let dir = root.join(provider.as_str()).join(token_hash);
    let entries = match read_queue_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return recovery,
        Err(error) => {
            recovery
                .scan_errors
                .push(format!("read_dir {}: {error}", dir.display()));
            return recovery;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                recovery
                    .scan_errors
                    .push(format!("scan {}: {error}", dir.display()));
                continue;
            }
        };
        let path = entry.path();
        if pending_dispatch_marker_channel_id(&path).is_some() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let channel_id: u64 = match path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse().ok())
        {
            Some(id) => id,
            None => continue,
        };
        let items = match fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))
            .and_then(|content| compat::inspect(&content))
        {
            Ok(items) => items,
            Err(error) => {
                recovery
                    .quarantined
                    .push((ChannelId::new(channel_id), error));
                continue;
            }
        };
        recovery.snapshots.insert(ChannelId::new(channel_id), items);
    }
    recovery
}

fn read_queue_dir(dir: &super::Path) -> io::Result<fs::ReadDir> {
    fs::read_dir(dir)
}

pub(super) fn report_recovery(
    provider: &ProviderKind,
    token_hash: &str,
    loaded: &PendingQueueRecovery,
) {
    report_scan_errors(provider, &loaded.scan_errors);
    report_quarantines(provider, token_hash, loaded);
    for channel in &loaded.v2_idle {
        tracing::info!(
            target: RECOVERY_LOG_TARGET,
            channel_id = channel.get(),
            "pending queue recovery left a V2 file holding no input"
        );
    }
}

fn report_quarantines(provider: &ProviderKind, token_hash: &str, loaded: &PendingQueueRecovery) {
    type Queue = (ProviderKind, String, ChannelId);
    static OBSERVATIONS: LazyLock<Observations<Queue, usize>> =
        LazyLock::new(Observations::default);

    let mut readonly = Vec::new();
    let mut file_errors = Vec::new();
    let mut quarantined = HashSet::new();
    for &(channel, ref reason) in &loaded.quarantined {
        quarantined.insert(channel);
        match reason {
            QuarantineReason::ReadOnlyV2(retained_inputs) => {
                readonly.push((channel, *retained_inputs))
            }
            QuarantineReason::FileError(error) => file_errors.push((channel, error)),
        }
    }

    // A complete scan can clear a channel's observation. An unreadable file stays quarantined.
    let changes = OBSERVATIONS.retain_and_record(
        |(seen_provider, seen_hash, channel)| {
            !loaded.scan_errors.is_empty()
                || seen_provider != provider
                || seen_hash != token_hash
                || quarantined.contains(channel)
        },
        readonly.iter().map(|&(channel, retained_inputs)| {
            (
                (provider.clone(), token_hash.to_owned(), channel),
                retained_inputs,
            )
        }),
    );
    if loaded.quarantined.is_empty() {
        return;
    }

    let summary =
        if file_errors.is_empty() && changes.iter().all(|&change| change == Change::Repeated) {
            Change::Repeated
        } else {
            Change::Changed
        };
    log_observation!(
        summary, WARN, target: RECOVERY_LOG_TARGET,
        provider = provider.as_str(),
        quarantined_channels = loaded.quarantined.len(),
        "pending queue recovery kept quarantined channels"
    );
    for (channel, error) in file_errors {
        tracing::warn!(target: RECOVERY_LOG_TARGET, channel_id = channel.get(), %error, "pending queue recovery quarantined channel");
    }
    for ((channel, retained_inputs), change) in readonly.into_iter().zip(changes) {
        log_observation!(
            change, WARN, target: RECOVERY_LOG_TARGET,
            channel_id = channel.get(),
            error = %format_args!("queue V2 is read-only: {retained_inputs} retained inputs"),
            "pending queue recovery quarantined channel"
        );
    }
}

fn report_scan_errors(provider: &ProviderKind, errors: &[String]) {
    if errors.is_empty() {
        return;
    }
    tracing::warn!(
        provider = provider.as_str(),
        scan_errors = errors.len(),
        "pending queue recovery scan errors"
    );
    for error in errors {
        tracing::warn!(provider = provider.as_str(), %error, "pending queue recovery scan error");
    }
}
