use super::super::resolution::CLASSIFIER_ABORT_SOURCE;
use super::*;
use crate::services::discord::{
    inflight, reaction_lifecycle, recovery_known_ids, tui_direct_abort_marker,
    tui_direct_pending_start,
};
use crate::services::maintenance::runtime_retention;
#[cfg(unix)]
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::services::tui_input::human_frame::history::v2::native_delivery::settled_first_inputs;
use crate::services::turn_orchestrator::{
    load_channel_pending_dispatch_marker_checked, queue_holds_source,
};
#[cfg(unix)]
use custody::NativeCustodySweep;
use std::path::{Path, PathBuf};

const NATIVE_RESIDUE: &str = "native_first_input_residue";
const DEFERRAL_LOG_INTERVAL: Duration = Duration::from_secs(300);
type Deferral = (&'static str, Option<String>);

#[cfg(unix)]
type NativePass = tokio::sync::OnceCell<Result<Arc<NativeCustodySweep>, Deferral>>;
#[cfg(not(unix))]
type NativePass = ();

struct Candidate {
    path: PathBuf,
    target: TurnViewTarget,
    native_generation: Option<u64>,
    classifier_abort: Option<(u64, TurnStartAttempt)>,
}

pub(super) async fn sweep(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    now: SystemTime,
) -> usize {
    let Some(cutoff) = runtime_retention::cutoff(now) else {
        return 0;
    };
    let Some(root) = crate::services::discord::runtime_store::discord_turn_view_reconciler_root()
    else {
        return 0;
    };
    let dir = root.join(TurnViewTargetKind::IntakeUserMessage.as_str());
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let claude = shared.provider == ProviderKind::Claude;
    let settled = if claude {
        let Some(root) = crate::services::discord::runtime_store::runtime_root() else {
            return 0;
        };
        tokio::task::spawn_blocking(move || {
            settled_first_inputs(&root.join("injected_frames.json"), "claude")
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
    } else {
        Default::default()
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(target) = path
            .file_name()
            .and_then(|name| target_from_filename(name.to_str()?))
        else {
            continue;
        };
        let Some(modified) = runtime_retention::regular_file_modified(&path) else {
            continue;
        };
        let record = claude.then(|| read_target(&path)).flatten();
        let native_generation = record
            .as_ref()
            .filter(|record| {
                is_native_residue(shared, record, target)
                    && settled.contains(&(
                        record.channel_id,
                        record.message_id,
                        record.owner_generation,
                    ))
            })
            .map(|record| record.owner_generation);
        let classifier_abort = record
            .as_ref()
            .and_then(|record| classifier_abort_attempt(shared, record, target));
        if modified <= cutoff || native_generation.is_some() || classifier_abort.is_some() {
            candidates.push(Candidate {
                path,
                target,
                native_generation,
                classifier_abort,
            });
        }
    }
    reconciler
        .intake_deferral_logs
        .lock()
        .expect("intake deferral logs")
        .retain(|_, (_, logged_at)| logged_at.elapsed() < DEFERRAL_LOG_INTERVAL);
    let native = NativePass::default();
    let mut swept = 0;
    for candidate in candidates {
        if clear(reconciler, shared, &candidate, cutoff, &native).await {
            swept += 1;
        }
    }
    swept
}

fn target_from_filename(name: &str) -> Option<TurnViewTarget> {
    let (channel, message) = name.strip_suffix(".json")?.split_once('-')?;
    let (channel, message): (u64, u64) = (channel.parse().ok()?, message.parse().ok()?);
    if channel == 0 || message == 0 || name != format!("{channel}-{message}.json") {
        return None;
    }
    Some(TurnViewTarget::intake_user_message(
        ChannelId::new(channel),
        MessageId::new(message),
    ))
}

async fn clear(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    candidate: &Candidate,
    cutoff: SystemTime,
    native: &NativePass,
) -> bool {
    let lock = reconciler.target_lock(candidate.target);
    let guard = lock.lock().await;
    let result = clear_locked(reconciler, shared, candidate, cutoff, &lock, native).await;
    let log_deferral = {
        let mut logs = reconciler
            .intake_deferral_logs
            .lock()
            .expect("intake deferral logs");
        match &result {
            Ok(()) => {
                logs.remove(&candidate.target);
                false
            }
            Err((reason, _))
                if logs
                    .get(&candidate.target)
                    .is_none_or(|(last, _)| last != reason) =>
            {
                logs.insert(candidate.target, (*reason, time::Instant::now()));
                true
            }
            Err(_) => false,
        }
    };
    drop(guard);
    drop(lock);
    reconciler.prune_target_lock_if_idle(candidate.target);
    if log_deferral && let Err((reason, ref error)) = result {
        let native_residue = candidate.native_generation.is_some();
        tracing::info!(
            channel_id = candidate.target.channel_id.get(),
            message_id = candidate.target.message_id.get(),
            native_residue,
            source = if candidate.classifier_abort.is_some() {
                CLASSIFIER_ABORT_SOURCE
            } else if native_residue {
                NATIVE_RESIDUE
            } else {
                INTAKE_RETENTION_SOURCE
            },
            reason,
            error = error.as_deref(),
            "intake reaction cleanup deferred"
        );
    }
    result.is_ok()
}

fn read_target(path: &Path) -> Option<PersistedTargetState> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn is_native_residue(
    shared: &SharedData,
    record: &PersistedTargetState,
    target: TurnViewTarget,
) -> bool {
    record.provider == "claude"
        && record.kind == target.kind.as_str()
        && record.channel_id == target.channel_id.get()
        && record.message_id == target.message_id.get()
        && reaction_lifecycle::is_real_discord_message_id(target.message_id)
        && record.owner_generation < shared.restart.current_generation
        && record.owner_turn_id
            == TurnViewOwner::for_message(
                target.channel_id,
                target.message_id,
                record.owner_generation,
            )
            .turn_id
        && matches!(record.applied.as_str(), "pending" | "queued")
}

fn classifier_abort_attempt(
    shared: &SharedData,
    record: &PersistedTargetState,
    target: TurnViewTarget,
) -> Option<(u64, TurnStartAttempt)> {
    let attempt = record.classifier_abort_attempt_id?;
    let owner = TurnViewOwner::for_message(
        target.channel_id,
        target.message_id,
        record.owner_generation,
    );
    (record.applied == TurnViewState::Pending.as_str()
        && record.owner_turn_id == owner.turn_id
        && record.start_attempt_id == Some(attempt)
        && record.token_hash.as_deref() == Some(shared.token_hash.as_str())
        && reaction_lifecycle::is_real_discord_message_id(target.message_id))
    .then_some((owner.generation, TurnStartAttempt(attempt)))
}

async fn clear_locked(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    candidate: &Candidate,
    cutoff: SystemTime,
    lock: &Arc<tokio::sync::Mutex<()>>,
    native_pass: &NativePass,
) -> Result<(), Deferral> {
    let Candidate {
        path,
        target,
        native_generation,
        classifier_abort,
    } = candidate;
    let target = *target;
    let Some(modified) = runtime_retention::regular_file_modified(path) else {
        return Err(("intake_metadata_unavailable", None));
    };
    let Some(record) = read_target(path) else {
        return Err(("intake_record_unreadable", None));
    };
    if record.provider != shared.provider.as_str()
        || record.kind != target.kind.as_str()
        || record.channel_id != target.channel_id.get()
        || record.message_id != target.message_id.get()
        || !matches!(
            record.version,
            PERSISTED_STATE_VERSION
                | LEGACY_QUEUED_HOURGLASS_STATE_VERSION
                | QUEUED_MARKER_ONLY_STATE_VERSION
                | LIVE_QUEUED_MARKER_STATE_VERSION
        )
    {
        return Err(("intake_record_mismatch", None));
    }
    let native = native_generation.is_some_and(|generation| {
        record.owner_generation == generation && is_native_residue(shared, &record, target)
    });
    if !native && classifier_abort.is_none() && (native_generation.is_some() || modified > cutoff) {
        return Err(("intake_candidate_changed", None));
    }
    let terminal = TurnViewState::from_str(&record.applied).is_some_and(TurnViewState::terminal);
    if let Some(reason) = mailbox_hold(shared, target).await {
        return Err((reason, None));
    }
    if let Some(reason) = disk_hold(shared, target, record.token_hash.as_deref())
        .or_else(|| retention_hold(&shared.provider, target))
    {
        return Err((reason, None));
    }
    let settled_generation =
        native_generation.or_else(|| classifier_abort.map(|(generation, _)| generation));
    if !terminal
        && let Some((reason, detail)) =
            native_hold_reason(shared, target, settled_generation, native_pass, |_| {}).await?
    {
        let Ok(overdue) = cutoff.duration_since(modified) else {
            return Err((reason, detail));
        };
        if overdue.is_zero() || runtime_retention::regular_file_modified(path) != Some(modified) {
            return Err((reason, detail));
        }
        let age = runtime_retention::RETENTION + overdue;
        if let Err(error) = runtime_retention::archive(path, age, reason) {
            tracing::warn!(path = %path.display(), age_seconds = age.as_secs(), reason, %error, "intake archive failed");
            return Err((reason, detail));
        }
        reconciler.targets.remove(&target);
        return Ok(());
    }
    if runtime_retention::regular_file_modified(path) != Some(modified) {
        return Err(("intake_modified_during_recheck", None));
    }
    if let Some((generation, attempt)) = classifier_abort {
        if classifier_abort_attempt(shared, &record, target) != Some((*generation, *attempt)) {
            return Err(("classifier_abort_attempt_changed", None));
        }
        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, *generation);
        let Some(view) = reconciler.classifier_abort_view_locked(shared, target, &owner, *attempt)
        else {
            return Err(("classifier_abort_view_changed", None));
        };
        return match reconciler
            .clear_classifier_abort_locked(shared, target, &view, lock)
            .await
        {
            TurnViewDelivery::Failed => Err(("reaction_delivery_failed", None)),
            _ if matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound) => {
                Ok(())
            }
            _ => Err(("intake_delete_unconfirmed", None)),
        };
    }
    let source = if native {
        NATIVE_RESIDUE
    } else {
        INTAKE_RETENTION_SOURCE
    };
    let Some(current) = reconciler.load_persisted_target(target, shared, source) else {
        return Err(("persisted_target_unavailable", None));
    };
    let delivery = if native {
        reconciler
            .remove_legacy_queue_reactions(shared, target, &['⏳', '📬'], &current.identity, source)
            .await
    } else if !terminal {
        reconciler
            .apply_diff_or_cold_terminal(
                shared,
                target,
                current.applied,
                TurnViewState::None,
                false,
                &current.legacy_queue_reactions,
                &current.identity,
                source,
            )
            .await
    } else {
        TurnViewDelivery::Delivered
    };
    if delivery == TurnViewDelivery::Failed {
        return Err(("reaction_delivery_failed", None));
    }
    reconciler.discard_target_locked(target, source, lock);
    if !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(("intake_delete_unconfirmed", None));
    }
    if native {
        tracing::info!(
            channel_id = target.channel_id.get(),
            message_id = target.message_id.get(),
            source,
            "native first-input reaction cleanup resolved"
        );
    }
    Ok(())
}

