//! In-memory session and pending-reset state cleared when a user ends a session.

use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::super::SharedData;

/// The cleared channel's in-memory provider session, history, uploads and role override.
pub(super) async fn clear_session_memory(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) {
    {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            super::super::super::settings::cleanup_channel_uploads(channel_id);
            session.clear_provider_session();
            session.history.clear();
            session.pending_uploads.clear();
            session.cleared = true;
        }
    }
    shared.dispatch.role_overrides.remove(&channel_id);
}

/// A process reset applies the pending fast-mode, goals and model resets and relaunches, so their
/// markers go.
pub(super) async fn clear_process_reset_pending(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) {
    super::super::config::clear_fast_mode_reset_pending_for_channel(shared, channel_id);
    super::super::config::clear_codex_goals_reset_pending_for_channel(shared, channel_id);
    let overrides = &shared.overrides;
    overrides.model_session_reset_pending.remove(&channel_id);
    overrides.session_reset_pending.remove(&channel_id);
    super::clear_all_fast_mode_reset_markers(shared, channel_id).await;
    super::persist_codex_goals_reset_marker(shared, channel_id, false).await;
    super::release_relaunch_pending(shared, channel_id).await;
    super::relaunch::forget(channel_id);
}

#[cfg(unix)]
mod settlement {
    use super::super::clear_audit::ClearAudit;
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::services::discord::{
        herdr_terminate::{OperatorTerminate, TerminationResult, terminate_explicit_herdr},
        turn_finalizer::{native_control::cancel_owned, native_effects::NativeEffectPorts},
    };
    use adk_discord::services::discord::{native_owners::ChannelOwner, shared_state::NativeClearPorts};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptPhase, ClearAck, ClearEpisode, ClearEvent, ClearFence, ClearHostResult,
        ClearHostTarget, ClearTargets, Control, SelectorExpectation, SelectorResult,
    };
    use serenity::{ChannelId, MessageId};

    pub(in crate::services::discord) fn clear_ports() -> NativeClearPorts {
        NativeClearPorts {
            resume,
            commit_host: |shared, channel, owner, request, result| {
                Box::pin(commit_verified_clear_host(
                    shared, channel, owner, request, result,
                ))
            },
        }
    }

    fn resume(
        shared: &Arc<SharedData>,
        channel: ChannelId,
    ) -> crate::services::discord::shared_state::PortFuture<'_, ()> {
        Box::pin(async move {
            let _ = route_clear(shared, &ProviderKind::Claude, channel, true, (None, None)).await;
        })
    }

    pub(in crate::services::discord::commands::control) async fn clear_command(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        explicit_key: Option<&str>,
        audit: Option<&mut ClearAudit<'_>>,
    ) -> Option<super::super::ClearReport> {
        route_clear(shared, provider, channel, false, (explicit_key, audit)).await
    }

    async fn route_clear(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        existing_only: bool,
        command: (Option<&str>, Option<&mut ClearAudit<'_>>),
    ) -> Option<super::super::ClearReport> {
        if *provider != ProviderKind::Claude {
            return None;
        }
        let hosted = !existing_only
            && crate::services::tui_o::writer::host::process_readiness().is_hosted(channel.get());
        let Some(owners) = shared.restart.native_channel_owners.get() else {
            return hosted.then(|| unconfirmed("native channel owner not active"));
        };
        let owner = match if hosted {
            owners.channel(channel.get()).await.map(Some)
        } else {
            owners.existing(channel.get()).await
        } {
            Ok(Some(owner)) => owner,
            Ok(None) => return None,
            Err(detail) => return Some(unconfirmed(&detail)),
        };
        let relevant = {
            let state = owner.lock().await;
            if existing_only {
                state
                    .settlement()
                    .clear_fence()
                    .is_some_and(|clear| !clear.confirmed())
            } else {
                true
            }
        };
        if !relevant {
            return None;
        }
        Some(
            match settle(shared, provider, channel, &owner, existing_only, command).await {
                Ok(report) => report,
                Err(detail) => unconfirmed(&detail),
            },
        )
    }

    async fn commit_verified_clear_host(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        owner: &ChannelOwner,
        request: uuid::Uuid,
        result: ClearHostResult,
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

        if !superseded {
            super::clear_session_memory(shared, channel).await;
            super::clear_process_reset_pending(shared, channel).await;
        }
        crate::services::discord::catch_up::retry_state::discard_cleared_backlog(
            shared,
            &ProviderKind::Claude,
            channel,
            &crate::services::turn_orchestrator::ClearChannelResult {
                discarded_message_ids: discarded.into_iter().map(MessageId::new).collect(),
                ..Default::default()
            },
        );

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

    fn unconfirmed(detail: &str) -> super::super::ClearReport {
        let mut report = super::super::ClearReport::default();
        report.native_completion = Some(false);
        report.fail("native_clear", detail);
        report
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

    async fn checkpoint(audit: &mut ClearAudit<'_>, target: Option<(i64, Option<&str>)>) {
        match target {
            Some((row, locator)) => audit.checkpoint_hosted(row, locator).await,
            None => audit.checkpoint(None).await,
        }
    }

    async fn settle(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        owner: &ChannelOwner,
        existing_only: bool,
        (explicit_key, mut audit): (Option<&str>, Option<&mut ClearAudit<'_>>),
    ) -> Result<super::super::ClearReport, String> {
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
        let explicit_row =
            if let Some(key) = explicit_key.map(str::trim).filter(|key| !key.is_empty()) {
                match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
                    HostedLookup::Found(row) => Some(row.session_id()),
                    _ => return Err("native clear explicit session key unconfirmed".into()),
                }
            } else {
                None
            };
        let mailbox = shared.mailbox(channel);
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared, provider, channel,
        );
        mailbox.v2_ensure_channel(&persistence, channel).await?;
        let mut state = owner.lock().await;
        if existing_only
            && let Some(clear) = state
                .settlement()
                .clear_fence()
                .filter(|clear| clear.confirmed())
        {
            return Ok(super::super::ClearReport::from_native(clear));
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
            let lookup = crate::services::discord::recovery_engine::host_reconcile::claude_row(
                pool,
                &shared.token_hash,
                channel.get(),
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
                    let selector =
                        crate::db::dispatched_sessions::rotation_selector::capture_selector_pg(
                            pool,
                            row.session_id(),
                            provider.as_str(),
                            &shared.token_hash,
                            &channel.get().to_string(),
                            record.map(|r| r.execution_nonce.as_str()),
                        )
                        .await?
                        .ok_or("native clear selector unconfirmed")?;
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
                checkpoint(audit, target).await;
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
            checkpoint(audit, target).await;
        }
        if let Some(episode) = &fence.episode {
            let pending = owner
                .lock()
                .await
                .settlement()
                .attempt(&episode.attempt)
                .is_some_and(|a| a.phase.unresolved());
            if pending {
                let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
                    provider,
                    channel.get(),
                )?
                .ok_or("native clear captured row missing")?;
                cancel_owned(owner, &episode.attempt, &row).await?;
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
            return Ok(super::super::ClearReport::from_native(current));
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
        if !super::super::clear_report::acknowledge_native_selector(
            pool,
            &mut state,
            &shared.token_hash,
            channel.get(),
        )
        .await?
        {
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
                None
            }
        });
        drop(state);
        if let Some(result) = finished_host {
            commit_verified_clear_host(shared, channel, owner, fence.request, result).await?;
            drop(transition);
        } else if let Some(host) = fence.host {
            drop(transition);
            let request = OperatorTerminate {
                session_key: host.locator,
                execution_nonce: host.execution.execution_nonce,
            }
            .after_retire(|_| async { TerminationResult::Retired })
            .for_clear();
            let result = terminate_explicit_herdr(request, shared.clone(), pool).await;
            if result != TerminationResult::Retired {
                return Err(result.outcome().1);
            }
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
        Ok(super::super::ClearReport::from_native(progress))
    }
}

#[cfg(unix)]
pub(in crate::services::discord) use settlement::clear_ports;

#[cfg(unix)]
pub(super) use settlement::clear_command as native_clear_command;
