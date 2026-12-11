use poise::serenity_prelude as serenity;

use super::{
    IntakeAdmission, IntakeOrigin, IntakeSubmission, LocalAdmissionPermit, admit_text_intake,
    finish_admitted_local,
};
use crate::services::discord::Intervention;
use crate::services::discord::decision_drain::queued as decision_queue;
use crate::services::imsg_reply::agy_input::{self, ClaimedInput};
use crate::services::provider::ProviderKind;

mod race_loss;
pub(in crate::services::discord::router) use race_loss::hand_back_race_lost;

#[allow(clippy::large_enum_variant)]
pub(crate) enum QueuedAdmissionDisposition {
    Admitted(AdmittedQueuedIntake),
    Deferred,
    RejectedNonPortableAttachment,
    RejectedWriterStartup,
    RejectedRestore,
    /// Every source already started under a held request; that request keeps the original.
    ConsumedToHold,
    /// A Decision original whose event is closed or never approved it: dropped unrun.
    ClosedDecision,
}

pub(crate) struct AdmittedQueuedIntake {
    submission: IntakeSubmission,
    local_permit: Option<LocalAdmissionPermit>,
    restore_owner: Option<QueuedRestoreOwner>,
    agy_input: Option<ClaimedInput>,
    /// The Decision event this start is journaled under, when the original is one.
    decision: Option<uuid::Uuid>,
}
struct QueuedRestoreOwner {
    original: Intervention,
    provider: ProviderKind,
    channel_id: serenity::ChannelId,
    dispatch_lease: std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>,
}
impl QueuedRestoreOwner {
    async fn restore(
        self,
        deps: &super::super::message_handler::IntakeDeps<'_>,
    ) -> super::super::IntakeExecution {
        loop {
            let restored = super::super::super::mailbox_restore_dequeued_head(
                deps.shared,
                &self.provider,
                self.channel_id,
                self.original.clone(),
                self.dispatch_lease.clone(),
            )
            .await;
            if restored.refusal_reason
                == Some(crate::services::turn_orchestrator::EnqueueRefusalReason::SupersededByClear)
            {
                return super::super::IntakeExecution::ConsumedProtected;
            }
            if restored.enqueued && restored.persistence_error.is_none() {
                break;
            }
            tracing::error!(provider = self.provider.as_str(), channel_id = self.channel_id.get(),
                refusal_reason = ?restored.refusal_reason, persistence_error = ?restored.persistence_error,
                "queued busy owner retains payload until authorized durable restore succeeds");
            tokio::time::sleep(super::super::super::queue_io::DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY)
                .await;
        }
        super::super::super::arm_slow_idle_queue_backstop_if_queue_nonempty(
            deps.shared,
            &self.provider,
            self.channel_id,
            "queued transition busy restored",
        )
        .await;
        super::super::IntakeExecution::Deferred
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn admit_queued_intake(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    provider: ProviderKind,
    channel_id: serenity::ChannelId,
    intervention: &Intervention,
    request_owner: serenity::UserId,
    request_owner_name: String,
    defer_watcher_resume: bool,
    wait_for_completion: bool,
    backstop_reason: &'static str,
    dispatch_lease: Option<std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>>,
) -> QueuedAdmissionDisposition {
    let owner = (request_owner, request_owner_name);
    let flags = (defer_watcher_resume, wait_for_completion);
    super::boot_custody::watch_queued_notices(deps, &provider, channel_id, intervention);
    // A Decision original runs once, as PG approved it and while its event is open; the journal
    // is taken here, before any node can start it, and every return to the queue gives it back.
    let pool = deps.shared.pg_pool.as_ref();
    let decision = decision_queue::begin(pool, channel_id.get(), intervention).await;
    if decision == decision_queue::Dequeued::Closed {
        let abandon = super::super::super::mailbox_abandon_pending_dispatch;
        let _ = abandon(deps.shared, &provider, channel_id, intervention.message_id).await;
        return QueuedAdmissionDisposition::ClosedDecision;
    }
    let journaled = match decision {
        decision_queue::Dequeued::Journaled(event) => Some(event),
        _ => None,
    };
    let submission = queued_submission(provider, channel_id, intervention, owner, flags);
    let agy = match decision {
        decision_queue::Dequeued::Unread => Err("decision event unread".to_string()),
        _ => queued_agy_input(deps, &submission, intervention).await,
    };
    let admission = match &agy {
        Ok(_) => admit_text_intake(deps, &submission).await,
        Err(reason) => {
            tracing::warn!(channel_id = channel_id.get(), user_msg_id = intervention.message_id.get(), %reason,
                "queued input custody held");
            IntakeAdmission::ReplayDeferred(
                super::replay_admission::ReplayDefer::UnknownDisposition,
            )
        }
    };
    if matches!(
        &admission,
        IntakeAdmission::WriterBlocked {
            reason: super::IntakeBlockedReason::RoutingDependencyFailed { .. }
        }
    ) && crate::services::tui_input::input_key::is_discord_key(intervention.message_id.get())
        && super::intake_route::startup_failed(submission.provider.as_str(), channel_id.get())
    {
        let provider = &submission.provider;
        let input = intervention.message_id;
        match super::notice::notify_failed_writer_custody(
            deps.http,
            provider.as_str(),
            channel_id,
            input,
        )
        .await
        {
            Ok(())
                if super::super::super::mailbox_abandon_pending_dispatch(
                    deps.shared,
                    provider,
                    channel_id,
                    input,
                )
                .await =>
            {
                decision_queue::end(pool, journaled, decision_queue::Ended::Cleared).await;
                return QueuedAdmissionDisposition::RejectedWriterStartup;
            }
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(channel_id = channel_id.get(), input_id = input.get(), %error,
                "writer startup failure notice will be retried")
            }
        }
    }
    let writer_boot = matches!(&admission, IntakeAdmission::DeferredWriterBoot(_));
    let transient = match &admission {
        IntakeAdmission::Transient(reason) => Some(*reason),
        _ => None,
    };
    let local_permit = match admission {
        #[cfg(unix)]
        IntakeAdmission::ConsentHeld(hold) => {
            decision_queue::end(pool, journaled, decision_queue::Ended::WaitsAgain).await;
            let Some(dispatch_lease) = dispatch_lease else {
                return QueuedAdmissionDisposition::RejectedRestore;
            };
            let owner = QueuedRestoreOwner {
                original: intervention.clone(),
                provider: submission.provider.clone(),
                channel_id,
                dispatch_lease,
            };
            super::super::herdr_consent::admission::restore_then_register(
                deps,
                &submission.provider,
                &submission.request,
                *hold,
                owner.restore(deps),
            )
            .await;
            return QueuedAdmissionDisposition::Deferred;
        }
        IntakeAdmission::ConsumedToHold => {
            tracing::warn!(
                provider = submission.provider.as_str(),
                channel_id = channel_id.get(),
                user_msg_id = intervention.message_id.get(),
                "queued intake consumed to the hold of its already started request"
            );
            let _ = super::super::super::mailbox_abandon_pending_dispatch(
                deps.shared,
                &submission.provider,
                channel_id,
                intervention.message_id,
            )
            .await;
            return QueuedAdmissionDisposition::ConsumedToHold;
        }
        IntakeAdmission::Local(permit) => Some(permit),
        IntakeAdmission::Forwarded { .. } | IntakeAdmission::SkippedDuplicate => None,
        IntakeAdmission::Blocked {
            reason:
                reason @ (crate::services::cluster::intake_router_hook::IntakeBlockedReason::NonPortableAttachmentForeignOwner { .. }
                | crate::services::cluster::intake_router_hook::IntakeBlockedReason::NonPortableAttachmentRoutedTarget { .. }
                | crate::services::cluster::intake_router_hook::IntakeBlockedReason::AttachmentUnavailable { .. }),
        } => {
            // A queued local-path upload can never become portable through
            // retry. Notify once and consume it instead of front-requeueing it
            // forever without user-visible recovery guidance.
            super::notice::notify_blocked_intake(deps, &submission, &reason).await;
            let _ = super::super::super::mailbox_abandon_pending_dispatch(
                deps.shared,
                &submission.provider,
                channel_id,
                intervention.message_id,
            )
            .await;
            return QueuedAdmissionDisposition::RejectedNonPortableAttachment;
        }
        IntakeAdmission::DeferredOpenRoute { .. }
        | IntakeAdmission::Transient(_)
        | IntakeAdmission::DeferredWriterBoot(_)
        | IntakeAdmission::WriterBlocked { .. }
        | IntakeAdmission::DeferredTurnMode(_)
        | IntakeAdmission::ReplayDeferred(_)
        | IntakeAdmission::Blocked { .. } => {
            decision_queue::end(pool, journaled, decision_queue::Ended::WaitsAgain).await;
            let Some(dispatch_lease) = dispatch_lease else {
                tracing::error!(
                    provider = submission.provider.as_str(),
                    channel_id = channel_id.get(),
                    "queued admission defer is missing its dispatch lease"
                );
                return QueuedAdmissionDisposition::RejectedRestore;
            };
            let restored = super::super::super::mailbox_restore_dequeued_head(
                deps.shared,
                &submission.provider,
                channel_id,
                intervention.clone(),
                dispatch_lease,
            )
            .await;
            if !restored.enqueued {
                tracing::error!(
                    provider = submission.provider.as_str(),
                    channel_id = channel_id.get(),
                    refusal_reason = restored
                        .refusal_reason
                        .map(|reason| reason.as_str())
                        .unwrap_or("none"),
                    persistence_error = restored.persistence_error.as_deref().unwrap_or("none"),
                    "queued admission defer rejected dequeued-head restore"
                );
                return QueuedAdmissionDisposition::RejectedRestore;
            }
            super::super::super::arm_slow_idle_queue_backstop_if_queue_nonempty(
                deps.shared,
                &submission.provider,
                channel_id,
                backstop_reason,
            )
            .await;
            if writer_boot && crate::services::tui_o::writer::host::channel_accepts(channel_id.get()) {
                super::super::super::queue_io::schedule_writer_ready_queue_kick(
                    deps.shared.clone(), submission.provider.clone(), channel_id,
                );
            }
            if let Some(reason) = transient
                && restored.persistence_error.is_none()
            {
                super::boot_custody::watch_transient(deps, &submission, reason);
            }
            return QueuedAdmissionDisposition::Deferred;
        }
    };
    let restore_owner = if local_permit.is_some() {
        let Some(dispatch_lease) = dispatch_lease else {
            tracing::error!(
                channel_id = channel_id.get(),
                "local queued intake is missing its dispatch lease"
            );
            decision_queue::end(pool, journaled, decision_queue::Ended::WaitsAgain).await;
            return QueuedAdmissionDisposition::RejectedRestore;
        };
        Some(QueuedRestoreOwner {
            original: intervention.clone(),
            provider: submission.provider.clone(),
            channel_id,
            dispatch_lease,
        })
    } else {
        None
    };
    QueuedAdmissionDisposition::Admitted(AdmittedQueuedIntake {
        submission,
        local_permit,
        restore_owner,
        agy_input: agy.ok().flatten(),
        decision: journaled,
    })
}

async fn queued_agy_input(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    submission: &IntakeSubmission,
    intervention: &Intervention,
) -> Result<Option<ClaimedInput>, String> {
    let request = &submission.request;
    let (channel, message) = (request.channel_id.get(), request.user_msg_id.get());
    let Some(row) = agy_input::bound_row(
        deps.shared.pg_pool.as_ref(),
        &submission.provider,
        channel,
        message,
        false,
    )
    .await
    .map_err(|_| "origin lookup failed")?
    else {
        return if intervention
            .source_message_queued_generations
            .iter()
            .any(|source| source.origin.as_deref() == Some(agy_input::QUEUED_ORIGIN))
        {
            Err("durable agy iMessage queue binding missing".into())
        } else {
            Ok(None)
        };
    };
    if request.source_message_ids.as_slice() != [request.user_msg_id] {
        return Err("mixed sources in agy iMessage queue entry".into());
    }
    agy_input::restore_queued(
        &row,
        &submission.provider,
        channel,
        message,
        request.request_owner.get(),
        &request.user_text,
    )
    .map(Some)
    .ok_or_else(|| "agy iMessage queue binding or writer changed".into())
}

/// Settle a Discord front whose writer cannot start, using the owner's existing claim.
#[cfg(unix)]
pub(in crate::services::discord) async fn fail_writer_front(
    shared: Option<&std::sync::Arc<crate::services::discord::SharedData>>,
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &crate::services::discord::queue_io::input_owner::drive::Front,
) -> Option<Result<(), String>> {
    let shared = shared?;
    let input = front.1.message_id;
    if !crate::services::tui_input::input_key::is_discord_key(input)
        || !super::intake_route::startup_failed(provider.as_str(), channel)
    {
        return None;
    }
    Some(
        async {
            let http = shared
                .serenity_http_or_token_fallback()
                .ok_or("discord_unavailable")?;
            let claimed = crate::services::discord::queue_io::input_owner::drive::claim_turn(
                mailbox, input, front,
            )
            .await?
            .ok_or("front_not_granted")?;
            super::boot_custody::watch_notice_sources(
                (shared, &http),
                provider,
                serenity::ChannelId::new(channel),
                serenity::MessageId::new(input),
                front
                    .1
                    .source_message_ids
                    .iter()
                    .copied()
                    .map(serenity::MessageId::new),
            );
            super::notice::notify_failed_writer_custody(
                &http,
                provider.as_str(),
                serenity::ChannelId::new(channel),
                serenity::MessageId::new(input),
            )
            .await?;
            mailbox
                .v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    owner.fail_claimed_locally((claimed.front(), claimed.number()), 0)
                })
                .await
        }
        .await,
    )
}

