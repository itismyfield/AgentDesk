//! Persisted turn and queue recovery shared by Gateway and REST worker runtimes.
use super::super::session_runtime::resolve_queued_channel_binding_status;
use super::*;
use crate::services::discord::shared_state::RestartWork;
use std::collections::{HashMap, HashSet};
#[path = "native_input.rs"]
mod native_input;
pub(super) use native_input::prepare_native_boot;

mod agy_shadow;

#[cfg(test)]
#[path = "queued_recovery_s2a_tests.rs"]
mod s2a_tests;

#[path = "queued_recovery_held.rs"]
mod held;

#[cfg(unix)]
fn owner_channels(
    shared: &SharedData,
    provider: &ProviderKind,
    mut files: Vec<ChannelId>,
) -> Vec<ChannelId> {
    if !crate::services::provider_hosting::provider_tui_hosting_driver_available(provider) {
        return Vec::new();
    }
    if let Some(native) = shared.restart.native_channel_owners.get() {
        files.extend(native.recovery_channels().map(ChannelId::new));
    }
    files
}

fn disk_candidates(
    shared: &SharedData,
    provider: &ProviderKind,
    expand: impl FnOnce(Vec<ChannelId>) -> Vec<ChannelId>,
) -> Vec<(ChannelId, RestartWork)> {
    use crate::services::turn_orchestrator::boot_queue_channels;
    let (queues, owners) = boot_queue_channels(provider, &shared.token_hash);
    let mut candidates: Vec<_> = queues
        .into_iter()
        .map(|id| (id, RestartWork::Queue))
        .collect();
    let owners = expand(owners);
    candidates.extend(owners.into_iter().map(|id| (id, RestartWork::Owner)));
    candidates.extend(
        load_pending_dispatch_markers(provider, &shared.token_hash)
            .into_iter()
            .map(|marker| (marker.channel_id, RestartWork::Dispatch)),
    );
    candidates
}

pub(in crate::services::discord) fn register_candidates(
    shared: &SharedData,
    provider: &ProviderKind,
    mut history: std::collections::HashMap<ChannelId, bool>,
) {
    if shared.restart.channel_recovery.get().is_some() {
        return;
    }
    #[cfg(unix)]
    let expand = |files| owner_channels(shared, provider, files);
    #[cfg(not(unix))]
    let expand = std::convert::identity;
    let mut candidates = disk_candidates(shared, provider, expand);
    #[cfg(unix)]
    candidates.extend(
        super::super::router::herdr_consent::startup::pending_channels(provider)
            .into_iter()
            .map(|id| (ChannelId::new(id), RestartWork::Consent)),
    );
    for (channel, _) in &candidates {
        if let Some(required) = history.get_mut(channel) {
            *required = true;
        }
    }
    candidates.extend(
        history
            .into_iter()
            .filter_map(|(channel, required)| required.then_some((channel, RestartWork::History))),
    );
    shared.register_restart_recovery(candidates);
}

pub(super) async fn restore_worker_queues(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        tracing::error!(
            provider = provider.as_str(),
            "runner queue recovery needs Discord REST credentials"
        );
        return;
    };
    let stale_cards = restore_queued_work(&http, shared, provider).await;
    delete_stale_queued_placeholder_cards(&http, shared, &stale_cards).await;
    complete_active_reconcile(shared).await;
    spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
    spawns::run_bot_spawn_queue_exit_clear_retry(shared);
}

fn intervention_sources(item: &Intervention) -> impl Iterator<Item = u64> + '_ {
    std::iter::once(item.message_id.get()).chain(item.source_message_ids.iter().map(|id| id.get()))
}