async fn native_hold_reason(
    shared: &SharedData,
    target: TurnViewTarget,
    settled_generation: Option<u64>,
    native: &NativePass,
    observe: impl FnMut(&Path) + Send + 'static,
) -> Result<Option<Deferral>, Deferral> {
    if shared.provider != ProviderKind::Claude {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        let snapshot = native
            .get_or_init(|| async {
                let root = crate::services::discord::runtime_store::runtime_root()
                    .ok_or(("native_runtime_root_unavailable", None))?;
                tokio::task::spawn_blocking(move || {
                    NativeCustodySweep::read(&root, observe)
                        .map(Arc::new)
                        .map_err(|error| ("native_custody_unreadable", Some(error)))
                })
                .await
                .map_err(|error| ("native_custody_probe_failed", Some(error.to_string())))?
            })
            .await;
        let snapshot = match snapshot {
            Ok(snapshot) => Arc::clone(snapshot),
            Err(error) => return Err(error.clone()),
        };
        let (channel, message) = (target.channel_id.get(), target.message_id.get());
        return tokio::task::spawn_blocking(move || {
            let reason = if let Some(error) = snapshot.refused(channel) {
                Some(("native_custody_channel_refused", Some(error.to_owned())))
            } else {
                let history = Registry::shared(snapshot.history_path().to_path_buf());
                snapshot
                    .records(channel, message)
                    .any(|(record, archived)| {
                        let ticket = &record.settlement.ticket;
                        let superseded = settled_generation.is_some_and(|generation| {
                            record.settlement.not_sent()
                                && ticket
                                    .owning_episode
                                    .as_ref()
                                    .is_some_and(|episode| episode.generation == generation)
                        });
                        !superseded
                            && (!archived
                                || !history
                                    .try_native_settlement(&record.namespace, ticket)
                                    .is_ok_and(|current| current.cleanup_complete))
                    })
                    .then_some(("native_input_owned", None))
            };
            if snapshot.current(channel) {
                Ok(reason)
            } else {
                Err(("native_custody_snapshot_changed", None))
            }
        })
        .await
        .map_err(|error| ("native_custody_probe_failed", Some(error.to_string())))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (target, settled_generation, native, observe);
        Ok(None)
    }
}

