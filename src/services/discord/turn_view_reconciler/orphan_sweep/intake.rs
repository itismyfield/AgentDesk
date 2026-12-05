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
use std::path::{Path, PathBuf};

const NATIVE_RESIDUE: &str = "native_first_input_residue";

struct Candidate {
    path: PathBuf,
    target: TurnViewTarget,
    native_generation: Option<u64>,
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
    let swept = clear_locked(reconciler, shared, candidate, cutoff, &lock).await;
    drop(guard);
    drop(lock);
    reconciler.prune_target_lock_if_idle(candidate.target);
    swept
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
    lock: &Arc<tokio::sync::Mutex<()>>,
) -> bool {
    let Candidate {
        path,
        target,
        native_generation,
    } = candidate;
    let target = *target;
    let Some(modified) = runtime_retention::regular_file_modified(path) else {
        return false;
    };
    let Some(record) = read_target(path) else {
        return false;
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
        return false;
    }
    let native = native_generation.is_some_and(|generation| {
        record.owner_generation == generation && is_native_residue(shared, &record, target)
    });
    if !native && (native_generation.is_some() || modified > cutoff) {
        return false;
    }
    let terminal = TurnViewState::from_str(&record.applied).is_some_and(TurnViewState::terminal);
    let hold = if let Some(hold) = mailbox_hold(shared, target).await {
        Some(hold)
    } else if !terminal && native_holds(shared, target, *native_generation).await {
        Some("native")
    } else {
        disk_hold(shared, target, record.token_hash.as_deref())
            .or_else(|| retention_hold(&shared.provider, target))
    };
    if let Some(hold) = hold {
        log_hold(target, native, hold);
        return false;
    }
    if runtime_retention::regular_file_modified(path) != Some(modified) {
        return false;
    }
    let source = if native {
        NATIVE_RESIDUE
    } else {
        INTAKE_RETENTION_SOURCE
    };
    let Some(current) = reconciler.load_persisted_target(target, shared, source) else {
        return false;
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
        return false;
    }
    reconciler.discard_target_locked(target, source, lock);
    let cleared = matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
    if cleared {
        logged_holds().remove(&(target.channel_id, target.message_id));
    }
    if native && cleared {
        tracing::info!(
            channel_id = target.channel_id.get(),
            message_id = target.message_id.get(),
            source,
            "native first-input reaction cleanup resolved"
        );
    }
    cleared
}

type HoldKey = (ChannelId, MessageId);

fn logged_holds() -> std::sync::MutexGuard<'static, std::collections::HashSet<HoldKey>> {
    static LOGGED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<HoldKey>>> =
        std::sync::LazyLock::new(Default::default);
    LOGGED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Names the first hold that kept the persisted target, once across sweep passes.
fn log_hold(target: TurnViewTarget, native: bool, hold: &'static str) {
    if !logged_holds().insert((target.channel_id, target.message_id)) {
        return;
    }
    tracing::info!(
        channel_id = target.channel_id.get(),
        message_id = target.message_id.get(),
        hold,
        source = if native {
            NATIVE_RESIDUE
        } else {
            INTAKE_RETENTION_SOURCE
        },
        "intake reaction cleanup held"
    );
}

/// A not-sent copy never finishes cleanup, so it cannot hold an input settled in its generation.
async fn native_holds(
    shared: &SharedData,
    target: TurnViewTarget,
    settled_generation: Option<u64>,
) -> bool {
    if shared.provider != ProviderKind::Claude {
        return false;
    }
    #[cfg(unix)]
    {
        let Some(root) = crate::services::discord::runtime_store::runtime_root() else {
            return true;
        };
        return tokio::task::spawn_blocking(move || {
            let history = Registry::at(root.join("injected_frames.json"));
            crate::services::discord::inflight::native_boot_records_held(
                &root,
                &ProviderKind::Claude,
            )
            .map_or(true, |(records, held)| {
                held.contains_key(&target.channel_id.get())
                    || records.iter().any(|record| {
                        let ticket = &record.settlement.ticket;
                        let identity = &ticket.key["identity"];
                        let message = target.message_id.get();
                        let superseded = settled_generation.is_some_and(|generation| {
                            record.settlement.not_sent()
                                && (ticket.owning_episode.as_ref())
                                    .is_some_and(|episode| episode.generation == generation)
                        });
                        !record.settlement.cleanup_complete
                            && !superseded
                            && ticket.channel_id == target.channel_id.get()
                            && (identity["primary"] == message
                                || identity["sources"].as_array().is_some_and(|sources| {
                                    sources.iter().any(|source| source["message_id"] == message)
                                }))
                            // An archived revision can predate cleanup of this same ticket.
                            && !history.try_native_settlement(&record.namespace, ticket)
                                .is_ok_and(|current| current.cleanup_complete)
                    })
            })
        })
        .await
        .unwrap_or(true);
    }
    #[cfg(not(unix))]
    false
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
