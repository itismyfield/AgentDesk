use super::*;
use crate::services::discord::{mailbox_snapshot, reaction_lifecycle, recovery_known_ids};
use crate::services::maintenance::runtime_retention;
#[cfg(unix)]
use crate::services::tui_input::human_frame::history::v2::Registry;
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
}

pub(super) async fn sweep(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    now: SystemTime,
    owner_hold: &(dyn Fn(u64, u64) -> Option<&'static str> + Send + Sync),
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
    let settled = if shared.provider == ProviderKind::Claude {
        let Some(root) = crate::services::discord::runtime_store::runtime_root() else {
            return 0;
        };
        let Ok(Ok(settled)) = tokio::task::spawn_blocking(move || {
            settled_first_inputs(&root.join("injected_frames.json"), "claude")
        })
        .await
        else {
            return 0;
        };
        settled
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
        let native_generation = (!settled.is_empty())
            .then(|| read_target(&path))
            .flatten()
            .filter(|record| {
                is_native_residue(shared, record, target)
                    && settled.contains(&(
                        record.channel_id,
                        record.message_id,
                        record.owner_generation,
                    ))
            })
            .map(|record| record.owner_generation);
        if modified <= cutoff || native_generation.is_some() {
            candidates.push(Candidate {
                path,
                target,
                native_generation,
            });
        }
    }
    for candidate in &candidates {
        if let Some(generation) = candidate.native_generation {
            tracing::info!(
                channel_id = candidate.target.channel_id.get(),
                message_id = candidate.target.message_id.get(),
                generation,
                source = NATIVE_RESIDUE,
                "native first-input reaction cleanup candidate"
            );
        }
    }
    reconciler
        .intake_deferral_logs
        .lock()
        .expect("intake deferral logs")
        .retain(|_, (_, logged_at)| logged_at.elapsed() < DEFERRAL_LOG_INTERVAL);
    let mut swept = 0;
    for candidate in candidates {
        if clear(reconciler, shared, &candidate, cutoff, owner_hold).await {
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
    owner_hold: &(dyn Fn(u64, u64) -> Option<&'static str> + Send + Sync),
) -> bool {
    let lock = reconciler.target_lock(candidate.target);
    let guard = lock.lock().await;
    let result = clear_locked(reconciler, shared, candidate, cutoff, owner_hold, &lock).await;
    drop(guard);
    drop(lock);
    reconciler.prune_target_lock_if_idle(candidate.target);
    if let Err((reason, ref error)) = result {
        let mut logs = reconciler
            .intake_deferral_logs
            .lock()
            .expect("intake deferral logs");
        if logs
            .get(&candidate.target)
            .is_none_or(|(last, _)| *last != reason)
        {
            logs.insert(candidate.target, (reason, time::Instant::now()));
            drop(logs);
            tracing::info!(
                channel_id = candidate.target.channel_id.get(),
                message_id = candidate.target.message_id.get(),
                native_residue = candidate.native_generation.is_some(),
                reason,
                error = error.as_deref(),
                "intake reaction cleanup deferred"
            );
        }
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

async fn clear_locked(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    candidate: &Candidate,
    cutoff: SystemTime,
    owner_hold: &(dyn Fn(u64, u64) -> Option<&'static str> + Send + Sync),
    lock: &Arc<tokio::sync::Mutex<()>>,
) -> Result<(), Deferral> {
    let Candidate {
        path,
        target,
        native_generation,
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
    if !native && (native_generation.is_some() || modified > cutoff) {
        return Err(("intake_candidate_changed", None));
    }
    let terminal = TurnViewState::from_str(&record.applied).is_some_and(TurnViewState::terminal);
    if mailbox_holds(shared, target).await {
        return Err(("mailbox_holds_input", None));
    }
    if !terminal && let Some(reason) = native_hold_reason(shared, target).await {
        return Err(reason);
    }
    if disk_holds(shared, target, record.token_hash.as_deref()) {
        return Err(("disk_queue_held_or_unreadable", None));
    }
    if let Some(reason) = owner_hold(record.channel_id, record.message_id) {
        return Err((reason, None));
    }
    if native
        && !matches!(
            crate::services::discord::tui_direct_pending_start::holds_for_retention(
                &shared.provider,
                record.channel_id,
                None
            ),
            Ok(false)
        )
    {
        return Err(("native_pending_start_held_or_unreadable", None));
    }
    if runtime_retention::regular_file_modified(path) != Some(modified) {
        return Err(("intake_modified_during_recheck", None));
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

async fn native_hold_reason(shared: &SharedData, target: TurnViewTarget) -> Option<Deferral> {
    if shared.provider != ProviderKind::Claude {
        return None;
    }
    #[cfg(unix)]
    {
        let Some(root) = crate::services::discord::runtime_store::runtime_root() else {
            return Some(("native_runtime_root_unavailable", None));
        };
        return tokio::task::spawn_blocking(move || {
            let history = Registry::at(root.join("injected_frames.json"));
            let (records, mut held) =
                match crate::services::discord::inflight::native_boot_records_held(
                    &root,
                    &ProviderKind::Claude,
                ) {
                    Ok(evidence) => evidence,
                    Err(error) => return Some(("native_custody_unreadable", Some(error))),
                };
            if let Some(error) = held.remove(&target.channel_id.get()) {
                return Some(("native_custody_channel_refused", Some(error)));
            }
            records
                .iter()
                .any(|record| {
                    let ticket = &record.settlement.ticket;
                    let identity = &ticket.key["identity"];
                    let message = target.message_id.get();
                    !record.settlement.cleanup_complete
                        && ticket.channel_id == target.channel_id.get()
                        && (identity["primary"] == message
                            || identity["sources"].as_array().is_some_and(|sources| {
                                sources.iter().any(|source| source["message_id"] == message)
                            }))
                        // An archived revision can predate cleanup of this same ticket.
                        && !history
                            .try_native_settlement(&record.namespace, ticket)
                            .is_ok_and(|current| current.cleanup_complete)
                })
                .then_some(("native_input_owned", None))
        })
        .await
        .unwrap_or_else(|error| Some(("native_custody_probe_failed", Some(error.to_string()))));
    }
    #[cfg(not(unix))]
    None
}

async fn mailbox_holds(shared: &SharedData, target: TurnViewTarget) -> bool {
    let snapshot = mailbox_snapshot(shared, target.channel_id).await;
    let (_, known) = recovery_known_ids::recovery_known_arms_and_ids(&snapshot);
    known.contains(&target.message_id.get())
        || snapshot
            .v2_queue
            .is_some_and(|(depth, held)| depth > 0 || held)
}

fn disk_holds(shared: &SharedData, target: TurnViewTarget, persisted_token: Option<&str>) -> bool {
    let channel = target.channel_id;
    let message = target.message_id;
    let provider = &shared.provider;
    let owned = |token: &str| {
        load_channel_pending_dispatch_marker_checked(provider, token, channel).map_or(
            true,
            |marker| {
                marker.is_some_and(|(item, _)| {
                    item.message_id == message || item.source_message_ids.contains(&message)
                })
            },
        ) || !matches!(
            queue_holds_source(provider, token, channel, message),
            Ok(false)
        )
    };
    owned(&shared.token_hash)
        || persisted_token
            .filter(|token| *token != shared.token_hash)
            .is_some_and(|token| {
                let namespaced_hash = token.strip_prefix("discord_").is_some_and(|hash| {
                    hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                });
                !namespaced_hash || owned(token)
            })
}
