use super::super::queued_head::compat::{self, SnapshotRead, V2HeldSources};
use super::{ChannelId, ProviderKind};
use super::{
    RECOVERY_LOG_TARGET, STALE_PENDING_QUEUE_TMP_AGE, cleanup_stale_pending_queue_tmp_files_in_dir,
    pending_queue_root, warn_legacy_pending_queue_files,
};
use crate::logging::observation::{Change, log_observation};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::{fs, time::SystemTime};

#[cfg(test)]
#[path = "queued_recovery_tests.rs"]
mod tests;

#[derive(Default)]
pub struct SnapshotCatalog {
    pub snapshots: HashMap<ChannelId, SnapshotRead>,
    pub(crate) quarantined: Vec<(ChannelId, String)>,
    pub(crate) scan_errors: Vec<String>,
}

#[cfg(unix)]
fn recover_v2(provider: &ProviderKind, snapshot: &SnapshotRead) -> bool {
    snapshot.holds_input()
        || snapshot.v2_owes_delay_notice()
        || (*provider == ProviderKind::Claude && snapshot.v2_owes_source_ack())
}

pub fn boot_queue_channels(
    provider: &ProviderKind,
    token_hash: &str,
) -> (Vec<ChannelId>, Vec<ChannelId>) {
    let catalog = read_catalog(provider, token_hash);
    let mut queues = (Vec::new(), Vec::new());
    for (channel, snapshot) in catalog.snapshots {
        #[cfg(unix)]
        if recover_v2(provider, &snapshot) {
            queues.1.push(channel);
            continue;
        }
        if snapshot.holds_input() {
            queues.0.push(channel);
        }
    }
    queues
        .0
        .extend(catalog.quarantined.into_iter().map(|(channel, _)| channel));
    queues
}

#[cfg(unix)]
pub fn v2_channels(provider: &ProviderKind, token_hash: &str) -> Vec<ChannelId> {
    let snapshots = read_catalog(provider, token_hash).snapshots.into_iter();
    // Receipts and the admission sequence are history the untouched file keeps for that owner.
    let v2 = snapshots.filter(|(_, snapshot)| recover_v2(provider, snapshot));
    v2.map(|(channel, _)| channel).collect()
}

pub fn v2_held_sources(
    provider: &ProviderKind,
    token_hash: &str,
    channel: ChannelId,
) -> V2HeldSources {
    match read_channel_queue(provider, token_hash, channel) {
        Ok(Some(snapshot)) => snapshot.held_sources(),
        _ => V2HeldSources::default(),
    }
}

pub fn read_channel_queue(
    provider: &ProviderKind,
    token_hash: &str,
    channel: ChannelId,
) -> Result<Option<SnapshotRead>, String> {
    let path = super::pending_queue_file_path(provider, token_hash, channel)
        .ok_or_else(|| "pending queue root unavailable".to_owned())?;
    compat::read(&path)
}

pub fn persisted_holds_input(
    provider: &ProviderKind,
    token_hash: &str,
) -> Option<BTreeMap<u64, Option<bool>>> {
    pending_queue_root()?;
    let catalog = read_catalog(provider, token_hash);
    if !catalog.scan_errors.is_empty() {
        return None;
    }
    let held =
        (catalog.snapshots.iter()).map(|(channel, read)| (channel.get(), Some(read.holds_input())));
    let unreadable = catalog
        .quarantined
        .iter()
        .map(|(channel, _)| (channel.get(), None));
    Some(held.chain(unreadable).collect())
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
        let ext = path.extension().and_then(|e| e.to_str());
        if ext != Some("json") && ext != Some("dispatch") {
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
        let file = path.with_extension("json");
        let items = match compat::read(&file) {
            Ok(Some(items)) => items,
            Ok(None) => continue,
            Err(error) => {
                let channel = ChannelId::new(channel_id);
                recovery.snapshots.remove(&channel);
                if !recovery
                    .quarantined
                    .iter()
                    .any(|(seen, _)| *seen == channel)
                {
                    recovery.quarantined.push((channel, error));
                }
                continue;
            }
        };
        let channel = ChannelId::new(channel_id);
        if !recovery
            .quarantined
            .iter()
            .any(|(seen, _)| *seen == channel)
        {
            recovery.snapshots.insert(channel, items);
        }
    }
    recovery
}

fn read_queue_dir(dir: &std::path::Path) -> io::Result<fs::ReadDir> {
    fs::read_dir(dir)
}

pub fn report_queue_recovery(provider: &ProviderKind, token_hash: &str) {
    warn_legacy_pending_queue_files(provider);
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
    report_scan_errors(provider, &catalog.scan_errors);
    if !catalog.quarantined.is_empty() {
        log_observation!(
            Change::Changed, WARN, target: RECOVERY_LOG_TARGET,
            provider = provider.as_str(),
            quarantined_channels = catalog.quarantined.len(),
            "pending queue recovery kept quarantined channels"
        );
    }
    for (channel, error) in catalog.quarantined {
        tracing::warn!(target: RECOVERY_LOG_TARGET, channel_id = channel.get(), %error, "pending queue recovery quarantined channel");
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