async fn mailbox_hold(shared: &SharedData, target: TurnViewTarget) -> Option<&'static str> {
    let mailbox = shared.mailbox_peek(target.channel_id)?;
    let Ok(snapshot) = mailbox.try_snapshot().await else {
        return Some("mailbox_unreadable");
    };
    let (_, known) = recovery_known_ids::recovery_known_arms_and_ids(&snapshot);
    let message = target.message_id.get();
    if known.contains(&message) {
        return Some("mailbox");
    }
    if snapshot.v2_queue.is_some() {
        return match mailbox.v2_holds_source(message).await {
            Ok(false) => None,
            Ok(true) => Some("mailbox_v2_queue"),
            Err(_) => Some("mailbox_unreadable"),
        };
    }
    None
}

fn disk_hold(
    shared: &SharedData,
    target: TurnViewTarget,
    persisted_token: Option<&str>,
) -> Option<&'static str> {
    let channel = target.channel_id;
    let message = target.message_id;
    let provider = &shared.provider;
    let held =
        |token: &str| {
            let marker = load_channel_pending_dispatch_marker_checked(provider, token, channel)
                .map_or(true, |marker| {
                    marker.is_some_and(|(item, _)| {
                        item.message_id == message || item.source_message_ids.contains(&message)
                    })
                });
            if marker {
                Some("dispatch_marker")
            } else {
                match queue_holds_source(provider, token, channel, message) {
                    Ok(false) => None,
                    Ok(true) => Some("disk_queue"),
                    Err(_) => Some("disk_queue_unreadable"),
                }
            }
        };
    held(&shared.token_hash).or_else(|| {
        let token = persisted_token.filter(|token| *token != shared.token_hash)?;
        let namespaced_hash = token.strip_prefix("discord_").is_some_and(|hash| {
            hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if namespaced_hash {
            held(token)
        } else {
            Some("persisted_token")
        }
    })
}

fn retention_hold(provider: &ProviderKind, target: TurnViewTarget) -> Option<&'static str> {
    let (channel, message) = (target.channel_id.get(), target.message_id.get());
    if !matches!(
        tui_direct_pending_start::holds_for_retention(provider, channel, Some(message)),
        Ok(false)
    ) {
        return Some("pending_start");
    }
    if !matches!(
        tui_direct_abort_marker::holds_for_retention(provider, channel, message),
        Ok(false)
    ) {
        return Some("abort_marker");
    }
    match inflight::load_inflight_state_read_only_result(provider, channel) {
        Ok(Some(row))
            if row.user_msg_id == message || row.source_message_ids.contains(&message) =>
        {
            Some("inflight")
        }
        Err(_) => Some("inflight_unreadable"),
        _ => None,
    }
}

