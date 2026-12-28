use crate::services::discord::catch_up::scan_progress::discard_cleared_backlog;
use crate::services::discord::commands::control::clear_teardown::record_hosted_clear;
use crate::services::discord::host_defer_gate::host_decision_of;
use std::sync::Arc;

use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::codex_tui::execution_end::hosted as codex_end;
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptPhase, Attribution, ChannelStore, ClearAck, ClearEpisode, ClearEvent, ClearFence,
    ClearHostResult, ClearHostTarget, ClearProgress, ClearTargets, Control, SelectorExpectation,
    SelectorResult,
};
use adk_discord::services::discord::{
    native_owners::ChannelOwner,
    previous_provider_session::for_hosted_execution,
    shared_data::SharedData,
    turn_finalizer::{
        TurnKey,
        active_supply::{cancel_captured, canonical_host, recover_ended, settle_ended},
        cleanup::schedule_input_reaction,
        native_effects::NativeEffectPorts,
    },
};
use tracing::warn;

use super::super::clear_audit::ClearAudit;

async fn checkpoint(audit: &mut ClearAudit<'_>, target: Option<(i64, Option<&str>)>) {
    match target {
        Some((row, locator)) => audit.checkpoint_hosted(row, locator).await,
        None => audit.checkpoint(None).await,
    }
}

pub(in super::super) async fn route_clear(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    existing_only: bool,
    audit: Option<&mut ClearAudit<'_>>,
) -> Option<Result<ClearProgress, String>> {
    crate::services::agy_acp::dialect::Dialect::named(provider.as_str())?;
    let relayed = uses_relay(provider, channel.get());
    let hosted = !existing_only
        && !relayed
        && *provider == ProviderKind::Claude
        && crate::services::tui_o::writer::host::process_readiness().is_hosted(channel.get())
        && host_decision_of(shared, provider, channel.get())
            .await
            .endpoint()
            .is_some();
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return hosted.then(|| Err("native channel owner not active".into()));
    };
    let owner = match if hosted {
        owners.channel(channel.get()).await.map(Some)
    } else {
        owners.existing(channel.get()).await
    } {
        Ok(owner) => owner?,
        Err(detail) => return Some(Err(detail)),
    };
    let _driver = if existing_only {
        owner.clear_driver.try_lock().ok()?
    } else {
        owner.clear_driver.lock().await
    };
    let relevant = {
        let state = owner.lock().await;
        let settlement = state.settlement();
        settlement
            .clear_fence()
            .is_some_and(|clear| !clear.confirmed())
            || !(existing_only || relayed)
                && (hosted
                    || settlement.attempts().any(|(_, attempt)| {
                        attempt.attribution.is_some() && attempt.phase.awaits_native_clear()
                    }))
    };
    if !relevant {
        if existing_only {
            return None;
        }
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(provider);
        let held = mailbox
            .v2_check_kept_file(&persistence, channel, |owner| {
                owner.recover()?;
                Ok(owner.has_native_held())
            })
            .await;
        match held {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => return Some(Err(error)),
        }
    }
    if *provider != shared.provider {
        return Some(Err("native clear provider mismatch".into()));
    }
    let ready = prepare(shared, channel, &owner, existing_only, false);
    let ready = match Box::pin(ready).await {
        Ok(ready) => ready,
        Err(error) => return Some(Err(error.into_owned())),
    };
    Some(Box::pin(settle(shared, channel, &owner, existing_only, audit, ready)).await)
}

fn progress(store: &ChannelStore, request: uuid::Uuid) -> Result<&ClearProgress, String> {
    store
        .settlement()
        .clear_fence()
        .filter(|clear| clear.fence().request == request)
        .ok_or_else(|| "native clear fence changed".into())
}

