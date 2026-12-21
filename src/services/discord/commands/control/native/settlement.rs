use std::{collections::BTreeSet, sync::Arc};

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};
use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptPhase, ClearAck, ClearEpisode, ClearEvent, ClearFence, ClearHostResult, ClearHostTarget,
    ClearProgress, ClearTargets, Control, SelectorExpectation, SelectorResult,
};
use adk_discord::services::discord::{
    native_owners::ChannelOwner,
    previous_provider_session::for_hosted_execution,
    shared_data::SharedData,
    shared_state::PortFuture,
    turn_finalizer::{active_supply::cancel_captured, native_effects::NativeEffectPorts},
};
use poise::serenity_prelude::ChannelId;

pub(in super::super) trait Checkpoint: Send {
    fn checkpoint<'a>(&'a mut self, target: Option<(i64, Option<&'a str>)>) -> PortFuture<'a, ()>;
}

pub(in super::super) type ApplyMemory =
    for<'a> fn(&'a Arc<SharedData>, ChannelId, BTreeSet<u64>, bool) -> PortFuture<'a, ()>;

type RetireHost = for<'a> fn(
    &'a Arc<SharedData>,
    &'a sqlx::PgPool,
    ClearHostTarget,
) -> PortFuture<'a, Result<(), String>>;

pub(in super::super) struct ClearActions {
    pub(super) apply_memory: ApplyMemory,
    pub(super) herdr_hosted: for<'a> fn(&'a SharedData, ChannelId) -> PortFuture<'a, bool>,
    pub(super) retire: RetireHost,
}

pub(in super::super) async fn route_clear(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    existing_only: bool,
    command: (Option<&str>, Option<&mut dyn Checkpoint>),
    actions: ClearActions,
) -> Option<Result<ClearProgress, String>> {
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return None;
    }
    let hosted = !existing_only
        && *provider == ProviderKind::Claude
        && crate::services::tui_o::writer::host::process_readiness().is_hosted(channel.get())
        && (actions.herdr_hosted)(shared, channel).await;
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
            || !existing_only
                && (hosted
                    || settlement.attempts().any(|(_, attempt)| {
                        attempt.attribution.is_some()
                            && attempt.phase.may_have_sent()
                            && (attempt.phase.unresolved()
                                || matches!(attempt.phase, AttemptPhase::OutcomeCommitted { .. }))
                    }))
    };
    if !relevant {
        return None;
    }
    if *provider != shared.provider {
        return Some(Err("native clear provider mismatch".into()));
    }
    Some(
        settle(
            shared,
            provider,
            channel,
            &owner,
            existing_only,
            command,
            actions,
        )
        .await,
    )
}

