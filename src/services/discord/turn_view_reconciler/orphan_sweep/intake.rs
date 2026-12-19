use super::super::resolution::CLASSIFIER_ABORT_SOURCE;
use super::*;
use crate::services::discord::{
    inflight, reaction_lifecycle, recovery_known_ids, tui_direct_abort_marker,
    tui_direct_pending_start,
};
use crate::services::maintenance::runtime_retention;
use crate::services::tui_input::human_frame::history::v2::native_delivery::settled_first_inputs;
use crate::services::turn_orchestrator::{
    load_channel_pending_dispatch_marker_checked, queue_holds_source,
};
use std::path::{Path, PathBuf};

const NATIVE_RESIDUE: &str = "native_first_input_residue";
const DEFERRAL_LOG_INTERVAL: Duration = Duration::from_secs(300);
type Deferral = (&'static str, Option<String>);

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
    let mut swept = 0;
    for candidate in candidates {
        if clear(reconciler, shared, &candidate, cutoff).await {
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
) -> bool {
    let lock = reconciler.target_lock(candidate.target);
    let guard = lock.lock().await;
    let result = clear_locked(reconciler, shared, candidate, cutoff, &lock).await;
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
            native_hold_reason(shared, target, settled_generation).await?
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
) -> Result<Option<Deferral>, Deferral> {
    if shared.provider != ProviderKind::Claude {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
        let Some(owners) = shared.restart.native_channel_owners.get() else {
            return if shared
                .restart
                .reconcile_done
                .load(std::sync::atomic::Ordering::Acquire)
            {
                Err(("native_owner_unavailable", None))
            } else {
                Ok(None)
            };
        };
        let owner = match owners.existing(target.channel_id.get()).await {
            Ok(Some(owner)) => owner,
            Ok(None) => return Ok(None),
            Err(error) => return Err(("native_custody_channel_refused", Some(error))),
        };
        let guard = owner.try_lock().map_err(|_| ("native_owner_busy", None))?;
        let state = guard.settlement();
        let message = target.message_id.get();
        Ok(state
            .attempts()
            .any(|(id, attempt)| {
                let Some(attribution) = attempt.attribution.as_ref() else {
                    return attempt.ticket.input == message
                        && (attempt.phase.unresolved()
                            || state.pending_effects().any(|(debt, _)| debt == id));
                };
                let superseded = matches!(attempt.phase, AttemptPhase::NotSent { .. })
                    && attribution
                        .owning_episode
                        .as_ref()
                        .is_some_and(|episode| settled_generation == Some(episode.generation));
                !superseded
                    && std::iter::once(&attribution.key.identity)
                        .chain(&attribution.followers)
                        .any(|identity| {
                            identity.primary == message
                                || identity
                                    .sources
                                    .iter()
                                    .any(|source| source.message_id == message)
                        })
                    && (attempt.phase.unresolved()
                        || state.pending_effects().any(|(debt, _)| debt == id))
            })
            .then_some(("native_input_owned", None)))
    }
    #[cfg(not(unix))]
    {
        let _ = (target, settled_generation);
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn busy_native_owner_defers_only_its_own_channel_without_reading_legacy_custody() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(
            &shared,
            root.path(),
        );
        let owners = shared.restart.native_channel_owners.get().unwrap();
        let owner = owners.channel(101).await.unwrap();
        let held = owner.lock().await;
        let target = |channel| {
            TurnViewTarget::intake_user_message(ChannelId::new(channel), MessageId::new(300))
        };
        let legacy = root.path().join("runtime/injected_frames.json");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, b"unreadable legacy custody").unwrap();

        assert_eq!(
            native_hold_reason(&shared, target(101), None).await,
            Err(("native_owner_busy", None))
        );
        assert_eq!(
            native_hold_reason(&shared, target(102), None).await,
            Ok(None)
        );
        drop(held);
        assert_eq!(
            native_hold_reason(&shared, target(101), None).await,
            Ok(None)
        );
    }
}