async fn standby_channel_owned(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    local: &str,
    sources: Vec<u64>,
) -> bool {
    use crate::services::cluster::intake_router_hook::{
        SessionOwnerResolution,
        owner_record::{OwnerIdentity, read_latest_owner_in_tx},
        resolve_session_owner,
    };
    let Some(pool) = &shared.pg_pool else {
        return false;
    };
    let ids: Vec<_> = sources.into_iter().map(|id| id.to_string()).collect();
    let read = || async {
        let id = channel.to_string();
        let identity = OwnerIdentity::new(provider.as_str(), &id);
        let mut tx = pool.begin().await.ok()?;
        let latest = read_latest_owner_in_tx(&mut tx, &identity).await.ok()?;
        tx.commit().await.ok()?;
        let local_owner = match &latest {
            Some(owner) => owner.owner_instance_id == local && owner.status == "active",
            None => matches!(resolve_session_owner(pool, provider.as_str(), &id, local,
                crate::config::snapshot().map_or_else(|| crate::config::ClusterConfig::default().lease_ttl_secs, |c| c.cluster.lease_ttl_secs), false).await.ok()?,
                SessionOwnerResolution::LiveLocal { stale_instance_ids, .. } if stale_instance_ids.is_empty()),
        };
        if !local_owner {
            return Some(false);
        }
        let view = crate::services::tui_o::cutover::boot_snapshot()
            .and_then(|boot| boot.execution(channel.get()));
        if view.as_ref().is_some_and(|view| {
            !view.permit.as_ref().is_ok_and(|permit| {
                permit.identity == identity
                    && permit.executor == local
                    && permit.gate().current().epoch().is_some()
                    && latest
                        .as_ref()
                        .is_some_and(|owner| owner.generation == permit.generation)
            })
        }) {
            return Some(false);
        }
        let conflicting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM intake_outbox d LEFT JOIN intake_outbox r ON r.id=d.routing_receipt_id
                WHERE d.provider=$1 AND d.channel_id=$2 AND NOT d.replay_only AND d.status<>'failed_pre_accept'
                  AND (d.user_msg_id=ANY($3::TEXT[]) OR d.replay_source_message_ids && $3::TEXT[]
                    OR r.user_msg_id=ANY($3::TEXT[]) OR r.replay_source_message_ids && $3::TEXT[])
                  AND (d.target_instance_id<>$4 OR d.owner_instance_id<>$4)
             ) OR CASE WHEN $5::BIGINT IS NULL THEN EXISTS (
                SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2
             ) ELSE NOT EXISTS (
                SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2
                  AND owner_instance_id=$4 AND generation=$5 AND status='active' AND routing_cleanup IS NULL
             ) END",
        ).bind(provider.as_str()).bind(id).bind(&ids).bind(local)
            .bind(latest.as_ref().map(|owner| owner.generation)).fetch_one(pool).await.ok()?;
        Some(!conflicting)
    };
    for _ in 0..2 {
        if let Ok(Some(proof)) = tokio::time::timeout(Duration::from_secs(3), read()).await {
            return proof;
        }
    }
    false
}

#[derive(Default)]
struct RestoreBatch {
    queues: HashMap<ChannelId, Vec<Intervention>>,
    overrides: HashMap<ChannelId, ChannelId>,
    markers: Vec<crate::services::turn_orchestrator::PendingDispatchMarker>,
}

