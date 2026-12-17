use super::*;
use crate::services::cluster::attachment_transfer::{staged, store, uploads::Upload};
use crate::services::cluster::intake_router_hook::owner_record;

fn attachment_failure(error: store::ReadError) -> IntakeBlockedReason {
    match error {
        store::ReadError::Rejected(detail) => IntakeBlockedReason::AttachmentUnavailable { detail },
        store::ReadError::Storage(error) => {
            IntakeBlockedReason::postgres("attachment storage", error)
        }
    }
}

fn dependency_refusal(reason: IntakeBlockedReason) -> IntakeAdmission {
    match reason {
        IntakeBlockedReason::Transient(reason) => IntakeAdmission::Transient(reason),
        reason => IntakeAdmission::Blocked { reason },
    }
}

/// Makes the Discord attachments portable and validates every bundle the input would carry.
pub(super) async fn portable_uploads(
    pool: &sqlx::PgPool,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Result<
    (
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
        Vec<crate::services::cluster::attachment_transfer::uploads::BundleRef>,
    ),
    IntakeBlockedReason,
> {
    let mut prepared_uploads = Vec::new();
    if !submission.attachments.is_empty() {
        let identity = crate::services::cluster::attachment_transfer::AttachmentMessageIdentity {
            provider: submission.provider.as_str().to_string(),
            channel_id: channel_id.to_string(),
            user_msg_id: submission.request.user_msg_id.get().to_string(),
        };
        prepared_uploads = message_handler::prepare_portable_attachments(
            Some(pool),
            identity,
            &submission.attachments,
        )
        .await
        .map_err(attachment_failure)?;
    }
    let mut attachment_refs = Vec::new();
    for upload in prepared_uploads.iter().chain(&submission.preloaded_uploads) {
        match upload {
            Upload::Bundle(reference) => attachment_refs.push(reference.clone()),
            Upload::Staged(reference) => {
                let bundle = staged::load(reference.clone())
                    .await
                    .map_err(|detail| IntakeBlockedReason::AttachmentUnavailable { detail })?;
                attachment_refs.push(
                    store::put_checked(pool, &bundle)
                        .await
                        .map_err(attachment_failure)?,
                );
            }
            Upload::Local(_) => {}
        }
    }
    store::validate_refs(
        pool,
        &attachment_refs,
        submission.provider.as_str(),
        channel_id,
    )
    .await
    .map_err(attachment_failure)?;
    Ok((prepared_uploads, attachment_refs))
}

/// The attachments a turn-mode wait queues; without Postgres they cannot be made portable.
pub(in crate::services::discord::router) async fn turn_mode_uploads(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Result<crate::services::cluster::attachment_transfer::uploads::PendingUploads, String> {
    if submission.attachments.is_empty() {
        return Ok(Vec::new());
    }
    let pool = deps
        .shared
        .pg_pool
        .as_ref()
        .ok_or("no Postgres for portable attachments")?;
    let prepared = portable_uploads(pool, submission, channel_id).await;
    prepared
        .map(|(uploads, _)| uploads)
        .map_err(|reason| format!("{reason:?}"))
}

pub(super) async fn admit_after_remote_check(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
) -> IntakeAdmission {
    let channel_id = submission.request.channel_id.get().to_string();
    if let Some(pool) = deps.shared.pg_pool.as_ref() {
        let request = &submission.request;
        let input = replay_admission::discord_input(
            submission.provider.as_str(),
            request.channel_id.get(),
            request.user_msg_id.get(),
            request.source_message_ids.iter().map(|id| id.get()),
            &request.user_text,
        );
        let lookup = crate::logging::intake_stage::Span::start(
            request.user_msg_id.get(),
            "routed_source_pg",
        );
        let stored = routed::lookup_source(pool, &input).await;
        lookup.finish(match &stored {
            Ok(Some(_)) => "existing",
            Ok(None) => "missing",
            Err(_) => "unreadable",
        });
        match stored {
            Ok(Some(stored)) if stored.routing_state == "admitted" => {
                return IntakeAdmission::Forwarded {
                    target_instance_id: stored.target_instance_id,
                    outbox_id: stored.id,
                };
            }
            Ok(Some(_)) => return IntakeAdmission::ConsumedToHold,
            // A changed source body is permanent; an unreadable lookup is the replay retry case below.
            Err(sqlx::Error::Protocol(detail)) => {
                return IntakeAdmission::Blocked {
                    reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
                };
            }
            Err(error) => {
                tracing::warn!(%error, "intake Postgres observation unavailable");
                return IntakeAdmission::Transient(TransientIntake::Postgres(
                    "routed source lookup",
                ));
            }
            Ok(None) => {}
        }
        // Consume every absorbed source before routing or attachment effects; mixed items stay intact.
        let proof = crate::logging::intake_stage::Span::start(
            request.user_msg_id.get(),
            "source_preflight_pg",
        );
        let preflight = replay_admission::preflight_source(pool, &input).await;
        proof.finish(match &preflight {
            replay_admission::ReplayPreflight::LegacyUnprotected => "legacy",
            replay_admission::ReplayPreflight::ConsumeProtected(_) => "protected",
            replay_admission::ReplayPreflight::Defer(_) => "deferred",
        });
        match preflight {
            replay_admission::ReplayPreflight::LegacyUnprotected => {}
            replay_admission::ReplayPreflight::ConsumeProtected(_) => {
                return IntakeAdmission::ConsumedToHold;
            }
            replay_admission::ReplayPreflight::Defer(replay_admission::ReplayDefer::Transient(
                reason,
            )) => {
                return IntakeAdmission::Transient(reason);
            }
            replay_admission::ReplayPreflight::Defer(
                replay_admission::ReplayDefer::LookupFailed,
            ) => {
                return IntakeAdmission::Transient(TransientIntake::Postgres(
                    "replay receipt lookup",
                ));
            }
            replay_admission::ReplayPreflight::Defer(defer) => {
                return IntakeAdmission::ReplayDeferred(defer);
            }
        }
    }
    if let Some(hold) = writer_hold::admit(deps, submission, &channel_id).await {
        return hold;
    }
    let effective_config =
        crate::services::cluster::intake_router_hook::effective_intake_routing_config();
    let mode = effective_config.mode;
    let user_msg_id = submission.request.user_msg_id.get().to_string();
    let authority_channel_opt_in = effective_config.owner_authority_channel_opt_in(&channel_id);
    let Some(pool) = deps.shared.pg_pool.as_ref() else {
        let decision = if matches!(
            mode,
            crate::services::cluster::intake_router_hook::IntakeRoutingMode::Enforce
        ) || crate::config::runtime_config().cluster.enabled
        {
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::RoutingDependencyFailed {
                    detail: "Postgres pool unavailable for owner lookup".to_string(),
                },
            }
        } else {
            IntakeRouterDecision::RanLocal {
                reason: if matches!(
                    mode,
                    crate::services::cluster::intake_router_hook::IntakeRoutingMode::Disabled
                ) {
                    crate::services::cluster::intake_router_hook::RanLocalReason::HookDisabled
                } else {
                    crate::services::cluster::intake_router_hook::RanLocalReason::DbErrorFellBackToLocal {
                        detail: "Postgres pool unavailable for owner-aware planning".to_string(),
                    }
                },
            }
        };
        crate::services::cluster::intake_routing_telemetry::record_decision(
            mode,
            &channel_id,
            &user_msg_id,
            authority_channel_opt_in,
            &decision,
        );
        return match decision {
            IntakeRouterDecision::Blocked { reason } => IntakeAdmission::Blocked { reason },
            IntakeRouterDecision::RanLocal { .. } => {
                IntakeAdmission::Local(LocalAdmissionPermit::for_submission(submission))
            }
            _ => unreachable!("dependency-free admission creates only blocked or local decisions"),
        };
    };

    let policy_channel_id = match policy_channel::resolve(
        deps,
        pool,
        submission.request.channel_id,
        submission.request.dm_hint == Some(true),
    )
    .await
    {
        Ok(channel) => channel,
        Err(reason) => return dependency_refusal(reason),
    };
    let (prepared_uploads, attachment_refs) =
        match portable_uploads(pool, submission, &channel_id).await {
            Ok(prepared) => prepared,
            Err(reason) => return dependency_refusal(reason),
        };
    let request = &submission.request;
    let self_instance_id =
        crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let request_owner_id = request.request_owner.get().to_string();
    let node_override = match super::super::super::commands::channel_node_override(
        pool,
        &deps.shared.provider,
        request.channel_id,
    )
    .await
    {
        Ok(home) => home,
        Err(error) => {
            return dependency_refusal(IntakeBlockedReason::postgres(
                "shared home read failed",
                error,
            ));
        }
    };
    let turn_kind = match request.turn_kind {
        super::super::TurnKind::Foreground => "foreground",
        super::super::TurnKind::BackgroundTrigger => "background_trigger",
    };
    let routed_reply_context = RetryPromptContext::for_routing(
        request.reply_context.clone(),
        matches!(submission.origin, IntakeOrigin::QueuedDrain(_)),
    );
    let ctx = IntakeRouterContext {
        mode,
        leader_instance_id: &self_instance_id,
        provider: submission.provider.as_str(),
        channel_id: &channel_id,
        policy_channel_id: &policy_channel_id,
        user_msg_id: &user_msg_id,
        replay_source_message_ids: None,
        request_owner_id: &request_owner_id,
        request_owner_name: Some(&request.request_owner_name),
        user_text: &request.user_text,
        reply_context: routed_reply_context.as_deref(),
        has_reply_boundary: request.has_reply_boundary,
        dm_hint: request.dm_hint,
        turn_kind,
        merge_consecutive: request.merge_consecutive,
        reply_to_user_message: request.reply_to_user_message,
        defer_watcher_resume: request.defer_watcher_resume,
        wait_for_completion: request.wait_for_completion,
        preserve_on_cancel: submission.preserve_on_cancel,
        node_override_instance_id: node_override.as_deref(),
        has_nonportable_uploads: submission.has_nonportable_uploads
            || submission
                .preloaded_uploads
                .iter()
                .any(|upload| upload.is_local()),
        attachment_refs: &attachment_refs,
    };

    let route_started = std::time::Instant::now();
    let message = request.user_msg_id.get();
    let placement =
        crate::logging::intake_stage::Span::since(message, "route_placement_pg", route_started);
    let mut decision = try_route_intake(pool, &ctx).await;
    if matches!(&decision, IntakeRouterDecision::Forwarded { .. }) {
        crate::logging::intake_stage::Span::since(message, "forward_wait", route_started)
            .finish("durable_outbox");
    }
    placement.finish(match &decision {
        IntakeRouterDecision::RanLocal { .. } => "local",
        IntakeRouterDecision::Forwarded { .. } => "forwarded",
        IntakeRouterDecision::DeferredOpenRoute { .. } => "open_route",
        IntakeRouterDecision::Blocked { .. } => "blocked",
        _ => "not_forwarded",
    });
    crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Route);
    crate::services::cluster::intake_routing_telemetry::record_decision(
        mode,
        &channel_id,
        &user_msg_id,
        authority_channel_opt_in,
        &decision,
    );
    let timeout = effective_config.forward_pre_claim_timeout_secs;
    if let IntakeRouterDecision::DeferredOpenRoute {
        open_route_id: Some(id),
        open_route_status: Some(IntakeOutboxStatus::Pending),
        open_route_age_secs: age,
        resolved_owner: ResolvedSessionOwner::LiveLocal,
        ..
    } = &mut decision
        && matches!(
            authority_channel_opt_in,
            OwnerAuthorityChannelOptIn::NotOptedIn
        )
        && age.is_some_and(|secs| secs >= timeout)
    {
        match owner_record::retire_stale_pending_route_for_local(
            pool,
            submission.provider.as_str(),
            &channel_id,
            *id,
            timeout,
        )
        .await
        {
            Ok(true) => {}
            Ok(false) => *age = None,
            Err(error) => {
                tracing::warn!(%error, route_id=*id, "stale route retirement failed; retaining fence");
                return IntakeAdmission::Transient(TransientIntake::Postgres(
                    "pending route retirement",
                ));
            }
        }
    }
    let mut admission =
        admission_for_decision(authority_channel_opt_in, timeout, decision, submission);

    match &mut admission {
        IntakeAdmission::Local(permit) => permit.prepared_uploads = prepared_uploads,
        IntakeAdmission::DeferredOpenRoute {
            prepared_uploads: uploads,
            ..
        } => *uploads = prepared_uploads,
        _ => {}
    }
    log_nonlocal_admission(&admission, &channel_id, &user_msg_id);
    admission
}

