use super::*;
use crate::services::cluster::attachment_transfer::{
    staged, store,
    uploads::{BundleRef, Upload},
};

pub(super) fn attachment_failure(error: store::ReadError) -> IntakeBlockedReason {
    match error {
        store::ReadError::Rejected(detail) => IntakeBlockedReason::AttachmentUnavailable { detail },
        store::ReadError::Temporary(detail) => IntakeBlockedReason::AttachmentPending { detail },
        store::ReadError::Storage(error) => {
            IntakeBlockedReason::postgres("attachment storage", error)
        }
    }
}

fn dependency_refusal(reason: IntakeBlockedReason) -> IntakeAdmission {
    match reason {
        IntakeBlockedReason::Transient(reason) => IntakeAdmission::Transient(reason, Vec::new()),
        reason => IntakeAdmission::Blocked { reason },
    }
}

pub(super) async fn portable_uploads(
    deps: &IntakeDeps<'_>,
    pool: &sqlx::PgPool,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Result<(PendingUploads, Vec<BundleRef>), IntakeBlockedReason> {
    let mut prepared_uploads = Vec::new();
    if !submission.attachments.is_empty() {
        let identity = crate::services::cluster::attachment_transfer::AttachmentMessageIdentity {
            provider: submission.provider.as_str().to_string(),
            channel_id: channel_id.to_string(),
            user_msg_id: submission.request.user_msg_id.get().to_string(),
        };
        prepared_uploads = (deps.shared.runtime_ports.prepare_attachments)(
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
                    .map_err(attachment_failure)?;
                attachment_refs.push(
                    store::put_checked(pool, &bundle)
                        .await
                        .map_err(attachment_failure)?,
                );
            }
            Upload::Local(_) => {}
        }
    }
    store::validate_refs(pool, &attachment_refs, channel_id)
        .await
        .map_err(attachment_failure)?;
    Ok((prepared_uploads, attachment_refs))
}