pub(super) async fn restore_standby_queues(shared: &Arc<SharedData>, provider: &ProviderKind) {
    use crate::services::turn_orchestrator::{
        PendingDispatchMarker, load_channel_pending_dispatch_marker_checked,
        load_channel_pending_queue_checked,
    };
    let candidates = disk_candidates(shared, provider, std::convert::identity);
    let channels: HashSet<_> = candidates.iter().map(|(id, _)| *id).collect();
    shared.register_restart_recovery(
        candidates
            .into_iter()
            .chain(channels.iter().map(|&id| (id, RestartWork::History))),
    );
    if channels.is_empty() {
        return;
    }
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return;
    };
    let boot = crate::services::tui_o::cutover::boot_snapshot();
    let Ok(local) = super::o_writer_host::local_id(
        boot.as_ref().and_then(|b| b.configured_id()),
        Duration::from_secs(10),
    )
    .await
    else {
        return;
    };
    let token = &shared.token_hash;
    let mut batch = RestoreBatch::default();
    let mut scope = HashSet::new();
    for channel in channels {
        let owner = shared.restart_work_in_scope(channel, RestartWork::Owner);
        let queue = if owner {
            Ok(Default::default())
        } else {
            load_channel_pending_queue_checked(provider, token, channel)
        };
        let marker = load_channel_pending_dispatch_marker_checked(provider, token, channel);
        let (Ok((items, route)), Ok(marker)) = (queue, marker) else {
            continue;
        };
        let mut sources: Vec<_> = items
            .iter()
            .chain(marker.iter().map(|(item, _)| item))
            .flat_map(intervention_sources)
            .collect();
        if owner {
            use crate::services::turn_orchestrator::queued_head::{
                compat::SnapshotRead, read_channel_queue,
            };
            let Ok(Some(SnapshotRead::ReadOnlyV2(v2))) =
                read_channel_queue(provider, token, channel)
            else {
                continue;
            };
            let owed = v2.held_sources().owed;
            if owed.is_empty()
                && boot
                    .as_ref()
                    .and_then(|b| b.execution(channel.get()))
                    .is_none()
            {
                continue;
            }
            sources.extend(owed);
        }
        if !matches!(
            resolve_queued_channel_binding_status(&http, provider, channel).await,
            RuntimeChannelBindingStatus::Owned
        ) || !standby_channel_owned(shared, provider, channel, &local, sources).await
        {
            tracing::warn!(%channel, "standby queue recovery kept unproven execution held");
            continue;
        }
        #[cfg(unix)]
        if owner {
            if !super::super::router::message_handler::owner_recover(shared, channel).await {
                continue;
            }
            shared.finish_restart_work(channel, RestartWork::Owner);
        }
        batch.queues.insert(channel, items);
        if let Some(route) = route {
            batch.overrides.insert(channel, route);
        }
        if let Some((intervention, restored_override)) = marker {
            batch.markers.push(PendingDispatchMarker {
                channel_id: channel,
                intervention,
                restored_override,
            });
        } else {
            shared.finish_restart_work(channel, RestartWork::Dispatch);
        }
        scope.insert(channel);
    }
    if scope.is_empty() {
        return;
    }
    let (stale, held) = restore_and_hold(&http, shared, provider, Some((batch, &scope))).await;
    delete_stale_queued_placeholder_cards(&http, shared, &stale).await;
    held::spawn_retries(&http, shared, provider, held, Some(local));
    for channel in scope {
        shared.finish_restart_work(channel, RestartWork::History);
    }
}

