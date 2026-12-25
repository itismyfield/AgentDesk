use crate::services::turn_cancel_queue_guard::{CancelRemovalWitness, disk_queue_lost};
use std::sync::Arc;

use axum::{Json, http::HeaderMap};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::domain::session_identity::tmux_name_from_session_key;
use crate::error::{AppError as ServiceError, AppResult as ServiceResult, ErrorCode};
use crate::services::agents::delegation::StopFence;
use crate::services::discord::health::health_port::{QueueCancelPort, TurnStopPort};
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::session_forwarding::acp_cancel::LiveMailboxCancel;
use crate::services::turn_lifecycle::{
    ForceKillRow, TurnLifecycleTarget, force_kill_turn_without_cancel_event,
    stop_turn_preserving_queue_without_cancel_event,
};
use crate::services::turn_orchestrator::fenced_execution;
use poise::serenity_prelude::ChannelId;

pub mod cancel_effects;
#[cfg(unix)]
mod http_force;

pub(super) use cancel_effects::force_purge_and_settle;
#[cfg(any(test, feature = "test-support"))]
pub use cancel_effects::force_purge_channel_mailbox;
pub(crate) use cancel_effects::schedule_post_cancel_queue_drain;
#[cfg(any(test, feature = "test-support"))]
pub use cancel_effects::set_pre_purge_hook_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use cancel_effects::set_pre_purge_probe_for_test;
pub use cancel_effects::settle_v2_drops;

/// What a queue cancel drives: the lifecycle stop, the queue effects and, on unix, the Herdr
/// terminate.
#[cfg(unix)]
pub trait CancelRegistry:
    TurnStopPort + QueueCancelPort + crate::services::turn_orchestrator::HttpTerminate
{
}
#[cfg(unix)]
impl<T> CancelRegistry for T where
    T: TurnStopPort + QueueCancelPort + crate::services::turn_orchestrator::HttpTerminate
{
}
#[cfg(not(unix))]
pub(crate) trait CancelRegistry: TurnStopPort + QueueCancelPort {}
#[cfg(not(unix))]
impl<T: TurnStopPort + QueueCancelPort> CancelRegistry for T {}

#[cfg(unix)]
pub async fn cancel_recorded_acp_mailbox(
    channel: std::num::NonZeroU64,
    turn_nonce: uuid::Uuid,
    allow_current_token: bool,
) -> LiveMailboxCancel {
    cancel_fenced_acp_mailbox(channel, turn_nonce, allow_current_token, None).await
}

#[cfg(unix)]
async fn cancel_fenced_acp_mailbox(
    channel: std::num::NonZeroU64,
    turn_nonce: uuid::Uuid,
    allow_current_token: bool,
    fenced: Option<poise::serenity_prelude::MessageId>,
) -> LiveMailboxCancel {
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;

    let channel = ChannelId::from(channel);
    let Some(mailbox) = ChannelMailboxRegistry::global_handle(channel) else {
        return match fenced {
            None => LiveMailboxCancel::NoActiveTurn,
            Some(_) => LiveMailboxCancel::Changed,
        };
    };
    let Ok(snapshot) = mailbox.try_snapshot().await else {
        return LiveMailboxCancel::Changed;
    };
    if fenced.is_some() && snapshot.active_user_message_id != fenced {
        return LiveMailboxCancel::Changed;
    }
    if !ChannelMailboxRegistry::global_handle(channel)
        .is_some_and(|current| current.same_actor(&mailbox))
    {
        return LiveMailboxCancel::Changed;
    }
    if let Some(token) = snapshot.cancel_token {
        let same_turn = |value: Option<&str>| {
            value.and_then(|value| uuid::Uuid::parse_str(value).ok()) == Some(turn_nonce)
        };
        if !allow_current_token
            || !same_turn(token.turn_nonce())
            || !same_turn(snapshot.active_turn_nonce.as_deref())
            || snapshot.active_user_message_id.is_none()
        {
            return LiveMailboxCancel::Changed;
        }
        let result = mailbox
            .cancel_active_turn_if_current_with_reason(token, "user_cancel_recorded_acp".into())
            .await;
        return if result.token.is_some() {
            LiveMailboxCancel::Cancelled
        } else {
            LiveMailboxCancel::Changed
        };
    }
    if snapshot.active_turn_nonce.is_some() || snapshot.active_user_message_id.is_some() {
        return LiveMailboxCancel::Changed;
    }
    LiveMailboxCancel::NoActiveTurn
}

