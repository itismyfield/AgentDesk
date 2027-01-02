use super::{
    IntakeAdmission, IntakeOrigin, IntakeSubmission, admit_text_intake, finish_admitted_local,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue::input_owner::refusal::{Cause, Failure, NoKey};
use crate::services::chat::{Intervention, queue::QueueReleaseWatch};
use adk_engine::services::turn_cancel_queue_guard::close_unstarted;

use crate::services::turn_orchestrator::{PendingQueueItem, pending_queue_item_to_intervention};
use std::time::{Instant, SystemTime};

pub(crate) fn joined_intervention(
    front: PendingQueueItem,
    followers: &[PendingQueueItem],
    (wall, instant): (SystemTime, Instant),
) -> Intervention {
    let resumed = front.resumed_from.is_some() && !followers.is_empty();
    let attribute = |input: &mut Intervention| {
        if !resumed {
            return;
        }
        let author = input.author_id.get();
        let reply = super::RetryPromptContext::restore(input.reply_context.take());
        let body = &input.text;
        input.text = match reply.raw {
            Some(quote) => format!("[작성자 {author}]\n{quote}\n{body}"),
            None => format!("[작성자 {author}]\n{body}"),
        };
    };
    let mut joined = pending_queue_item_to_intervention(front, wall, instant);
    if !followers.is_empty() {
        joined.source_text_segments = joined.source_text_segments();
        attribute(&mut joined);
    }
    for item in followers {
        let mut item = pending_queue_item_to_intervention(item.clone(), wall, instant);
        joined
            .source_text_segments
            .extend(item.source_text_segments());
        joined.text.push('\n');
        attribute(&mut item);
        joined.text.push_str(&item.text);
        joined.pending_uploads.extend(item.pending_uploads);
        for owner in item.source_message_queued_generations {
            if !joined.source_message_ids.contains(&owner.message_id) {
                joined.source_message_ids.push(owner.message_id);
                joined.source_message_queued_generations.push(owner);
            }
        }
    }
    joined
}

#[cfg(unix)]
pub async fn fail_unstartable_front(
    shared: Option<&std::sync::Arc<crate::services::chat::SharedData>>,
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &crate::services::chat::queue::input_owner::drive::Front,
) -> Option<Result<(), Failure>> {
    let shared = shared?;
    let input = front.1.message_id;
    let released = match &shared.pg_pool {
        Some(pool) => super::external::detached(pool, &channel.to_string()).await,
        None => Ok(false),
    };
    let Ok(released) = released else {
        return Some(Err(Failure::before_key("external_binding_unread")));
    };
    if !released && !crate::services::tui_input::input_key::is_discord_key(input) {
        return None;
    }
    let resend_requested = resend_requested(shared, provider, channel, input).await;
    let failed = released || super::intake_route::startup_failed(provider.as_str(), channel);
    if !resend_requested && !failed {
        return None;
    }
    Some(
        async {
            use crate::domain::ids::{ChannelId, MessageId};
            let claimed =
                crate::services::chat::queue::input_owner::drive::claim_turn(mailbox, input, front)
                    .await?
                    .ok_or_else(|| {
                        Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted"))
                    })?;
            let (channel, input) = (ChannelId::new(channel), MessageId::new(input));
            let sources = front.1.source_message_ids.iter().copied();
            super::boot_custody::watch_notice_sources(
                shared,
                provider,
                channel,
                input,
                sources.clone().map(MessageId::new),
            );
            let ids = std::iter::once(input.get()).chain(sources.clone());
            let mut posted = if resend_requested {
                Ok(())
            } else {
                let notice = if released {
                    super::notice::UNBOUND
                } else {
                    super::notice::START_FAILED
                };
                super::notice::notify_refusal(shared, provider, channel, input, sources, notice)
                    .await
            };
            if posted.is_ok() {
                posted = close_unstarted(shared.pg_pool.as_ref(), channel.get(), ids).await;
            }
            mailbox
                .v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    let key = (claimed.front(), claimed.number());
                    if let Err(error) = posted {
                        if owner.owns_claim(key.0, key.1) {
                            owner.hold_front(key.0)?;
                        }
                        return Err(error);
                    }
                    Ok(owner.fail_claimed_locally(key, 0))
                })
                .await?
                .map_err(Failure::from)
        }
        .await,
    )
}