/// An owner front's start: the owner keeps its original, so no V1 lease or restore applies and
/// only a local admission runs it, presenting the owner's claim.
pub(crate) async fn start_owner_front(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    (provider, channel_id): (ProviderKind, serenity::ChannelId),
    intervention: &Intervention,
    request_owner_name: String,
    owner: super::super::message_handler::OwnerTurn,
) -> Result<super::super::IntakeExecution, super::super::super::Error> {
    super::boot_custody::watch_queued_notices(deps, &provider, channel_id, intervention);
    // start_idle joins each claimed follower's text into this input, so equal text means none.
    if intervention.text == owner.front().1.text
        && turn_completed(deps, channel_id, intervention.message_id).await
    {
        owner.complete_locally().await;
        return Ok(super::super::IntakeExecution::Executed);
    }
    let at = (intervention.author_id, request_owner_name);
    let mut submission = queued_submission(provider, channel_id, intervention, at, (false, false));
    match admit_text_intake(deps, &submission).await {
        IntakeAdmission::Local(permit) => {
            submission.owner = Some(owner);
            finish_admitted_local(deps, permit, submission).await
        }
        IntakeAdmission::DeferredWriterBoot(_) => Err(super::WRITER_HELD.into()),
        IntakeAdmission::Transient(reason) => {
            super::boot_custody::watch_transient(deps, &submission, reason);
            Err(super::TRANSIENT_HELD.into())
        }
        IntakeAdmission::DeferredTurnMode(_) => Err(super::TURN_MODE_AWAITED.into()),
        _ => Err("NotSent(\"owner_front_not_admitted\")".into()),
    }
}