pub(super) fn admission_for_decision(
    authority_channel_opt_in: OwnerAuthorityChannelOptIn,
    forward_pre_claim_timeout_secs: u64,
    decision: IntakeRouterDecision,
    submission: &IntakeSubmission,
) -> IntakeAdmission {
    match decision {
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::Transient(reason),
        }
        | IntakeRouterDecision::Observed {
            outcome:
                crate::services::cluster::intake_router_hook::ObservedIntakeOutcome::WouldBlock {
                    reason: IntakeBlockedReason::Transient(reason),
                },
        } => IntakeAdmission::Transient(reason),
        IntakeRouterDecision::RanLocal { .. } | IntakeRouterDecision::Observed { .. } => {
            IntakeAdmission::Local(LocalAdmissionPermit::for_submission(submission))
        }
        IntakeRouterDecision::Forwarded {
            target_instance_id,
            outbox_id,
            ..
        } => IntakeAdmission::Forwarded {
            target_instance_id,
            outbox_id,
        },
        IntakeRouterDecision::SkippedDuplicate { .. } => IntakeAdmission::SkippedDuplicate,
        // A pending row has not crossed the worker claim boundary; claimed,
        // accepted, and spawned rows may already be executing and remain
        // fenced. Local recovery retires only a stale pending row before
        // execution begins. The retirement CAS relies on the pending status
        // predicate and PostgreSQL row lock, not advisory-lock coverage.
        IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id,
            open_route_status,
            open_route_age_secs,
            resolved_owner: ResolvedSessionOwner::LiveLocal,
            ..
        } if open_route_status == Some(IntakeOutboxStatus::Pending)
            && open_route_age_secs.is_some_and(|age| age >= forward_pre_claim_timeout_secs)
            && matches!(
                authority_channel_opt_in,
                OwnerAuthorityChannelOptIn::NotOptedIn
            ) =>
        {
            tracing::warn!(
                %target_instance_id,
                ?open_route_status,
                authority_channel_opt_in = authority_channel_opt_in.as_str(),
                "[intake_dispatch] admitted local live owner despite pending open route; stale-route recovery exception"
            );
            IntakeAdmission::Local(LocalAdmissionPermit::for_submission(submission))
        }
        IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id,
            resolved_owner,
            ..
        } => IntakeAdmission::DeferredOpenRoute {
            target_instance_id,
            stale_after: (resolved_owner == ResolvedSessionOwner::LiveLocal
                && matches!(
                    authority_channel_opt_in,
                    OwnerAuthorityChannelOptIn::NotOptedIn
                ))
            .then_some(forward_pre_claim_timeout_secs.max(1)),
            prepared_uploads: Vec::new(),
        },
        IntakeRouterDecision::Blocked { reason } => IntakeAdmission::Blocked { reason },
    }
}