async fn ack(store: &mut ChannelStore, ack: ClearAck) -> Result<(), String> {
    let permit = store
        .settlement()
        .clear_permit()
        .ok_or("native clear permit unavailable")?;
    store
        .commit_clear(ClearEvent::Ack(permit, ack))
        .await
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

async fn settle_episode(
    ports: NativeEffectPorts<'_>,
    owner: &ChannelOwner,
    fence: &ClearFence,
    retired: bool,
) -> Result<bool, String> {
    if let Some(episode) = &fence.episode {
        let pending = owner
            .lock()
            .await
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| a.phase.unresolved());
        if pending && !retired && fence.cancel_after_host() {
            return Ok(true);
        }
        if pending {
            ports.settle_if_answered(owner, &episode.attempt).await;
            cancel_captured(owner, &episode.attempt).await?;
        }
        let mut state = owner.lock().await;
        progress(&state, fence.request)?;
        let cancelled = state
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| matches!(a.phase.control(), Some(Control::Cancelled { .. })));
        if cancelled {
            ack(&mut state, ClearAck::Cancelled).await?;
        }
    }
    Ok(false)
}

fn targets_input(
    episode: Option<&ClearEpisode>,
    host: Option<&ClearHostTarget>,
    attr: &Attribution,
) -> bool {
    let target = &attr.key.attempt.target;
    episode.is_some_and(|ep| &ep.target == target)
        || host.is_some_and(|h| h.execution.holds_target(&serde_json::json!(target)))
}

pub(super) async fn commit_verified_clear_host(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    request: uuid::Uuid,
    result: ClearHostResult,
) -> Result<(), String> {
    let (discarded, superseded, deferred, ended) = {
        let mut state = owner.lock().await;
        let clear = progress(&state, request)?;
        if clear.selector_result().is_none()
            || clear.host_result().is_some_and(|host| host != &result)
        {
            return Err("native clear selector or host changed".into());
        }
        if clear.memory_applied() {
            return Ok(());
        }
        let discarded = clear
            .discarded()
            .ok_or("native clear removal unconfirmed")?
            .clone();
        let superseded = clear.selector_result() == Some(SelectorResult::Superseded);
        let deferred = clear
            .fence()
            .cancel_after_host()
            .then(|| clear.fence().clone());
        let ended = if clear.host_result().is_none() {
            ack(&mut state, ClearAck::Host(result.clone())).await?;
            match result {
                ClearHostResult::ExactEnd(host) => Some(host.execution),
                _ => None,
            }
        } else {
            None
        };
        (discarded, superseded, deferred, ended)
    };
    if let Some(execution) = ended {
        record_hosted_clear(channel.get(), &execution);
        if let Err(error) = codex_end::record_clear(channel.get(), &execution) {
            warn!(channel_id = channel.get(), %error, "codex clear retirement evidence unavailable");
        }
    }
    if let Some(fence) = deferred {
        settle_episode(NativeEffectPorts::new(shared), owner, &fence, true).await?;
    }

    let state = owner.lock().await;
    let clear = progress(&state, request)?;
    let fence = clear.fence();
    let mut followers = Vec::new();
    let mut joined = Vec::new();
    for (id, attempt) in state.settlement().attempts() {
        let Some(attr) = attempt.attribution.as_ref() else {
            continue;
        };
        if superseded || !targets_input(fence.episode.as_ref(), fence.host.as_ref(), attr) {
            continue;
        }
        let cancel = matches!(
            attempt.phase,
            AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
        );
        if attr.owning_episode.is_none() && (cancel || attempt.phase.outcome().is_some()) {
            followers.push((id.clone(), cancel));
        }
        if attempt.phase.unresolved() && attempt.phase.may_have_sent()
            || clear.cancelled() && fence.episode.as_ref().is_some_and(|ep| &ep.attempt == id)
        {
            joined.extend(attr.members().flat_map(|member| &member.sources));
        }
    }
    let primary = fence.episode.as_ref().map(|ep| ep.episode.user_message_id);
    let queued = fence.queue.iter().flat_map(|queue| queue.sources(true));
    let seen: std::collections::BTreeSet<_> = queued
        .chain(joined)
        .filter(|source| Some(source.message_id) != primary)
        .map(|source| (source.message_id, source.queued_generation))
        .collect();
    drop(state);
    for (id, cancel) in followers {
        if !settle_ended(shared, owner, &id, cancel).await? {
            return Err("native clear follower settlement pending".into());
        }
    }
    if !superseded {
        super::clear_session_memory(shared, channel).await?;
    }
    discard_cleared_backlog(
        shared,
        &ProviderKind::Claude,
        channel,
        discarded.into_iter(),
    );
    let mut state = owner.lock().await;
    progress(&state, request)?;
    ack(&mut state, ClearAck::MemoryApplied).await?;
    drop(state);
    for (message, generation) in seen {
        schedule_input_reaction(
            shared,
            TurnKey::new(channel, message, generation),
            "native_clear_cancelled",
        );
    }
    Ok(())
}