/// Whether any node's recorded turn already completed this Discord message; the shared `turns`
/// receipt is the only cross-node evidence, and a read failure starts the front as before.
async fn turn_completed(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
) -> bool {
    let Some(pool) = deps.shared.pg_pool.as_ref() else {
        return false;
    };
    if !crate::services::tui_input::input_key::is_discord_key(message_id.get()) {
        return false;
    }
    let turn_id = super::super::turn_start::discord_turn_id(channel_id, message_id);
    match crate::db::turns::turn_completed(pool, &turn_id).await {
        Ok(true) => {
            tracing::info!(channel_id = channel_id.get(), %turn_id, "owner front retired: its recorded turn already completed");
            true
        }
        Ok(false) => false,
        Err(error) => {
            tracing::warn!(channel_id = channel_id.get(), %turn_id, %error, "owner front completion unread; starting it");
            false
        }
    }
}

fn queued_submission(
    provider: ProviderKind,
    channel_id: serenity::ChannelId,
    intervention: &Intervention,
    (request_owner, request_owner_name): (serenity::UserId, String),
    (defer_watcher_resume, wait_for_completion): (bool, bool),
) -> IntakeSubmission {
    let retry_identity = super::super::super::busy_followup_retry_store::resolve_identity(
        &provider,
        channel_id.get(),
        intervention.message_id.get(),
        &intervention.source_message_ids,
    );
    IntakeSubmission {
        provider,
        request: super::super::message_handler::IntakeRequest {
            intake_outbox_id: None,
            channel_id,
            user_msg_id: intervention.message_id,
            source_message_ids: intervention.source_message_ids.clone(),
            busy_followup_retry_user_msg_id: serenity::MessageId::new(retry_identity.user_msg_id),
            request_owner,
            request_owner_name,
            user_text: intervention.text.clone(),
            reply_to_user_message: true,
            defer_watcher_resume,
            wait_for_completion,
            merge_consecutive: intervention.merge_consecutive,
            reply_context: intervention.reply_context.clone(),
            has_reply_boundary: intervention.has_reply_boundary,
            dm_hint: None,
            turn_kind: super::super::TurnKind::Foreground,
            preserve_on_cancel: intervention.preserve_on_cancel(),
        },
        origin: IntakeOrigin::QueuedDrain(intervention.queued_route()),
        preserve_on_cancel: intervention.preserve_on_cancel(),
        has_nonportable_uploads: intervention
            .pending_uploads
            .iter()
            .any(|upload| upload.is_local()),
        attachments: Vec::new(),
        preloaded_uploads: intervention.pending_uploads.clone(),
        owner: None,
    }
}