#[derive(Clone)]
pub struct QueueService {
    pg_pool: Option<PgPool>,
}

#[derive(Debug)]
struct CancelTurnChannelTarget {
    agent_id: String,
    requested_provider: Option<String>,
}

impl QueueService {
    pub fn new(pg_pool: Option<PgPool>) -> Self {
        Self { pg_pool }
    }

    /// Cancels `channel_id`'s turn: `force` hard-kills it or, with terminate on, retires its Herdr
    /// execution; otherwise session and queue stay, and a live Herdr turn takes `/stop`.
    pub async fn cancel_turn<R: CancelRegistry>(
        &self,
        health_registry: Option<&Arc<R>>,
        channel_id: &str,
        force: bool,
        headers: &HeaderMap,
        forward_context: &crate::services::session_forwarding::ForwardCallerContext,
        fence: Option<&StopFence>,
    ) -> ServiceResult<Value> {
        {
            let fenced = fenced_execution();
            let unverified = fence.is_some() && fenced.is_none();
            let mut command = json!({"force": force});
            if let (Some(fence), Some(command)) = (fence, command.as_object_mut())
                && let Ok(Value::Object(fields)) = serde_json::to_value(fence)
            {
                command.extend(fields);
            } else if let Some(message) = fenced {
                command["expected_message_id"] = json!(message.get().to_string());
            }
            #[cfg(unix)]
            if let Some(answer) = crate::services::session_forwarding::acp_cancel::cancel(
                forward_context,
                headers,
                channel_id,
                &command,
                move |channel, nonce, allow| async move {
                    if unverified {
                        return LiveMailboxCancel::Changed;
                    }
                    cancel_fenced_acp_mailbox(channel, nonce, allow, fenced).await
                },
            )
            .await?
            {
                return Ok(answer);
            }
            if let Some(response) =
                crate::services::session_forwarding::forward_remote_cancel_if_needed(
                    forward_context,
                    headers,
                    channel_id,
                    &command,
                )
                .await?
            {
                return Ok(response);
            }
            let conflict = |reason: &str| {
                ServiceError::conflict(reason).with_context("channel_id", channel_id)
            };
            if unverified {
                return Err(conflict("delegation_execution_unconfirmed"));
            }

            let pool = self.pg_pool.as_ref().ok_or_else(|| {
                ServiceError::internal("postgres pool unavailable for cancel_turn session lookup")
                    .with_code(ErrorCode::Database)
                    .with_operation("cancel_turn.query_active_session.no_pool")
                    .with_context("channel_id", channel_id)
            })?;
            #[cfg(unix)]
            let (session_info, selected) = http_force::select(pool, channel_id).await?;
            #[cfg(unix)]
            let (needs_judged_holder, hosted) = match &selected {
                Some(row) => (row.needs_judged_holder(), row.hosted().cloned()),
                None => (session_info.is_some(), None),
            };
            #[cfg(not(unix))]
            let (needs_judged_holder, hosted) = (false, None::<Value>);
            #[cfg(not(unix))]
            let session_info =
                crate::services::session_forwarding::load_cancel_turn_session(pool, channel_id)
                    .await?;

            let owner = session_info
                .as_ref()
                .and_then(|session| session.owner_instance_id.as_deref());
            if let Err((_, Json(body))) =
                crate::services::session_forwarding::enforce_receiver_fence(
                    headers,
                    owner,
                    forward_context.cluster_instance_id.as_deref(),
                )
            {
                return Err(
                    conflict("forwarded cancel owner changed before local mutation")
                        .with_context("forward_fence", body),
                );
            }

            let channel_target = self.resolve_cancel_turn_channel_target(channel_id).await?;

            let (session_key, provider_name, agent_id, requested_provider, match_rank) =
                if let Some(session_info) = session_info {
                    (
                        Some(session_info.session_key),
                        session_info.provider_name,
                        session_info.agent_id,
                        session_info.requested_provider,
                        Some(session_info.match_rank),
                    )
                } else if let Some(channel_target) = channel_target {
                    (
                        None,
                        channel_target.requested_provider.clone(),
                        Some(channel_target.agent_id),
                        channel_target.requested_provider,
                        None,
                    )
                } else {
                    return Err(
                        ServiceError::not_found("no active turn found for this channel")
                            .with_context("channel_id", channel_id)
                            .with_context(
                                "expected_owner_instance_id",
                                crate::services::session_forwarding::forwarded_session_owner(
                                    headers,
                                ),
                            )
                            .with_context(
                                "receiver_instance_id",
                                forward_context.cluster_instance_id.as_deref(),
                            ),
                    );
                };

            let provider_kind = provider_name.as_deref().and_then(ProviderKind::from_str);
            let parsed_channel_id = channel_id.parse::<u64>().ok().map(ChannelId::new);
            if (session_key.is_none() || fenced.is_some())
                && (provider_kind.is_none()
                    || parsed_channel_id.is_none()
                    || health_registry.is_none())
            {
                return Err(
                    ServiceError::not_found("no active turn found for this channel")
                        .with_context("channel_id", channel_id)
                        .with_context(
                            "owner_instance_id",
                            forward_context.cluster_instance_id.as_deref(),
                        ),
                );
            }

            crate::services::session_forwarding::revalidate_local_cancel_owner(
                forward_context,
                channel_id,
                session_key.as_deref(),
            )
            .await?;

            let tmux_name = session_key
                .as_deref()
                .map(|session_key| {
                    tmux_name_from_session_key(session_key)
                        .unwrap_or_else(|| session_key.to_string())
                })
                .unwrap_or_default();
            let target = TurnLifecycleTarget {
                provider: provider_kind,
                channel_id: parsed_channel_id,
                tmux_name: tmux_name.clone(),
            };
            #[cfg(unix)]
            if force {
                let forced = http_force::herdr_force(health_registry, pool, channel_id, selected);
                if let Some(answer) = forced.await {
                    return answer;
                }
            }
            let herdr =
                herdr_live_turn_stop(force, health_registry, &target, session_key.as_deref());
            if let Some(stopped) = herdr.await {
                return Ok(stopped);
            }
            if !force && needs_judged_holder {
                return Err(conflict("no matching Herdr holder turn")
                    .with_context("session_key", session_key.as_deref()));
            }
            // Capture identifies discarded sources for durable reporting; it does not restore them.
            let queue_capture =
                crate::services::turn_cancel_queue_guard::capture_queue_before_cancel(&target)
                    .await;
            let lifecycle = if force {
                let row = self.pg_pool.as_ref().zip(session_key.as_deref());
                let row = row.map(|(pool, session_key)| ForceKillRow {
                    pool,
                    session_key,
                    stored_provider: provider_name.as_deref(),
                });
                force_kill_turn_without_cancel_event(
                    health_registry.map(Arc::as_ref),
                    &target,
                    row,
                    "queue-api cancel_turn (force)",
                    "queue_api_cancel_turn",
                )
                .await
            } else {
                stop_turn_preserving_queue_without_cancel_event(
                    health_registry.map(Arc::as_ref),
                    &target,
                    "queue-api cancel_turn (preserve)",
                )
                .await
            };
            // A refused kill changed nothing: no cancel event, dispatch or session update follows.
            if lifecycle.host_guard_kept() {
                return Err(ServiceError::conflict(lifecycle.refusal_reason())
                    .with_context("channel_id", channel_id)
                    .with_context("session_key", session_key.as_deref()));
            }
            let finalizer = crate::services::turn_cancel_finalizer::finalize_turn_cancel(
            crate::services::turn_cancel_finalizer::FinalizeTurnCancelRequest::from_lifecycle_result(
                crate::services::turn_cancel_finalizer::TurnCancelCorrelation {
                    provider: target.provider.clone(),
                    channel_id: target.channel_id,
                    session_key: session_key.clone(),
                    turn_id: None,
                },
                if force {
                    "queue-api cancel_turn (force)"
                } else {
                    "queue-api cancel_turn (preserve)"
                },
                crate::services::turn_lifecycle::cleanup_policy_observability_surface(if force {
                    crate::domain::tmux_cleanup::TmuxCleanupPolicy::CleanupSession {
                        termination_reason_code: Some("queue_api_cancel_turn"),
                    }
                } else {
                    crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSessionForQueue
                }),
                &lifecycle,
            ),
        );

            if let Some(session_key) = session_key.as_deref() {
                if let Some(pool) = self.pg_pool.as_ref()
                    && let Err(error) = sqlx::query(
                        "UPDATE sessions
                     SET status = 'disconnected',
                         claude_session_id = NULL
                     WHERE session_key = $1
                       AND hosted_execution IS NOT DISTINCT FROM $2
                       AND COALESCE(hosted_execution->>'state', 'retired') = 'retired'",
                    )
                    .bind(session_key)
                    .bind(hosted)
                    .execute(pool)
                    .await
                {
                    tracing::warn!(
                        session_key,
                        "failed to mark postgres session disconnected during cancel_turn: {error}"
                    );
                }
            }

            let exact_channel_match = match_rank.is_none_or(|rank| rank <= 2);

            let reported_tmux_session = lifecycle
                .tmux_session_observed
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| tmux_name.clone());
            let queue_purge = if force {
                let (key, pool) = (session_key.as_deref(), self.pg_pool.as_ref());
                force_purge_and_settle(health_registry, &target, key, pool).await
            } else {
                None
            };
            let drain_depth = if !force {
                schedule_post_cancel_queue_drain(health_registry, &target, "queue_api_cancel_turn")
                    .await
            } else {
                None
            };
            let loss = crate::services::turn_cancel_queue_guard::record_queue_loss_after_cancel(
                &target,
                &queue_capture,
                self.pg_pool.as_ref(),
                if force {
                    CancelRemovalWitness::Purge(queue_purge.clone())
                } else {
                    CancelRemovalWitness::Preserve {
                        disk_lost: disk_queue_lost(
                            lifecycle.queue_disk_present_before,
                            lifecycle.queue_disk_present_after,
                        ),
                    }
                },
                if force {
                    "queue_api_cancel_turn_force"
                } else {
                    "queue_api_cancel_turn"
                },
            )
            .await;
            // Publish only measurements after the final queue mutation attempt.
            let queued_remaining = if force {
                loss.queue_depth_after
                    .or(queue_purge.as_ref().and_then(|c| c.queue_len_after))
            } else {
                drain_depth.or(loss.queue_depth_after)
            };
            let queue_purged_count = queue_purge.as_ref().map(|c| c.drained);
            let queue_purge_refused_reason = queue_purge.and_then(|c| c.refused_reason);

            tracing::info!(
                "[queue-api] Cancelled turn: channel={}, session={:?}, tmux={}, killed={}, lifecycle={}, agent={:?}, requested_provider={:?}, exact_match={}, queue_preserved={:?}, queued_before={:?}, queued_after={:?}, queue_disk_before={:?}, queue_disk_after={:?}, queue_purged={:?}, mailbox_foreground_free={:?}, queue_dropped_message_ids={:?}",
                channel_id,
                session_key,
                reported_tmux_session,
                lifecycle.tmux_killed,
                lifecycle.lifecycle_path,
                agent_id,
                requested_provider,
                exact_channel_match,
                lifecycle.queue_preserved,
                lifecycle.queue_depth_before,
                lifecycle.queue_depth_after,
                lifecycle.queue_disk_present_before,
                lifecycle.queue_disk_present_after,
                queue_purged_count,
                lifecycle.mailbox_foreground_free,
                lifecycle.queue_dropped_message_ids,
            );

            Ok(json!({
                "ok": true,
                "channel_id": channel_id,
                "agent_id": agent_id,
                "requested_provider": requested_provider,
                "exact_channel_match": exact_channel_match,
                "session_key": session_key,
                "tmux_session": reported_tmux_session,
                "tmux_killed": lifecycle.tmux_killed,
                "lifecycle_path": lifecycle.lifecycle_path,
                "queued_remaining": queued_remaining,
                "queued_before": lifecycle.queue_depth_before,
                "queue_purged": queue_purged_count,
                // Why the owner kept a forced purge's queue; `queued_remaining` counts what it kept.
                "queue_purge_refused_reason": queue_purge_refused_reason,
                "queue_preserved": lifecycle.queue_preserved,
                "queue_disk_present_before": lifecycle.queue_disk_present_before,
                "queue_disk_present_after": lifecycle.queue_disk_present_after,
                "inflight_cleared": lifecycle.inflight_cleared,
                // #5176: the honest cancel-success field. `turn_status: cancelled`
                // only stamps the turn record; this says whether the channel mailbox
                // actually let go of its foreground slot. `false` means the channel
                // is still blocked no matter what `turn_status` says.
                "mailbox_foreground_free": lifecycle.mailbox_foreground_free,
                // #5176: which user instructions the cancel destroyed, by primary
                // Discord message id. Empty is the contract; non-empty is a bug
                // report the operator can act on.
                "queue_dropped_message_ids": lifecycle.queue_dropped_message_ids,
                // True proves no removal; recorded removals remain unknown, and any unrecorded loss is false.
                "queue_dead_lettered_message_ids": loss.dead_lettered_message_ids,
                "queue_unpreserved_message_ids": loss.unpreserved_message_ids,
                "queue_loss_recorded": loss.loss_recorded(),
                "turn_status": finalizer.status,
                "turn_completed_at": finalizer.completed_at.to_rfc3339(),
            }))
        }
    }

    async fn resolve_cancel_turn_channel_target(
        &self,
        channel_id: &str,
    ) -> ServiceResult<Option<CancelTurnChannelTarget>> {
        let Some(pool) = self.pg_pool.as_ref() else {
            return Err(ServiceError::internal(
                "postgres pool unavailable for cancel_turn channel target",
            )
            .with_code(ErrorCode::Database)
            .with_operation("cancel_turn.query_channel_target.no_pool")
            .with_context("channel_id", channel_id));
        };
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT id,
                    CASE
                      WHEN discord_channel_cc = $1 OR discord_channel_id = $1 THEN 'claude'
                      WHEN discord_channel_cdx = $1 OR discord_channel_alt = $1 THEN 'codex'
                      ELSE NULL
                    END AS requested_provider
             FROM agents
             WHERE discord_channel_id = $1
                OR discord_channel_alt = $1
                OR discord_channel_cc = $1
                OR discord_channel_cdx = $1
             LIMIT 1",
        )
        .bind(channel_id)
        .fetch_optional(pool)
        .await
        .map(|row| {
            row.map(|(agent_id, requested_provider)| CancelTurnChannelTarget {
                agent_id,
                requested_provider,
            })
        })
        .map_err(|error| {
            ServiceError::internal(format!("load postgres cancel channel target: {error}"))
                .with_code(ErrorCode::Database)
                .with_operation("cancel_turn.query_channel_target_pg")
                .with_context("channel_id", channel_id)
        })
    }
}

async fn herdr_live_turn_stop<R: QueueCancelPort>(
    force: bool,
    health_registry: Option<&Arc<R>>,
    target: &TurnLifecycleTarget,
    session_key: Option<&str>,
) -> Option<Value> {
    if force {
        return None;
    }
    let (registry, provider) = (health_registry?, target.provider.as_ref()?);
    let channel = target.channel_id?.get();
    let mut answer = registry.run_herdr_cancel(provider, channel).await?;
    let stopping = matches!(
        answer["intent"].as_str(),
        Some("recorded" | "already_recorded")
    );
    tracing::info!(
        channel_id = channel,
        provider = provider.as_str(),
        %answer,
        "[queue-api] cancel took the Herdr holder stop"
    );
    let fields = json!({
        "ok": stopping,
        "channel_id": channel.to_string(),
        "session_key": session_key,
        "turn_status": if stopping { "stopping" } else { "refused" },
        "turn_completed_at": null,
        "inflight_cleared": false,
        "mailbox_foreground_free": stopping.then_some(false),
        "queued_remaining": null,
    });
    if let (Some(answer), Value::Object(fields)) = (answer.as_object_mut(), fields) {
        answer.extend(fields);
    }
    Some(answer)
}