fn exact_audit_target(fence: &ClearFence) -> Result<Option<(i64, Option<&str>)>, String> {
    let row = match &fence.selector {
        SelectorExpectation::Captured(value) => Some(
            value["session_row_id"]
                .as_i64()
                .filter(|row| *row > 0)
                .ok_or("native clear selector row unavailable")?,
        ),
        SelectorExpectation::VerifiedAbsent => None,
    };
    if fence
        .host
        .as_ref()
        .is_some_and(|host| Some(host.row) != row)
    {
        return Err("native clear target differs from the authorized session".into());
    }
    Ok(row.map(|row| (row, fence.host.as_ref().map(|host| host.locator.as_str()))))
}

pub(in super::super) struct Prepared<'a> {
    _boot: crate::services::hosted_launch::clear_epoch::ClearGuard,
    transition: tokio::sync::OwnedMutexGuard<()>,
    state: tokio::sync::MutexGuard<'a, ChannelStore>,
    pub(in super::super) fence: Option<Box<ClearFence>>,
}

pub(in super::super) async fn prepare<'a>(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &'a ChannelOwner,
    existing_only: bool,
    idle_only: bool,
) -> Result<Prepared<'a>, std::borrow::Cow<'static, str>> {
    let provider = &shared.provider;
    let boot = crate::services::hosted_launch::clear_epoch::begin_clear(
        provider.as_str(),
        &shared.token_hash,
        channel.get(),
    );
    if boot.overlapped_startup() {
        let wait =
            crate::services::discord::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT;
        tokio::time::timeout(wait, boot.wait_idle())
            .await
            .map_err(|_| "native clear overlaps an unconfirmed launch")?;
    }
    let transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .map_err(|_| "native clear transition busy")?;
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native clear PG unavailable")?;
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(provider);
    mailbox.v2_ensure_channel(&persistence, channel).await?;
    let mut state = if idle_only {
        owner.try_lock().map_err(|_| "owner busy")?
    } else {
        owner.lock().await
    };
    let clear = state.settlement().clear_fence();
    if idle_only {
        if clear.is_some_and(|c| !c.confirmed()) {
            return Err("clear in progress".into());
        }
        if state
            .settlement()
            .attempts()
            .any(|(_, a)| a.phase.awaits_native_clear() && a.attribution.is_some())
        {
            return Err("active attempt".into());
        }
    }
    let fence = if clear.is_none_or(|c| !existing_only && c.confirmed()) {
        let current = mailbox
            .try_snapshot()
            .await
            .map_err(|error| format!("{error:?}"))?;
        let lookup = canonical_host(shared, pool, channel).await;
        let selected = match &lookup {
            HostedLookup::Found(row) => match &row.record {
                HostedRecord::Known(host)
                    if idle_only
                        && host.state != HostedState::Retired
                        && !(host.state == HostedState::Bound
                            && crate::services::session_host::hosted_run::of(host)
                                .is_some_and(|run| run.rests())) =>
                {
                    return Err("host busy".into());
                }
                HostedRecord::Known(host) => Some(host),
                HostedRecord::Legacy => None,
                HostedRecord::Unknown(_) => return Err("native clear host unknown".into()),
            },
            HostedLookup::Missing => None,
            _ => return Err("native clear selector read unconfirmed".into()),
        };
        let candidates: Vec<_> = state
            .settlement()
            .attempts()
            .filter_map(|(id, a)| {
                let attr = a.attribution.as_ref()?;
                let episode = attr.owning_episode.as_ref()?;
                let target = &attr.key.attempt.target;
                let active = current.active_user_message_id.map(|m| m.get())
                    == Some(episode.user_message_id)
                    && current.active_turn_nonce.as_deref() == Some(episode.turn_nonce.as_str());
                let selected = selected.is_some_and(|host| {
                    host.state != HostedState::Retired
                        && host.execution_nonce == target.execution_nonce
                });
                (a.phase.awaits_native_clear() && (active || selected)).then(|| ClearEpisode {
                    attempt: id.clone(),
                    episode: episode.clone(),
                    target: attr.key.attempt.target.clone(),
                })
            })
            .collect();
        let episode = match candidates.as_slice() {
            [] if current.cancel_token.is_none() => None,
            [only]
                if current.cancel_token.is_none()
                    || (current.active_user_message_id.map(|message| message.get())
                        == Some(only.episode.user_message_id)
                        && current.active_turn_nonce.as_deref()
                            == Some(only.episode.turn_nonce.as_str())) =>
            {
                Some(only.clone())
            }
            _ => return Err("native clear cannot prove the exact primary".into()),
        };
        let (selector, host) = match &lookup {
            HostedLookup::Missing if episode.is_none() => {
                (SelectorExpectation::VerifiedAbsent, None)
            }
            HostedLookup::Found(row) => {
                let record = selected;
                if episode.as_ref().is_some_and(|ep| {
                    record.is_none_or(|r| {
                        r.execution_nonce != ep.target.execution_nonce
                            || r.owner.logical_key != ep.target.owner
                    })
                }) {
                    return Err("native clear host changed".into());
                }
                let bound = episode
                    .as_ref()
                    .and_then(|ep| state.native_ticket(&ep.attempt))
                    .and_then(|ticket| ticket.source);
                let mut selector =
                    crate::db::dispatched_sessions::rotation_selector::capture_selector_pg(
                        pool,
                        row.session_id(),
                        provider.as_str(),
                        &shared.token_hash,
                        &channel.get().to_string(),
                        record.map(|record| {
                            (
                                record.execution_nonce.as_str(),
                                bound
                                    .as_ref()
                                    .filter(|source| {
                                        source.target["execution_nonce"] == record.execution_nonce
                                            && source.target["owner"] == record.owner.logical_key
                                    })
                                    .map(|source| source.session_id.as_str()),
                            )
                        }),
                    )
                    .await?
                    .ok_or("native clear selector unconfirmed")?;
                let previous = match for_hosted_execution(pool, provider, channel, row).await {
                    Err(error) if record.is_some_and(|host| host.state == HostedState::Pending) => {
                        let HostedLookup::Found(bound) =
                            canonical_host(shared, pool, channel).await
                        else {
                            return Err(error.into());
                        };
                        if row.session_id() != bound.session_id()
                            || row.session_key() != bound.session_key()
                            || !matches!(&bound.record, HostedRecord::Known(current)
                                if record.is_some_and(|host| host.bound_as(current)))
                        {
                            return Err(error.into());
                        }
                        for_hosted_execution(pool, provider, channel, &bound).await?
                    }
                    result => result?,
                };
                selector.previous_transcript =
                    previous.and_then(|previous| Some((previous.session_id, previous.path?)));
                let host = record
                    .map(|execution| {
                        Ok::<_, String>(ClearHostTarget {
                            locator: row
                                .session_key()
                                .ok_or("native clear host locator missing")?
                                .to_owned(),
                            row: row.session_id(),
                            execution: (**execution).clone(),
                        })
                    })
                    .transpose()?;
                (
                    SelectorExpectation::Captured(
                        serde_json::to_value(selector).map_err(|e| e.to_string())?,
                    ),
                    host,
                )
            }
            _ => return Err("native clear selector read unconfirmed".into()),
        };
        if host.as_ref().is_some_and(|target| {
            target.execution.state
                != crate::db::dispatched_sessions::hosted_execution::HostedState::Retired
        }) && !crate::services::session_host::operation_policy::terminate_enabled()
        {
            return Err("native clear requires session termination permission".into());
        }
        drop(state);
        #[cfg(test)]
        if let Ok(Some(receipt)) = super::AFTER_CLEAR_CAPTURE.try_with(std::cell::Cell::take) {
            receipt.await;
        }
        let protected = episode.as_ref().map(|ep| &ep.attempt);
        if recover_ended(shared, channel, owner, Some((&lookup, protected)), None)
            .await?
            .is_none()
        {
            return Err("native clear recovery pending".into());
        }
        state = owner.lock().await;
        let (queue, settled) = {
            let live: Vec<_> = state
                .settlement()
                .attempts()
                .filter_map(|(_, a)| {
                    let attr = a.attribution.as_ref()?;
                    (a.phase.awaits_native_clear()
                        && targets_input(episode.as_ref(), host.as_ref(), attr))
                    .then(|| attr.original_group())
                })
                .collect();
            let persistence = persistence.clone();
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native clear queue unavailable")?
                        .capture_native_clear(&persistence, channel, |group| !live.contains(group))
                })
                .await?
        };
        let reservations = state
            .settlement()
            .attempts()
            .filter_map(|(id, a)| {
                let exact = a
                    .attribution
                    .as_ref()
                    .is_some_and(|attr| Some(&attr.key) == queue.reservation());
                (exact
                    && matches!(
                        a.phase,
                        AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                    ))
                .then_some(id.clone())
            })
            .collect();
        let targets = ClearTargets {
            originals: queue.originals(),
            settled,
            reservations,
            markers: queue.markers(),
        };
        let fence = ClearFence {
            request: uuid::Uuid::new_v4(),
            epoch: state.settlement().epoch(),
            revision: state.settlement().revision(),
            episode,
            targets,
            selector,
            queue: Some(queue),
            host,
        };
        if boot.overlapped_startup()
            && !(fence.cancel_after_host() && current.cancel_token.is_some())
        {
            return Err("native clear overlaps an unconfirmed launch".into());
        }
        exact_audit_target(&fence)?;
        Some(Box::new(fence))
    } else {
        None
    };
    Ok(Prepared {
        _boot: boot,
        transition,
        state,
        fence,
    })
}