pub(super) async fn commit_verified_clear_host(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    request: uuid::Uuid,
    result: ClearHostResult,
    apply_memory: ApplyMemory,
) -> Result<(), String> {
    let (discarded, superseded) = {
        let mut state = owner.lock().await;
        let clear = state
            .settlement()
            .clear_fence()
            .filter(|clear| clear.fence().request == request)
            .ok_or("native clear fence changed")?;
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
        if clear.host_result().is_none() {
            let permit = state
                .settlement()
                .clear_permit()
                .ok_or("native clear permit changed")?;
            state
                .commit_clear(ClearEvent::Ack(permit, ClearAck::Host(result)))
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        (discarded, superseded)
    };

    apply_memory(shared, channel, discarded, superseded).await;

    let mut state = owner.lock().await;
    let permit = state
        .settlement()
        .clear_permit()
        .filter(|_| {
            state
                .settlement()
                .clear_fence()
                .is_some_and(|clear| clear.fence().request == request)
        })
        .ok_or("native clear permit changed")?;
    state
        .commit_clear(ClearEvent::Ack(permit, ClearAck::MemoryApplied))
        .await
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

fn exact_audit_target(
    fence: &ClearFence,
    explicit_row: Option<i64>,
) -> Result<Option<(i64, Option<&str>)>, String> {
    let row = match &fence.selector {
        SelectorExpectation::Captured(value) => Some(
            value["session_row_id"]
                .as_i64()
                .filter(|row| *row > 0)
                .ok_or("native clear selector row unavailable")?,
        ),
        SelectorExpectation::VerifiedAbsent => None,
    };
    if explicit_row.is_some_and(|expected| Some(expected) != row)
        || fence
            .host
            .as_ref()
            .is_some_and(|host| Some(host.row) != row)
    {
        return Err("native clear target differs from the authorized session".into());
    }
    Ok(row.map(|row| (row, fence.host.as_ref().map(|host| host.locator.as_str()))))
}

async fn settle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    owner: &ChannelOwner,
    existing_only: bool,
    (explicit_key, mut audit): (Option<&str>, Option<&mut dyn Checkpoint>),
    ClearActions {
        apply_memory,
        retire,
        ..
    }: ClearActions,
) -> Result<ClearProgress, String> {
    let boot = crate::services::herdr_launch::clear_epoch::begin_clear(
        provider.as_str(),
        &shared.token_hash,
        channel.get(),
    );
    let transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .map_err(|_| "native clear transition busy")?;
    if boot.overlapped_startup() {
        return Err("native clear overlaps an unconfirmed launch".into());
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native clear PG unavailable")?;
    let explicit_row = if let Some(key) = explicit_key.map(str::trim).filter(|key| !key.is_empty())
    {
        match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
            HostedLookup::Found(row) => Some(row.session_id()),
            _ => return Err("native clear explicit session key unconfirmed".into()),
        }
    } else {
        None
    };
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(provider, channel);
    mailbox.v2_ensure_channel(&persistence, channel).await?;
    let mut state = owner.lock().await;
    if existing_only
        && let Some(clear) = state
            .settlement()
            .clear_fence()
            .filter(|clear| clear.confirmed())
    {
        return Ok(clear.clone());
    }
    if state
        .settlement()
        .clear_fence()
        .is_none_or(|clear| clear.confirmed())
    {
        let current = mailbox
            .try_snapshot()
            .await
            .map_err(|error| format!("{error:?}"))?;
        if !current.intervention_queue.is_empty() {
            return Err("native clear has an unadopted in-memory original".into());
        }
        let candidates: Vec<_> = state
            .settlement()
            .attempts()
            .filter_map(|(id, a)| {
                let attr = a.attribution.as_ref()?;
                let episode = attr.owning_episode.as_ref()?;
                (a.phase.may_have_sent()
                    && (a.phase.unresolved()
                        || matches!(a.phase, AttemptPhase::OutcomeCommitted { .. })))
                .then(|| ClearEpisode {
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
        let channel_id = channel.get().to_string();
        let lookup = load_hosted_execution_pg(
            pool,
            HostedLookupKey::Canonical {
                provider: provider.as_str(),
                identity: CanonicalSessionIdentity {
                    kind: SessionIdentityKind::DiscordChannel,
                    discord_token_hash: &shared.token_hash,
                    channel_id: &channel_id,
                },
            },
        )
        .await;
        let (selector, host) = match lookup {
            HostedLookup::Missing if episode.is_none() => {
                (SelectorExpectation::VerifiedAbsent, None)
            }
            HostedLookup::Found(row) => {
                let record = match &row.record {
                    HostedRecord::Known(record) => Some(record),
                    HostedRecord::Legacy if episode.is_none() => None,
                    _ => return Err("native clear selector or host unknown".into()),
                };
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
                selector.previous_transcript = for_hosted_execution(pool, provider, channel, &row)
                    .await?
                    .and_then(|previous| Some((previous.session_id, previous.path?)));
                let host = record
                    .map(|execution| {
                        Ok::<_, String>(ClearHostTarget {
                            locator: row
                                .session_key()
                                .ok_or("native clear host locator missing")?
                                .to_owned(),
                            row: row.session_id(),
                            execution: execution.clone(),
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
            return Err("native clear requires Herdr termination permission".into());
        }
        let queue = {
            let persistence = persistence.clone();
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native clear queue unavailable")?
                        .capture_native_clear(&persistence, channel)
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
        let target = exact_audit_target(&fence, explicit_row)?;
        if let Some(audit) = audit.take() {
            audit.checkpoint(target).await;
        }
        state
            .commit_clear(ClearEvent::Fence(Box::new(fence)))
            .await
            .map_err(|e| format!("{e:?}"))?;
    }
    let progress = state
        .settlement()
        .clear_fence()
        .ok_or("native clear fence unavailable")?;
    let fence = progress.fence().clone();
    let target = exact_audit_target(&fence, explicit_row)?;
    drop(state);
    if let Some(audit) = audit {
        audit.checkpoint(target).await;
    }
    if let Some(episode) = &fence.episode {
        let pending = owner
            .lock()
            .await
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| a.phase.unresolved());
        if pending {
            cancel_captured(owner, provider, channel.get(), &episode.attempt).await?;
        }
        let mut state = owner.lock().await;
        let cancelled = state
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| matches!(a.phase.control(), Some(Control::Cancelled { .. })));
        if cancelled {
            let permit = state
                .settlement()
                .clear_permit()
                .ok_or("native clear permit unavailable")?;
            state
                .commit_clear(ClearEvent::Ack(permit, ClearAck::Cancelled))
                .await
                .map_err(|e| format!("{e:?}"))?;
        }
    }
    let effects_pending = !owner.lock().await.settlement().clear_removal_ready();
    let transition = if let Some(episode) = &fence.episode
        && effects_pending
    {
        drop(transition);
        NativeEffectPorts::new(shared)
            .drive(owner, &episode.attempt)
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
    let current = state
        .settlement()
        .clear_fence()
        .ok_or("native clear fence unavailable")?;
    if current.fence().request != fence.request {
        return Err("native clear fence changed".into());
    }
    if current.confirmed() || !state.settlement().clear_removal_ready() {
        return Ok(current.clone());
    }
    if current.discarded().is_none() {
        let queue = fence
            .queue
            .clone()
            .ok_or("native clear exact queue proof missing")?;
        let persistence = persistence.clone();
        let request = fence.request;
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native clear queue unavailable")?
                    .remove_native_clear(&persistence, channel, request, &queue)
            })
            .await?;
        let permit = state
            .settlement()
            .clear_permit()
            .ok_or("native clear permit unavailable")?;
        state
            .commit_clear(ClearEvent::Ack(
                permit,
                ClearAck::Removed(fence.targets.clone()),
            ))
            .await
            .map_err(|e| format!("{e:?}"))?;
    }
    if !acknowledge_native_selector(pool, &mut state, shared, channel.get()).await? {
        return Err("native clear selector not confirmed".into());
    }
    let current = state
        .settlement()
        .clear_fence()
        .ok_or("native clear fence unavailable")?;
    let finished_host = current.host_result().cloned().or_else(|| {
        if fence.host.is_none() {
            Some(ClearHostResult::VerifiedAbsent)
        } else if current.selector_result() == Some(SelectorResult::Superseded) {
            Some(ClearHostResult::Superseded)
        } else {
            fence
                .host
                .as_ref()
                .filter(|host| {
                    host.execution.state
                        == crate::db::dispatched_sessions::hosted_execution::HostedState::Retired
                })
                .map(|host| ClearHostResult::ExactEnd(Box::new(host.clone())))
        }
    });
    drop(state);
    if let Some(result) = finished_host {
        commit_verified_clear_host(shared, channel, owner, fence.request, result, apply_memory)
            .await?;
        drop(transition);
    } else if let Some(host) = fence.host {
        drop(transition);
        retire(shared, pool, host).await?;
    }
    if let Some(episode) = &fence.episode {
        NativeEffectPorts::new(shared)
            .drive(owner, &episode.attempt)
            .await?;
    }
    let state = owner.lock().await;
    let progress = state
        .settlement()
        .clear_fence()
        .filter(|clear| clear.fence().request == fence.request)
        .ok_or("native clear fence changed")?;
    Ok(progress.clone())
}

async fn acknowledge_native_selector(
    pool: &sqlx::PgPool,
    store: &mut crate::services::turn_orchestrator::native_settlement::ChannelStore,
    shared: &SharedData,
    channel: u64,
) -> Result<bool, String> {
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, SelectorSnapshot, clear_absent_selector_pg, clear_selector_pg,
    };
    use crate::services::turn_orchestrator::native_settlement::{
        ClearAck, ClearEvent, SelectorExpectation, SelectorResult,
    };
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
            let snapshot: SelectorSnapshot =
                serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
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
    let permit = state
        .clear_permit()
        .ok_or("native selector clear permit missing")?;
    store
        .commit_clear(ClearEvent::Ack(permit, ClearAck::Selector(status)))
        .await
        .map_err(|error| format!("{error:?}"))?;
    Ok(true)
}