/// Finishes an admitted queue start. A Decision start then records what it proved: a return to
/// the queue waits again, a clear fails it, and an error after its journal closes it unknown.
pub(crate) async fn finish_admitted_queued_intake(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    admitted: AdmittedQueuedIntake,
) -> Result<super::super::IntakeExecution, super::super::super::Error> {
    use super::super::IntakeExecution::{ConsumedProtected, Deferred, Executed};
    let decision = admitted.decision;
    let result = finish_admitted(deps, admitted).await;
    let ended = match &result {
        Ok(Executed) => decision_queue::Ended::Started,
        Ok(Deferred) => decision_queue::Ended::WaitsAgain,
        Ok(ConsumedProtected) => decision_queue::Ended::Cleared,
        Err(_) => decision_queue::Ended::Unknown,
    };
    decision_queue::end(deps.shared.pg_pool.as_ref(), decision, ended).await;
    result
}

async fn finish_admitted(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    admitted: AdmittedQueuedIntake,
) -> Result<super::super::IntakeExecution, super::super::super::Error> {
    let Some(permit) = admitted.local_permit else {
        return Ok(super::super::IntakeExecution::Executed);
    };
    let mut owner = admitted
        .restore_owner
        .expect("local queued admission owns its original and lease");
    if owner.dispatch_lease.superseded_by_clear() {
        return Ok(super::super::IntakeExecution::ConsumedProtected);
    }
    #[cfg(unix)]
    let original_request = admitted.submission.request.clone();
    match agy_input::with_claim(
        admitted.agy_input,
        finish_admitted_local(deps, permit, admitted.submission),
    )
    .await
    {
        Err(error) => match error.downcast::<super::QueuedTransitionBusyHandoff>() {
            Ok(handoff) => {
                // The handoff already includes the original queue uploads once.
                owner.original.pending_uploads = handoff.owned_uploads;
                Ok(owner.restore(deps).await)
            }
            Err(error) => {
                let error = match error.downcast::<race_loss::RaceLostReturn>() {
                    Ok(handoff) => return owner.return_race_lost(deps, *handoff).await,
                    Err(error) => error,
                };
                #[cfg(unix)]
                let error =
                    match error.downcast::<super::super::herdr_consent::admission::QueuedHold>() {
                        Ok(hold) => {
                            let provider = owner.provider.clone();
                            let outcome =
                                super::super::herdr_consent::admission::restore_then_register(
                                    deps,
                                    &provider,
                                    &original_request,
                                    hold.0,
                                    owner.restore(deps),
                                )
                                .await;
                            return Ok(outcome);
                        }
                        Err(error) => error,
                    };
                Err(error)
            }
        },
        Ok(result) => Ok(result),
    }
}