pub(in super::super) async fn settle(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    existing_only: bool,
    mut audit: Option<&mut ClearAudit<'_>>,
    prepared: Prepared<'_>,
) -> Result<ClearProgress, String> {
    let mut state = prepared.state;
    let transition = prepared.transition;
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native clear PG unavailable")?;
    if let Some(fence) = prepared.fence {
        let target = exact_audit_target(&fence)?;
        if let Some(audit) = audit.take() {
            checkpoint(audit, target).await;
        }
        state
            .commit_clear(ClearEvent::Fence(fence))
            .await
            .map_err(|e| format!("{e:?}"))?;
    } else if let Some(clear) = state.settlement().clear_fence().filter(|c| c.confirmed()) {
        return Ok(clear.clone());
    }
    let fence = state
        .settlement()
        .clear_fence()
        .ok_or("native clear fence unavailable")?
        .fence()
        .clone();
    let target = exact_audit_target(&fence)?;
    drop(state);
    if let Some(audit) = audit {
        checkpoint(audit, target).await;
    }
    let retired = fence
        .host
        .as_ref()
        .is_some_and(|host| host.execution.state == HostedState::Retired);
    let pending = settle_episode(NativeEffectPorts::new(shared), owner, &fence, retired).await?;
    let effects_pending = !owner.lock().await.settlement().clear_removal_ready();
    let transition = if let Some(episode) = &fence.episode
        && effects_pending
    {
        drop(transition);
        NativeEffectPorts::new(shared)
            .drive_execution(owner, &episode.attempt, retired)
            .await?;
        shared
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| "native clear transition busy after effects")?
    } else {
        transition
    };
    let mut state = owner.lock().await;
    let current = progress(&state, fence.request)?;
    if current.confirmed() || !state.settlement().clear_removal_ready() {
        return Ok(current.clone());
    }
    if current.discarded().is_none() {
        let queue = fence
            .queue
            .clone()
            .ok_or("native clear exact queue proof missing")?;
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(&shared.provider);
        let request = fence.request;
        let settled = fence.targets.settled.clone();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native clear queue unavailable")?
                    .remove_native_clear(&persistence, channel, request, &queue, &settled)
            })
            .await?;
        ack(&mut state, ClearAck::Removed(fence.targets.clone())).await?;
    }
    if !acknowledge_native_selector(pool, &mut state, shared, channel.get()).await? {
        return Err("native clear selector not confirmed".into());
    }
    let current = progress(&state, fence.request)?;
    let finished_host = match (current.host_result(), &fence.host) {
        (Some(result), _) => Some(result.clone()),
        (_, None) => Some(ClearHostResult::VerifiedAbsent),
        _ if current.selector_result() == Some(SelectorResult::Superseded) => {
            Some(ClearHostResult::Superseded)
        }
        (_, Some(host)) if retired => Some(ClearHostResult::ExactEnd(Box::new(host.clone()))),
        _ => None,
    };
    drop(state);
    if let Some(result) = finished_host {
        commit_verified_clear_host(shared, channel, owner, fence.request, result).await?;
        drop(transition);
    } else if let Some(host) = fence.host {
        drop(transition);
        use adk_discord::services::discord::session_termination::{
            OperatorTerminate, TerminationResult, terminate_explicit_session,
        };

        let request = OperatorTerminate {
            session_key: host.locator,
            execution_nonce: host.execution.execution_nonce,
        }
        .after_retire(|_| async { TerminationResult::Retired });
        let request = if existing_only && pending {
            request.confirm_clear()
        } else {
            request.for_clear()
        };
        match terminate_explicit_session(request, shared.clone(), pool).await {
            TerminationResult::Retired => {}
            result => return Err(result.outcome().1),
        }
    }
    if let Some(episode) = &fence.episode {
        NativeEffectPorts::new(shared)
            .drive_execution(owner, &episode.attempt, retired)
            .await?;
    }
    let state = owner.lock().await;
    progress(&state, fence.request).cloned()
}