pub(super) async fn turn_mode_uploads(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Result<PendingUploads, IntakeBlockedReason> {
    if submission.attachments.is_empty() {
        return Ok(Vec::new());
    }
    let pool = deps.shared.pg_pool.as_ref().ok_or_else(|| {
        IntakeBlockedReason::RoutingDependencyFailed {
            detail: "no Postgres for portable attachments".into(),
        }
    })?;
    portable_uploads(deps, pool, submission, channel_id)
        .await
        .map(|(uploads, _)| uploads)
}

pub(super) async fn admit_after_remote_check(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    unread: Option<intake_route::RemoteWriter>,
) -> IntakeAdmission {
    use replay_admission::{ReplayDefer, ReplayPreflight};
    let self_instance_id =
        crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let request = &submission.request;
    let channel_id = request.channel_id.get().to_string();
    if let Some(pool) = deps.shared.pg_pool.as_ref() {
        let message = request.user_msg_id.get();
        let input = replay_admission::discord_input(
            submission.provider.as_str(),
            request.channel_id.get(),
            message,
            request.source_message_ids.iter().map(|id| id.get()),
            &request.user_text,
        );
        let lookup = crate::logging::intake_stage::Span::start(message, "routed_source_pg");
        let front = submission.owner.as_ref().filter(|_| unread.is_none());
        let front = front.map(|owner| {
            let head = &owner.claim().front().1;
            let queue = &deps.shared.token_hash;
            use crate::services::session_host::surface_policy::uses_relay;
            let key =
                serde_json::json!([queue, head.queued_generation, head.created_at_wall_time_ms]);
            let relay = uses_relay(&submission.provider, request.channel_id.get());
            (key, relay)
        });
        let stored =
            routed::admit_source(pool, &input, None, front, intake_route::input_writer).await;
        lookup.finish(match &stored {
            Ok(Some(_)) => "existing",
            Ok(None) => "missing",
            Err(_) => "unreadable",
        });
        if submission.owner.is_some()
            && let Ok(Some(row)) = &stored
            && row.waiting_on_peer(&self_instance_id)
        {
            return IntakeAdmission::HeldOnPeer;
        }
        if let Some(remote) = unread {
            return writer_hold::leave_unread(remote);
        }
        match stored {
            Ok(Some(stored)) if stored.writer_waiting => {
                return IntakeAdmission::Transient(TransientIntake::WriterStarting, Vec::new());
            }
            Ok(Some(stored)) if stored.local => {
                let mut permit = LocalAdmissionPermit::for_submission(submission);
                permit.delivery = Some(stored.id);
                return IntakeAdmission::Local(permit);
            }
            Ok(Some(stored)) if stored.waiting && submission.owner.is_some() => {
                return IntakeAdmission::ReplayDeferred(ReplayDefer::UnstartedReceipt);
            }
            Ok(Some(stored)) if stored.routing_state == "admitted" => {
                return IntakeAdmission::Forwarded {
                    target_instance_id: stored.target_instance_id,
                    outbox_id: stored.id,
                };
            }
            Ok(Some(_)) => return IntakeAdmission::ConsumedToHold,
            Err(sqlx::Error::Protocol(detail)) => {
                return dependency_refusal(IntakeBlockedReason::RoutingDependencyFailed { detail });
            }
            Err(error) => {
                if crate::db::retryable_pg_read(&error) {
                    tracing::warn!(%error, "intake Postgres observation unavailable");
                    return IntakeAdmission::Transient(
                        TransientIntake::Postgres("routed source lookup"),
                        Vec::new(),
                    );
                }
                tracing::warn!(%error, "[intake_dispatch] routed source lookup failed; deferring for retry");
                return IntakeAdmission::ReplayDeferred(ReplayDefer::LookupFailed);
            }
            Ok(None) => {}
        }
        let proof = crate::logging::intake_stage::Span::start(message, "source_preflight_pg");
        let preflight = replay_admission::preflight_source(pool, &input).await;
        proof.finish(match &preflight {
            ReplayPreflight::LegacyUnprotected => "legacy",
            ReplayPreflight::ConsumeProtected => "protected",
            ReplayPreflight::Defer(_) => "deferred",
        });
        match preflight {
            ReplayPreflight::LegacyUnprotected => {}
            ReplayPreflight::ConsumeProtected => {
                return IntakeAdmission::ConsumedToHold;
            }
            ReplayPreflight::Defer(ReplayDefer::Transient(reason)) => {
                return IntakeAdmission::Transient(reason, Vec::new());
            }
            ReplayPreflight::Defer(defer) => {
                return IntakeAdmission::ReplayDeferred(defer);
            }
        }
    }
    let effective_config =
        crate::services::cluster::intake_router_hook::effective_intake_routing_config();
    let mode = effective_config.mode;
    let user_msg_id = request.user_msg_id.get().to_string();
    let authority_channel_opt_in = effective_config.owner_authority_channel_opt_in(&channel_id);
    let Some(pool) = deps.shared.pg_pool.as_ref() else {
        if let Some(hold) = writer_hold::admit(deps, submission, &channel_id).await {
            return hold;
        }
        let decision = if matches!(
            mode,
            crate::services::cluster::intake_router_hook::IntakeRoutingMode::Enforce
        ) || crate::config::runtime_config().cluster.enabled
        {
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::OwnerLookupFailed {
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

    use crate::services::cluster::intake_router_hook::{o_input, owner_record::OwnerIdentity};
    if let Err(reason) = o_input::fallback_route::check_attached(pool, &channel_id).await {
        return dependency_refusal(reason);
    }
    let policy_channel_id = match policy_channel::resolve(
        deps,
        pool,
        request.channel_id,
        request.dm_hint == Some(true),
    )
    .await
    {
        Ok(channel) => channel,
        Err(reason) => return dependency_refusal(reason),
    };
    let identity = OwnerIdentity::new(submission.provider.as_str(), &channel_id);
    let prepared = match o_input::fallback_route::prepare_input(
        pool,
        &identity,
        &policy_channel_id,
        &self_instance_id,
        mode,
    )
    .await
    {
        Err(reason) => return dependency_refusal(reason),
        Ok(prepared) => prepared,
    };
    if !prepared
        .as_ref()
        .is_some_and(|p| p.remote(&self_instance_id))
        && let Some(hold) = writer_hold::admit(deps, submission, &channel_id).await
    {
        return hold;
    }
    let (prepared_uploads, attachment_refs) =
        match portable_uploads(deps, pool, submission, &channel_id).await {
            Ok(prepared) => prepared,
            Err(reason) => return dependency_refusal(reason),
        };
    let request_owner_id = request.request_owner.get().to_string();
    let node_override = match super::super::super::actions::node_choice::channel_node_override(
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
    let handover = if matches!(submission.origin, IntakeOrigin::QueuedDrain(_)) {
        match crate::db::intake_outbox::handed_over_attempt(
            pool,
            &channel_id,
            &user_msg_id,
            submission.provider.as_str(),
            &self_instance_id,
        )
        .await
        {
            Ok(handover) => handover,
            Err(error) => {
                return dependency_refusal(IntakeBlockedReason::postgres(
                    "handover attempt lookup failed",
                    error,
                ));
            }
        }
    } else {
        None
    };
    let ctx = IntakeRouterContext {
        mode,
        leader_instance_id: &self_instance_id,
        provider: submission.provider.as_str(),
        channel_id: &channel_id,
        policy_channel_id: &policy_channel_id,
        user_msg_id: &user_msg_id,
        replay_source_message_ids: None,
        verified_human: request.prompt_origin.verified_human()
            && (request.source_message_ids.is_empty()
                || request.source_message_ids.as_slice() == [request.user_msg_id]),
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
        preserve_on_cancel: request.preserve_on_cancel,
        node_override_instance_id: node_override.as_deref(),
        has_nonportable_uploads: submission.has_nonportable_uploads
            || submission
                .preloaded_uploads
                .iter()
                .any(|upload| upload.is_local()),
        attachment_refs: &attachment_refs,
        attempt_no: handover.map_or(1, |attempt| attempt.attempt_no),
    };

    if !matches!(submission.origin, IntakeOrigin::QueuedDrain(_))
        && let Some(remote) = intake_route::remote_writer(ctx.provider, request.channel_id.get())
    {
        let mailbox =
            crate::services::chat::mailbox_snapshot(deps.shared, request.channel_id).await;
        if mailbox.queue_depth() > 0 || mailbox.v2_queue.is_some_and(|(_, held)| held) {
            return IntakeAdmission::DeferredOpenRoute {
                target_instance_id: remote.owner,
                prepared_uploads,
                retry_after: None,
            };
        }
    }
    let route_started = std::time::Instant::now();
    let message = request.user_msg_id.get();
    let placement =
        crate::logging::intake_stage::Span::since(message, "route_placement_pg", route_started);
    let staged_route = prepared.is_some();
    let decision = o_input::route_prepared(pool, &ctx, prepared).await;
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
    let stale_retry = Some(std::time::Duration::from_millis(1_100));
    let retained_fence = match &decision {
        IntakeRouterDecision::Forwarded { target_instance_id, .. }
            if submission.owner.is_some() && (staged_route || *target_instance_id == self_instance_id) =>
        {
            Some((target_instance_id.clone(), None))
        }
        IntakeRouterDecision::SkippedDuplicate { .. }
            if handover.is_some_and(|attempt| attempt.open) =>
        {
            Some((self_instance_id.clone(), None))
        }
        IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id,
            open_route_id: Some(route_id),
            open_route_status,
            open_route_age_secs: Some(age_secs),
            resolved_owner: ResolvedSessionOwner::LiveLocal,
            ..
        } if matches!(authority_channel_opt_in, OwnerAuthorityChannelOptIn::NotOptedIn)
            && *open_route_status == Some(IntakeOutboxStatus::Pending)
            && *age_secs >= effective_config.forward_pre_claim_timeout_secs =>
        {
            match crate::services::cluster::intake_router_hook::owner_record::
                retire_stale_pending_route_for_local(
                    pool,
                    submission.provider.as_str(),
                    &channel_id,
                    *route_id,
                    effective_config.forward_pre_claim_timeout_secs,
                )
                .await
            {
                Ok(true) => None,
                Ok(false) => Some((target_instance_id.clone(), stale_retry)),
                Err(error) => {
                    tracing::warn!(%error, route_id, "[intake_dispatch] stale route retirement failed; retaining fence");
                    Some((target_instance_id.clone(), stale_retry))
                }
            }
        }
        _ => None,
    };
    let mut admission = if let Some((target_instance_id, retry_after)) = retained_fence {
        IntakeAdmission::DeferredOpenRoute {
            target_instance_id,
            prepared_uploads: Vec::new(),
            retry_after,
        }
    } else {
        admission_for_decision(
            authority_channel_opt_in,
            effective_config.forward_pre_claim_timeout_secs,
            decision,
            submission,
        )
    };

    match &mut admission {
        IntakeAdmission::Local(permit) => permit.prepared_uploads = prepared_uploads,
        IntakeAdmission::DeferredOpenRoute {
            prepared_uploads: uploads,
            ..
        } => *uploads = prepared_uploads,
        IntakeAdmission::Transient(_, uploads) => *uploads = prepared_uploads,
        _ => {}
    }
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
        } => IntakeAdmission::Transient(reason, Vec::new()),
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
            open_route_status,
            open_route_age_secs,
            resolved_owner,
            ..
        } => {
            let retry_after = stale_pending_retry_after(
                authority_channel_opt_in,
                forward_pre_claim_timeout_secs,
                open_route_status,
                open_route_age_secs,
                resolved_owner,
            );
            IntakeAdmission::DeferredOpenRoute {
                target_instance_id,
                prepared_uploads: Vec::new(),
                retry_after,
            }
        }
        IntakeRouterDecision::Blocked { reason } => IntakeAdmission::Blocked { reason },
    }
}

fn stale_pending_retry_after(
    authority_channel_opt_in: OwnerAuthorityChannelOptIn,
    forward_pre_claim_timeout_secs: u64,
    open_route_status: Option<IntakeOutboxStatus>,
    open_route_age_secs: Option<u64>,
    resolved_owner: ResolvedSessionOwner,
) -> Option<std::time::Duration> {
    if resolved_owner != ResolvedSessionOwner::LiveLocal
        || open_route_status != Some(IntakeOutboxStatus::Pending)
        || authority_channel_opt_in != OwnerAuthorityChannelOptIn::NotOptedIn
    {
        return None;
    }
    let timeout = forward_pre_claim_timeout_secs.max(1);
    let remaining_secs = open_route_age_secs
        .map_or(timeout, |age| timeout.saturating_sub(age))
        .max(1);
    let remaining_ms = remaining_secs.saturating_mul(1_000).saturating_add(100);
    Some(std::time::Duration::from_millis(remaining_ms))
}