pub(super) async fn restore_queued_work(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Vec<(ChannelId, MessageId, MessageId)> {
    register_candidates(shared, provider, Default::default());
    agy_shadow::observe(http, provider).await;
    let (stale_cards, held) = restore_and_hold(http, shared, provider, None).await;
    #[cfg(unix)]
    {
        let result = if held.is_empty() {
            super::super::router::herdr_consent::startup::restore(http, shared, provider).await
        } else {
            let blocked = held.iter().map(|restore| restore.channel.get()).collect();
            super::super::router::herdr_consent::startup::restore_excluding(
                http, shared, provider, &blocked,
            )
            .await
        };
        if let Err(error) = result {
            tracing::warn!(%error, "herdr consent recovery kept inputs held; server boot continues");
        }
    }
    for work in [
        RestartWork::Queue,
        RestartWork::Dispatch,
        RestartWork::Consent,
    ] {
        for channel in shared.remaining_restart_work(work) {
            if !held.iter().any(|restore| restore.channel == channel) {
                shared.finish_restart_work(channel, work);
            }
        }
    }
    held::spawn_retries(http, shared, provider, held, None);
    // A V2 queue survives the restart in its owner's file: re-adopted, settled, then driven.
    #[cfg(unix)]
    {
        let files = crate::services::turn_orchestrator::v2_channels(provider, &shared.token_hash);
        let channels: std::collections::HashSet<_> = owner_channels(shared, provider, files)
            .into_iter()
            .filter(|channel| shared.restart_work_in_scope(*channel, RestartWork::Owner))
            .collect();
        let owners = shared.restart.native_channel_owners.get();
        let (native, ordinary): (Vec<_>, Vec<_>) = channels.iter().copied().partition(|channel| {
            *provider == ProviderKind::Claude
                && (crate::services::tui_o::writer::host::channel_accepts(channel.get())
                    || owners.is_some_and(|owners| owners.knows(channel.get())))
        });
        let recover = |channel| async move {
            super::super::router::message_handler::owner_recover(shared, channel).await;
            shared.finish_restart_work(channel, RestartWork::Owner);
        };
        futures::future::join(
            futures::future::join_all(native.into_iter().map(recover)),
            async {
                for channel in ordinary {
                    recover(channel).await;
                }
            },
        )
        .await;
        for channel in shared.remaining_restart_work(RestartWork::Owner) {
            shared.finish_restart_work(channel, RestartWork::Owner);
        }
        super::super::queue_io::input_owner::early_pending::sweep_boot_outside_recovery(
            shared, &channels,
        )
        .await;
    }
    stale_cards
}

/// The boot restore: its stale cards, and the channels whose merge failed with the rows they hold.
async fn restore_and_hold(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    scoped: Option<(RestoreBatch, &HashSet<ChannelId>)>,
) -> (
    Vec<(ChannelId, MessageId, MessageId)>,
    Vec<held::HeldRestore>,
) {
    let (batch, scope) = match scoped {
        Some((batch, scope)) => (batch, Some(scope)),
        None => {
            let (queues, overrides) = load_pending_queues(provider, &shared.token_hash);
            let markers = load_pending_dispatch_markers(provider, &shared.token_hash);
            (
                RestoreBatch {
                    queues,
                    overrides,
                    markers,
                },
                None,
            )
        }
    };
    let RestoreBatch {
        queues: mut restored_queues,
        overrides: mut restored_overrides,
        markers: mut restored_dispatch_markers,
    } = batch;
    restored_queues.retain(|channel, _| shared.restart_work_in_scope(*channel, RestartWork::Queue));
    restored_overrides
        .retain(|channel, _| shared.restart_work_in_scope(*channel, RestartWork::Queue));
    restored_dispatch_markers
        .retain(|marker| shared.restart_work_in_scope(marker.channel_id, RestartWork::Dispatch));
    let allowed_bot_ids_for_restore: Vec<u64> = {
        let settings = shared.settings.read().await;
        settings.allowed_bot_ids.clone()
    };
    let command_bot_id_for_restore = super::resolve_command_bot_user_id(shared).await;
    // Channels whose merge could not read or write their queue; that input is not discarded.
    let mut held = std::collections::HashMap::new();
    let mut stale_cards_to_delete: Vec<(ChannelId, MessageId, MessageId)> = Vec::new();
    // P1-1: Restore dispatch_role_overrides from queue snapshots
    for (thread_channel_id, alt_channel_id) in &restored_overrides {
        if !matches!(
            resolve_queued_channel_binding_status(http, provider, *thread_channel_id).await,
            RuntimeChannelBindingStatus::Owned
        ) {
            continue;
        }
        shared
            .dispatch
            .role_overrides
            .insert(*thread_channel_id, *alt_channel_id);
    }
    for marker in &restored_dispatch_markers {
        let Some(alt_channel_id) = marker.restored_override else {
            continue;
        };
        if !matches!(
            resolve_queued_channel_binding_status(http, provider, marker.channel_id).await,
            RuntimeChannelBindingStatus::Owned
        ) {
            continue;
        }
        shared
            .dispatch
            .role_overrides
            .insert(marker.channel_id, alt_channel_id);
    }
    if !restored_overrides.is_empty() {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 📋 FLUSH: restored {} dispatch_role_override(s) from queue snapshots",
            restored_overrides.len()
        );
    }
    if !restored_queues.is_empty() {
        let mut added = 0usize;
        let mut skipped_unowned = 0usize;
        let mut skipped_sender = 0usize;
        let mut skipped_duplicate = 0usize;
        let mut skipped_persist_error = 0usize;
        for (channel_id, items) in restored_queues {
            if !matches!(
                resolve_queued_channel_binding_status(http, provider, channel_id).await,
                RuntimeChannelBindingStatus::Owned
            ) {
                shared.finish_restart_work(channel_id, RestartWork::Queue);
                skipped_unowned += items.len();
                continue;
            }
            // #3864: the sender filter is stateless, so it stays
            // out-of-actor; collect the allowed items here. The merge
            // into the live queue (dedup + front-insert + persist) then
            // happens INSIDE the mailbox actor in one serialized step,
            // so a live reconcile-window `Enqueue` can no longer be lost
            // between an out-of-actor snapshot and a blind replace.
            let mut allowed_items: Vec<Intervention> = Vec::with_capacity(items.len());
            for item in items {
                if super::is_allowed_turn_sender(
                    &allowed_bot_ids_for_restore,
                    command_bot_id_for_restore,
                    item.author_id.get(),
                    item.author_is_bot,
                    &item.text,
                ) {
                    allowed_items.push(item);
                } else {
                    skipped_sender += 1;
                }
            }
            let allowed_count = allowed_items.len();
            if allowed_count == 0 {
                shared.finish_restart_work(channel_id, RestartWork::Queue);
                continue;
            }
            let candidates = allowed_items.clone();
            let merge =
                mailbox_merge_restored_queue_items(shared, provider, channel_id, allowed_items);
            let already = held.contains_key(&channel_id);
            let (result, installed) =
                held::guarded_merge(shared, provider, channel_id, already, merge).await;
            if let Some(error) = result.persistence_error {
                let stale = &mut stale_cards_to_delete;
                let entry = held::hold(&mut held, stale, channel_id, &error, installed);
                entry.queue = Some(candidates);
                // Merge-persist failed → the actor rolled the in-memory
                // queue back. The live reconcile-window enqueue survives
                // (it was persisted by its own `Enqueue` and lives in the
                // rolled-back-to previous queue). Surface the failure;
                // don't miscount the restored items as duplicates.
                skipped_persist_error += allowed_count;
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] 📋 FLUSH: persist failed merging {allowed_count} restored queue item(s) for channel {channel_id}: {error}"
                );
            } else {
                added += result.absorbed;
                shared.finish_restart_work(channel_id, RestartWork::Queue);
                skipped_duplicate += allowed_count - result.absorbed;
            }
        }
        let skipped = skipped_unowned + skipped_sender + skipped_duplicate + skipped_persist_error;
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 📋 FLUSH: restored {added} pending queue item(s) from disk (skipped {skipped}: unowned={skipped_unowned}, sender={skipped_sender}, duplicate_or_discarded={skipped_duplicate}, persist_error={skipped_persist_error})"
        );
    }
    #[cfg(test)]
    held::pause_after_queue_merges().await;
    if !restored_dispatch_markers.is_empty() {
        let mut added = 0usize;
        let mut skipped_unowned = 0usize;
        let mut skipped_sender = 0usize;
        let mut skipped_duplicate = 0usize;
        let mut skipped_persist_error = 0usize;
        for marker in restored_dispatch_markers {
            if !matches!(
                resolve_queued_channel_binding_status(http, provider, marker.channel_id).await,
                RuntimeChannelBindingStatus::Owned
            ) {
                shared.finish_restart_work(marker.channel_id, RestartWork::Dispatch);
                skipped_unowned += 1;
                continue;
            }
            if !super::is_allowed_turn_sender(
                &allowed_bot_ids_for_restore,
                command_bot_id_for_restore,
                marker.intervention.author_id.get(),
                marker.intervention.author_is_bot,
                &marker.intervention.text,
            ) {
                shared.finish_restart_work(marker.channel_id, RestartWork::Dispatch);
                skipped_sender += 1;
                continue;
            }
            let (channel_id, alt) = (marker.channel_id, marker.restored_override);
            let candidate = (marker.intervention.clone(), alt);
            let merge = mailbox_merge_restored_dispatch_marker(
                shared,
                provider,
                channel_id,
                marker.intervention,
                alt,
            );
            let already = held.contains_key(&channel_id);
            let (result, installed) =
                held::guarded_merge(shared, provider, channel_id, already, merge).await;
            if let Some(error) = result.persistence_error {
                skipped_persist_error += 1;
                let stale = &mut stale_cards_to_delete;
                let entry = held::hold(&mut held, stale, channel_id, &error, installed);
                entry.marker = Some(candidate);
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] 📋 FLUSH: persist failed merging restored dispatch marker for channel {}: {error}",
                    channel_id
                );
            } else {
                shared.finish_restart_work(channel_id, RestartWork::Dispatch);
                skipped_duplicate += usize::from(result.absorbed == 0);
                added += result.absorbed;
            }
        }
        let skipped = skipped_unowned + skipped_sender + skipped_duplicate + skipped_persist_error;
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 📋 FLUSH: restored {added} pending dispatch marker item(s) from disk (skipped {skipped}: unowned={skipped_unowned}, sender={skipped_sender}, duplicate_or_active={skipped_duplicate}, persist_error={skipped_persist_error})"
        );
    }

    let mut restored_queued_placeholders =
        super::queued_placeholders_store::load_queued_placeholders(provider, &shared.token_hash);
    // A held channel's undecided owners are not judged by the queued-only filter here.
    restored_queued_placeholders.retain(|(channel_id, _), _| {
        scope.is_none_or(|s| s.contains(channel_id)) && !held.contains_key(channel_id)
    });
    if !restored_queued_placeholders.is_empty() {
        let observed = super::queued_placeholders::observe_live_queue_message_ids(shared).await;
        // A channel whose actor never answered has no measured queue to judge its cards against.
        let (unmeasured, judged): (std::collections::HashMap<_, _>, _) =
            restored_queued_placeholders
                .into_iter()
                .partition(|((channel_id, _), _)| observed.unmeasured.contains(channel_id));
        let filter_outcome = filter_restored_queued_placeholders(judged, &observed.ids);
        let live: Vec<_> = filter_outcome.live.into_iter().chain(unmeasured).collect();
        let live_count = live.len();
        let uninstalled = super::queued_placeholders::install_restored_queued_placeholders(
            shared,
            live,
            &filter_outcome.channels_with_stale,
        )
        .await;
        let stale_count = filter_outcome.stale_count;
        let ts = chrono::Local::now().format("%H:%M:%S");
        if stale_count > 0 {
            tracing::info!(
                "  [{ts}] 📋 FLUSH: loaded {live_count} live queued-placeholder candidate(s) from disk; pruned {stale_count} stale mapping(s) with no live queue entry"
            );
        } else {
            tracing::info!(
                "  [{ts}] 📋 FLUSH: loaded {live_count} live queued-placeholder candidate(s) from disk"
            );
        }
        stale_cards_to_delete.extend(filter_outcome.stale_cards);
        stale_cards_to_delete.extend(uninstalled);
    }

    // P1-2: Warn about legacy queue files that cannot be restored
    if scope.is_none() {
        warn_legacy_pending_queue_files(provider);
    }

    (stale_cards_to_delete, held.into_values().collect())
}

#[cfg(all(test, unix))]
#[path = "queued_recovery_consent_tests.rs"]
mod consent_tests;

pub(in crate::services::discord) async fn complete_active_reconcile(shared: &Arc<SharedData>) {
    mark_reconcile_complete(shared);
    #[cfg(unix)]
    for channel in
        crate::services::turn_orchestrator::v2_channels(&shared.provider, &shared.token_hash)
    {
        super::super::router::wake_installed_owner(shared, channel).await;
    }
}