#[cfg(unix)]
mod custody {
    use super::*;
    use crate::services::discord::inflight::removal::custody_notice::retention;
    use crate::services::tui_input::human_frame::history::v2::native::RestoredRecord;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Stamp {
        device: u64,
        inode: u64,
        size: u64,
        modified: (i64, i64),
        changed: (i64, i64),
    }

    impl Stamp {
        fn at(path: &Path, follow: bool) -> std::io::Result<Option<Self>> {
            use std::os::unix::fs::MetadataExt;

            let metadata = if follow {
                fs::metadata(path)
            } else {
                fs::symlink_metadata(path)
            };
            match metadata {
                Ok(meta) => Ok(Some(Self {
                    device: meta.dev(),
                    inode: meta.ino(),
                    size: meta.len(),
                    modified: (meta.mtime(), meta.mtime_nsec()),
                    changed: (meta.ctime(), meta.ctime_nsec()),
                })),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }
    }

    struct Watched {
        path: PathBuf,
        stamp: Option<Stamp>,
        follow: bool,
    }

    impl Watched {
        fn read(path: PathBuf, follow: bool) -> Result<Self, String> {
            let stamp = Stamp::at(&path, follow).map_err(|e| e.to_string())?;
            Ok(Self {
                path,
                stamp,
                follow,
            })
        }