async fn acknowledge_native_selector(
    pool: &sqlx::PgPool,
    store: &mut ChannelStore,
    shared: &SharedData,
    channel: u64,
) -> Result<bool, String> {
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, SelectorSnapshot, clear_absent_selector_pg, clear_selector_pg,
    };
    use crate::services::tui_o::writer::physical_end;
    let provider = shared.provider.as_str();
    let token_hash = &shared.token_hash;
    let state = store.settlement();
    let clear = state.clear_fence().ok_or("native clear fence missing")?;
    if clear.selector_result().is_some() {
        return Ok(true);
    }
    if !state.clear_removal_ready() || state.channel() != channel {
        return Ok(false);
    }
    let request = clear.fence().request;
    let status = match &clear.fence().selector {
        SelectorExpectation::VerifiedAbsent => {
            if !clear_absent_selector_pg(pool, provider, token_hash, channel, request).await? {
                return Ok(false);
            }
            SelectorResult::VerifiedAbsent
        }
        SelectorExpectation::Captured(value) => {
            let mut snapshot: SelectorSnapshot =
                serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
            if let Some(host) = &clear.fence().host
                && let Some(bound) = physical_end::bound(
                    &shared.provider,
                    channel,
                    &host.execution.owner.logical_key,
                )?
                && bound.nonce() == host.execution.execution_nonce
            {
                snapshot.bind(bound.session_id());
            }
            if !snapshot.matches_scope(provider, token_hash, channel) {
                return Ok(false);
            }
            match clear_selector_pg(pool, &snapshot, request).await? {
                SelectorClear::Cleared => SelectorResult::Reset,
                SelectorClear::Superseded => SelectorResult::Superseded,
                SelectorClear::Changed | SelectorClear::Unconfirmed => return Ok(false),
            }
        }
    };
    ack(store, ClearAck::Selector(status)).await?;
    Ok(true)
}