pub(super) async fn watch_route(
    deps: &IntakeDeps<'_>,
    provider: ProviderKind,
    channel: serenity::ChannelId,
    stale_after: Option<u64>,
) {
    use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    use crate::services::discord::{pg_wakeup, schedule_deferred_idle_queue_kickoff_immediate};
    use std::sync::Arc;
    let Some(pool) = deps.shared.pg_pool.clone() else {
        return;
    };
    let key = channel.to_string();
    let Some(mut wake) = pg_wakeup::subscribe_route(&pool, &key, Arc::as_ptr(deps.shared) as usize)
    else {
        return;
    };
    let shared = Arc::downgrade(deps.shared);
    async fn read(
        pool: &sqlx::PgPool,
        key: &str,
        stale: Option<u64>,
    ) -> sqlx::Result<Option<Option<i64>>> {
        let check = format!(
            "SELECT CASE WHEN status='pending' THEN
            CEIL(EXTRACT(EPOCH FROM (created_at - now())) * 1000)::BIGINT + $2::BIGINT * 1000 END
         FROM intake_outbox WHERE channel_id=$1 AND status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})"
        );
        sqlx::query_scalar(sqlx::AssertSqlSafe(check))
            .bind(key)
            .bind(stale.map(|s| s as i64))
            .fetch_optional(pool)
            .await
    }
    let mut pending = read(&pool, &key, stale_after).await;
    crate::utils::observed_task::spawn_observed("intake_route_release", async move {
        loop {
            let wait = match pending {
                Ok(Some(Some(ms))) if ms <= 0 => break,
                Ok(Some(ms)) => ms,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error, "route unavailable; recheck admission");
                    break;
                }
            };
            tokio::select! {
                _ = pool.close_event() => return,
                _ = async {
                    if let Some(ms) = wait {
                        let deadline = std::time::Duration::from_millis(ms as u64);
                        let _ = tokio::time::timeout(deadline, wake.changed()).await;
                    } else {
                        wake.changed().await;
                    }
                } => (),
            }
            pending = read(&pool, &key, stale_after).await;
        }
        drop(wake);
        if let Some(shared) = shared.upgrade().filter(|_| !pool.is_closed()) {
            schedule_deferred_idle_queue_kickoff_immediate(
                shared,
                provider,
                channel,
                "intake_route_release",
            );
        }
    });
}