        fn current(&self) -> bool {
            Stamp::at(&self.path, self.follow).is_ok_and(|stamp| stamp == self.stamp)
        }
    }

    #[derive(Default)]
    struct Witnesses {
        root: Option<Watched>,
        scopes: BTreeMap<Option<u64>, Vec<Watched>>,
    }

    impl Witnesses {
        fn add(&mut self, channel: Option<u64>, path: PathBuf) -> Result<(), String> {
            self.scopes
                .entry(channel)
                .or_default()
                .push(Watched::read(path, false)?);
            Ok(())
        }

        fn episode(&mut self, dir: &Path, provider: &ProviderKind) -> Result<Option<u64>, String> {
            let parent = Watched::read(dir.to_path_buf(), false)?;
            let marker = Watched::read(dir.join("episode.json"), false)?;
            let scope = (|| {
                if !fs::symlink_metadata(&marker.path).ok()?.is_file() {
                    return None;
                }
                let record: Value = serde_json::from_slice(&fs::read(&marker.path).ok()?).ok()?;
                let key = &record["episode"];
                let name = dir.file_name()?.to_str()?;
                if key["provider"] != provider.as_str()
                    || name != format!("{:x}", Sha256::digest(key.to_string().as_bytes()))
                {
                    return None;
                }
                key["channel_id"].as_u64()
            })();
            self.scopes
                .entry(scope)
                .or_default()
                .extend([parent, marker]);
            Ok(scope)
        }
    }

    pub(super) struct NativeCustodySweep {
        custody: PathBuf,
        history: Watched,
        witnesses: Witnesses,
        live: usize,
        records: Vec<RestoredRecord>,
        held: BTreeMap<u64, String>,
        messages: BTreeMap<(u64, u64), Vec<usize>>,
    }

    impl NativeCustodySweep {
        pub(super) fn read(root: &Path, mut observe: impl FnMut(&Path)) -> Result<Self, String> {
            let provider = ProviderKind::Claude;
            let history = Watched::read(root.join("injected_frames.json"), true)?;
            let custody = root.join("discord_custody").join(provider.as_str());
            let mut witnesses = Witnesses::default();
            let mut scope = None;
            let (records, held, live) =
                inflight::native_boot_records_held(root, &provider, |episode, path| {
                    match episode {
                        None => witnesses.root = Some(Watched::read(path.to_path_buf(), false)?),
                        Some(episode) if episode == path => {
                            scope = witnesses.episode(episode, &provider)?
                        }
                        Some(_) => {
                            if path.file_name().and_then(|s| s.to_str()) == Some("manifest.json")
                                && let Some(revision) = path.parent()
                            {
                                witnesses.add(scope, revision.to_path_buf())?;
                            }
                            witnesses.add(scope, path.to_path_buf())?;
                        }
                    }
                    observe(path);
                    Ok(())
                })?;
            let mut messages = BTreeMap::<_, Vec<_>>::new();
            for (at, record) in records.iter().enumerate() {
                if record.settlement.cleanup_complete {
                    continue;
                }
                let ticket = &record.settlement.ticket;
                let identity = &ticket.key["identity"];
                let sources = identity["sources"].as_array().into_iter().flatten();
                for message in std::iter::once(&identity["primary"])
                    .chain(sources.map(|s| &s["message_id"]))
                    .filter_map(Value::as_u64)
                {
                    let slots = messages.entry((ticket.channel_id, message)).or_default();
                    if slots.last() != Some(&at) {
                        slots.push(at);
                    }
                }
            }
            Ok(Self {
                custody,
                history,
                witnesses,
                live,
                records,
                held,
                messages,
            })
        }

        pub(super) fn current(&self, channel: u64) -> bool {
            let Ok(_lock) = retention::lock(&self.custody, false) else {
                return false;
            };
            self.history.current()
                && self.witnesses.root.as_ref().is_some_and(Watched::current)
                && [None, Some(channel)]
                    .iter()
                    .filter_map(|scope| self.witnesses.scopes.get(scope))
                    .flatten()
                    .all(Watched::current)
        }

        pub(super) fn history_path(&self) -> &Path {
            &self.history.path
        }

        pub(super) fn refused(&self, channel: u64) -> Option<&str> {
            self.held.get(&channel).map(String::as_str)
        }