#[cfg(test)]
mod decision_tests;
#[cfg(test)]
pub(in crate::services::discord::router) mod transition_busy_tests;

#[cfg(any(test, feature = "test-support"))]
fn local_admission_config_after_shared_test_env_lock(
    root: &std::path::Path,
) -> crate::config::TestEnvVarGuard {
    crate::config::test_env_lock::assert_shared_test_env_lock_held();
    // Keep Postgres-less local admission independent of a host's cluster configuration.
    let config = crate::runtime_layout::config_file_path(root);
    std::fs::create_dir_all(config.parent().expect("config dir")).expect("create config dir");
    std::fs::write(&config, "server: {}\ndata: {dir: data}\n").expect("write config");
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_admission_carries_every_absorbed_source_message_id() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _mode = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            std::ffi::OsStr::new("disabled"),
        );
        let root = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let _config = local_admission_config_after_shared_test_env_lock(root.path());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = std::sync::Arc::new(serenity::Http::new("Bot queued-source-id-test"));
        let deps = super::super::super::message_handler::IntakeDeps {
            http: &http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &shared,
            token: "queued-source-id-test",
        };
        let source_a = serenity::MessageId::new(5_071_201);
        let source_b = serenity::MessageId::new(5_071_202);
        let intervention = Intervention {
            author_id: serenity::UserId::new(5_071_203),
            author_is_bot: false,
            message_id: source_b,
            queued_generation: 1,
            source_message_ids: vec![source_a, source_b],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: "absorbed source ids".to_string(),
            mode: crate::services::turn_orchestrator::InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: true,
            pending_uploads: Vec::new(),
        };

        let channel = serenity::ChannelId::new(5_071_204);
        let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
            &ProviderKind::Claude,
            &shared.token_hash,
            None,
        );
        shared
            .mailbox(channel)
            .enqueue(intervention.clone(), persistence.clone())
            .await;
        let taken = shared.mailbox(channel).take_next_soft(persistence).await;
        let intervention = taken.intervention.unwrap();
        let admitted = admit_queued_intake(
            &deps,
            ProviderKind::Claude,
            channel,
            &intervention,
            intervention.author_id,
            "source-owner".to_string(),
            false,
            false,
            "queued_source_id_test",
            taken.dispatch_lease,
        )
        .await;
        let QueuedAdmissionDisposition::Admitted(admitted) = admitted else {
            panic!("disabled routing must admit queued intake locally");
        };

        assert_eq!(
            admitted.submission.request.source_message_ids,
            vec![source_a, source_b],
            "queued admission must carry every absorbed source message id"
        );
    }

    #[test]
    fn actual_merge_persistence_restores_canonical_retry_lineage_4888() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let root = tempfile::tempdir().expect("runtime root");
        let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let provider = ProviderKind::Claude;
        let channel_id = serenity::ChannelId::new(4_888_201);
        let source_a = serenity::MessageId::new(4_888_202);
        let merged_head_b = serenity::MessageId::new(4_888_203);
        let notice = serenity::MessageId::new(4_888_204);
        let token_hash = "busy-retry-lineage-4888";

        crate::services::discord::busy_followup_retry_store::bind_notice_if_absent(
            &provider,
            channel_id.get(),
            source_a.get(),
            notice.get(),
        )
        .expect("bind source retry notice");
        for _ in 0..crate::services::discord::busy_followup_retry_store::MAX_BUSY_RETRY_COUNT {
            crate::services::discord::busy_followup_retry_store::record_busy_retry(
                &provider,
                channel_id.get(),
                source_a.get(),
                notice.get(),
            )
            .expect("record source retry");
        }

        let intervention = |message_id: serenity::MessageId, text: &str| Intervention {
            author_id: serenity::UserId::new(4_888_205),
            author_is_bot: false,
            message_id,
            queued_generation: 7,
            source_message_ids: vec![message_id],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: crate::services::turn_orchestrator::InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: true,
            pending_uploads: Vec::new(),
        };
        let mut queue = Vec::new();
        assert!(
            crate::services::turn_orchestrator::enqueue_intervention(
                &mut queue,
                intervention(source_a, "source A"),
                None,
            )
            .enqueued
        );
        let merged = crate::services::turn_orchestrator::enqueue_intervention(
            &mut queue,
            intervention(merged_head_b, "head B"),
            None,
        );
        assert!(merged.enqueued && merged.merged);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].message_id, merged_head_b);
        assert_eq!(queue[0].source_message_ids, vec![source_a, merged_head_b]);

        crate::services::turn_orchestrator::save_channel_queue(
            &provider, token_hash, channel_id, &queue, None,
        )
        .expect("persist merged queue");
        let (restored, failures) =
            crate::services::turn_orchestrator::load_pending_queues(&provider, token_hash);
        assert!(failures.is_empty());
        let restored = &restored[&channel_id][0];
        assert_eq!(restored.message_id, merged_head_b);
        assert_eq!(restored.source_message_ids, vec![source_a, merged_head_b]);

        let retry_identity = crate::services::discord::busy_followup_retry_store::resolve_identity(
            &provider,
            channel_id.get(),
            restored.message_id.get(),
            &restored.source_message_ids,
        );
        assert_eq!(retry_identity.user_msg_id, source_a.get());
        let retry_state = retry_identity.state.expect("source A retry state");
        assert_eq!(retry_state.notice_message_id, notice.get());
        assert!(
            crate::services::discord::busy_followup_retry_store::state_is_capped(Some(retry_state)),
            "merged head B must inherit source A's aggregate retry cap"
        );
    }
}