pub async fn start_owner_front(
    deps: &crate::services::chat::queue::transport::IntakeDeps<'_>,
    (provider, channel_id): (ProviderKind, crate::domain::ids::ChannelId),
    intervention: &Intervention,
    request_owner_name: String,
    owner: super::super::start::provider_dispatch::OwnerTurn,
) -> Result<super::super::IntakeExecution, Failure> {
    let held = |cause, detail| Failure::veto(NoKey::new(cause, detail));
    super::boot_custody::watch_queued_notices(deps, &provider, channel_id, intervention);
    if intervention.text == owner.claim().front().1.text
        && turn_completed(deps, channel_id, intervention.message_id).await
    {
        owner.complete_locally().await;
        return Ok(super::super::IntakeExecution::Executed);
    }
    let at = (intervention.author_id, request_owner_name);
    let release = QueueReleaseWatch::observe(deps.shared, &provider, channel_id);
    let mut submission = queued_submission(provider, channel_id, intervention, at);
    submission.owner = Some(owner);
    let decision = admit_text_intake(deps, &submission).await;
    let owner = submission.owner.take().ok_or("missing queue owner")?;
    match decision {
        IntakeAdmission::Local(permit) => {
            submission.request.intake_outbox_id = permit.delivery;
            submission.owner = Some(owner);
            return finish_admitted_local(deps, permit, submission)
                .await
                .map_err(|error| Failure::from(error.to_string()));
        }
        IntakeAdmission::DeferredWriterBoot(..) => {
            return Err(held(Cause::WriterBoot, "writer_boot_held"));
        }
        IntakeAdmission::Transient(reason, _) => {
            super::boot_custody::watch_transient(deps, &submission, reason);
            return Err(held(Cause::CustodyRetry, "intake_transient_held"));
        }
        IntakeAdmission::HeldOnPeer => {
            owner.release_to_peer().await;
            return Ok(super::super::IntakeExecution::Executed);
        }
        IntakeAdmission::Forwarded { .. }
        | IntakeAdmission::SkippedDuplicate
        | IntakeAdmission::ConsumedToHold => {}
        IntakeAdmission::Blocked { reason } if super::permanent_refusal(&reason) => {
            let notice = super::BlockedNotice::Refused(None);
            if super::notify_blocked_intake(deps, &submission, &reason, notice).await
                == super::SourceDisposition::Refused
            {
                let ids = std::iter::once(&intervention.message_id)
                    .chain(&intervention.source_message_ids)
                    .map(|id| id.get());
                if let Err(error) =
                    close_unstarted(deps.shared.pg_pool.as_ref(), channel_id.get(), ids).await
                {
                    owner.hold_before_submit("refusal_not_closed").await;
                    return Err(error.into());
                }
                owner.fail_locally().await;
                return Ok(super::super::IntakeExecution::Executed);
            }
            owner.hold_before_submit("refusal_not_posted").await;
            return Err(held(Cause::FrontChanged, "refusal_not_posted"));
        }
        IntakeAdmission::Blocked { reason } if !watched_blocked_reason(&reason) => {
            owner.hold_before_submit("owner_front_not_admitted").await;
            return Err(held(Cause::FrontChanged, "owner_front_not_admitted"));
        }
        IntakeAdmission::DeferredOpenRoute {
            retry_after: Some(delay),
            ..
        } => {
            let cause = release.arm_until(tokio::time::sleep(delay), "queued_route_released");
            let reason = NoKey::new(cause, "owner_front_not_admitted");
            owner.hold_before_submit_refusal(reason.clone()).await;
            return Err(Failure::veto(reason));
        }
        IntakeAdmission::ReplayDeferred(_)
        | IntakeAdmission::WriterBlocked { .. }
        | IntakeAdmission::DeferredOpenRoute { .. }
        | IntakeAdmission::Blocked { .. } => {
            let reason = NoKey::new(
                release.arm("queued_route_released"),
                "owner_front_not_admitted",
            );
            owner.hold_before_submit_refusal(reason.clone()).await;
            return Err(Failure::veto(reason));
        }
    }
    owner.complete_locally().await;
    Ok(super::super::IntakeExecution::Executed)
}

fn watched_blocked_reason(
    reason: &crate::services::cluster::intake_router_hook::IntakeBlockedReason,
) -> bool {
    use crate::services::cluster::intake_router_hook::IntakeBlockedReason as Blocked;
    matches!(
        reason,
        Blocked::StaleSessionOwners { .. }
            | Blocked::ConflictingLiveSessionOwners { .. }
            | Blocked::OwnerProtocolIncompatible { .. }
            | Blocked::OverrideUnavailable { .. }
            | Blocked::RemoteOWriter { .. }
    )
}

async fn turn_completed(
    deps: &crate::services::chat::queue::transport::IntakeDeps<'_>,
    channel_id: crate::domain::ids::ChannelId,
    message_id: crate::domain::ids::MessageId,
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

#[cfg(unix)]
async fn resend_requested(
    shared: &crate::services::chat::SharedData,
    provider: &ProviderKind,
    channel: u64,
    message: u64,
) -> bool {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    match crate::db::intake_outbox::exhausted_notice_sent(pool, provider.as_str(), channel, message)
        .await
    {
        Ok(sent) => sent,
        Err(error) => {
            tracing::warn!(channel_id = channel, user_msg_id = message, %error, "owner front resend notice unread; starting it");
            false
        }
    }
}

fn queued_submission(
    provider: ProviderKind,
    channel_id: crate::domain::ids::ChannelId,
    intervention: &Intervention,
    (request_owner, request_owner_name): (crate::domain::ids::UserId, String),
) -> IntakeSubmission {
    IntakeSubmission {
        provider,
        request: super::super::start::IntakeRequest {
            intake_outbox_id: None,
            channel_id,
            user_msg_id: intervention.message_id,
            source_message_ids: intervention.source_message_ids.clone(),
            request_owner,
            request_owner_name,
            user_text: intervention.text.clone(),
            reply_to_user_message: true,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: intervention.merge_consecutive,
            reply_context: intervention.reply_context.clone(),
            has_reply_boundary: intervention.has_reply_boundary,
            dm_hint: None,
            turn_kind: super::super::TurnKind::Foreground,
            prompt_origin: if request_owner == intervention.author_id
                && intervention.verified_human_origin()
            {
                crate::services::cluster::intake_turn::IntakePromptOrigin::DiscordHuman
            } else {
                crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown
            },
            preserve_on_cancel: intervention.preserve_on_cancel(),
        },
        origin: IntakeOrigin::QueuedDrain((intervention.created_at, intervention.queued_route())),
        has_nonportable_uploads: intervention
            .pending_uploads
            .iter()
            .any(|upload| upload.is_local()),
        attachments: Vec::new(),
        preloaded_uploads: intervention.pending_uploads.clone(),
        owner: None,
    }
}

#[cfg(all(test, unix))]
mod decision_tests;
#[cfg(all(test, unix))]
pub(in crate::services::chat::input) mod transition_busy_tests;