        pub(super) fn records(
            &self,
            channel: u64,
            message: u64,
        ) -> impl Iterator<Item = (&RestoredRecord, bool)> {
            self.messages
                .get(&(channel, message))
                .into_iter()
                .flatten()
                .map(|at| (&self.records[*at], *at >= self.live))
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

    #[tokio::test]
    async fn intake_custody_snapshot_reads_once_and_refuses_a_changed_proof() {
        let isolated = crate::config::TestRuntimeRootGuard::new();
        let root = isolated.path().join("runtime");
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = 1_200_000_000_400_000_000;
        let fixture = Fixture::at(root.join("injected_frames.json"), channel, true);
        let record = fixture
            .history
            .native_boot_record("native-fixture", &fixture.ticket)
            .unwrap();
        inflight::removal::persist_native_boot_record(&root, &record).unwrap();
        let custody = root.join("discord_custody/claude");
        let copy = fs::read_dir(&custody)
            .unwrap()
            .flatten()
            .flat_map(|episode| fs::read_dir(episode.path()).unwrap().flatten())
            .filter(|revision| revision.file_name().to_string_lossy().starts_with("rev-"))
            .flat_map(|revision| fs::read_dir(revision.path()).unwrap().flatten())
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with("-native_input.json")
            })
            .unwrap()
            .path();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observe_copy = {
            let (reads, copy) = (Arc::clone(&reads), copy.clone());
            move |path: &Path| {
                if path == copy.as_path() {
                    reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        };
        let pass = NativePass::default();
        let held = |target| native_hold_reason(&shared, target, None, &pass, observe_copy.clone());
        let target = |channel, message| {
            TurnViewTarget::intake_user_message(ChannelId::new(channel), MessageId::new(message))
        };
        assert_eq!(
            held(target(channel, channel + 1)).await,
            Ok(Some(("native_input_owned", None))),
        );
        assert_eq!(held(target(channel, channel + 2)).await, Ok(None),);
        let modified = fs::metadata(&copy).unwrap().modified().unwrap();
        let original = fs::read(&copy).unwrap();
        let mut bytes = original.clone();
        bytes[0] = b'[';
        fs::write(&copy, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(
            held(target(channel, channel + 2)).await,
            Err(("native_custody_snapshot_changed", None)),
        );
        assert_eq!(held(target(channel + 100, channel + 101)).await, Ok(None),);
        assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 1);

        let broken = NativePass::default();
        let unrelated = target(channel + 100, channel + 101);
        assert_eq!(
            native_hold_reason(&shared, unrelated, None, &broken, |_| {})
                .await
                .unwrap_err()
                .0,
            "native_custody_unreadable",
        );
        fs::write(copy, original).unwrap();
        assert_eq!(
            native_hold_reason(&shared, unrelated, None, &broken, |_| {})
                .await
                .unwrap_err()
                .0,
            "native_custody_unreadable",
        );
        assert_eq!(
            native_hold_reason(&shared, unrelated, None, &NativePass::default(), |_| {}).await,
            Ok(None),
        );
    }

    #[tokio::test]
    async fn intake_custody_snapshot_rechecks_a_linked_history_target() {
        let isolated = crate::config::TestRuntimeRootGuard::new();
        let root = isolated.path().join("runtime");
        fs::create_dir_all(&root).unwrap();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let history = root.join("stable-history.json");
        let link = root.join("injected_frames.json");
        fs::write(&history, r#"{"entries":[]}"#).unwrap();
        std::os::unix::fs::symlink(&history, &link).unwrap();
        let pass = NativePass::default();
        let channel = 1_200_000_000_500_000_000;
        let target = TurnViewTarget::intake_user_message(
            ChannelId::new(channel),
            MessageId::new(channel + 1),
        );
        assert_eq!(
            native_hold_reason(&shared, target, None, &pass, |_| {}).await,
            Ok(None)
        );
        let before = fs::symlink_metadata(&link).unwrap().modified().unwrap();
        let target_size = fs::metadata(&link).unwrap().len();
        let _fixture = Fixture::at(history, channel, true);
        assert_ne!(fs::metadata(&link).unwrap().len(), target_size);
        assert_eq!(
            fs::symlink_metadata(&link).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(
            native_hold_reason(&shared, target, None, &pass, |_| {}).await,
            Err(("native_custody_snapshot_changed", None)),
        );
        assert_eq!(
            native_hold_reason(&shared, target, None, &NativePass::default(), |_| {}).await,
            Ok(Some(("native_input_owned", None))),
        );
    }
}
