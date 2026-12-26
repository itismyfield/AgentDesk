use poise::serenity_prelude as serenity;

use super::{
    IntakeAdmission, IntakeOrigin, IntakeSubmission, admit_text_intake, finish_admitted_local,
};
use crate::services::discord::queue_io::input_owner::refusal::{Cause, Failure, NoKey};
use crate::services::discord::{Intervention, queue_io::QueueReleaseWatch};
use crate::services::provider::ProviderKind;

#[cfg(unix)]
pub(in crate::services::discord) async fn fail_unstartable_front(
    shared: Option<&std::sync::Arc<crate::services::discord::SharedData>>,
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &crate::services::discord::queue_io::input_owner::drive::Front,
) -> Option<Result<(), Failure>> {
    let shared = shared?;
    let input = front.1.message_id;
    if !crate::services::tui_input::input_key::is_discord_key(input) {
        return None;
    }
    let resend_requested = match resend_requested(shared, provider, channel, input).await {
        Ok(requested) => requested,
        Err(error) => return Some(Err(error)),
    };
    if !resend_requested && !super::intake_route::startup_failed(provider.as_str(), channel) {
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
            .ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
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
            if !resend_requested {
                super::notice::notify_failed_writer_custody(
                    &http,
                    provider.as_str(),
                    serenity::ChannelId::new(channel),
                    serenity::MessageId::new(input),
                )
                .await?;
            }
            mailbox
                .v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    Ok(owner.fail_claimed_locally((claimed.front(), claimed.number()), 0))
                })
                .await?
                .map_err(Failure::from)
        }
        .await,
    )
}

pub(crate) async fn start_owner_front(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    (provider, channel_id): (ProviderKind, serenity::ChannelId),
    intervention: &Intervention,
    request_owner_name: String,
    owner: super::super::message_handler::OwnerTurn,
) -> Result<super::super::IntakeExecution, Failure> {
    let held = |cause, detail| Failure::veto(NoKey::new(cause, detail));
    super::boot_custody::watch_queued_notices(deps, &provider, channel_id, intervention);
    if intervention.text == owner.front().1.text
        && turn_completed(deps, channel_id, intervention.message_id).await?
    {
        owner.complete_locally().await;
        return Ok(super::super::IntakeExecution::Executed);
    }
    let at = (intervention.author_id, request_owner_name);
    let release = QueueReleaseWatch::observe(deps.shared, &provider, channel_id);
    let mut submission = queued_submission(provider, channel_id, intervention, at);
    match admit_text_intake(deps, &submission).await {
        IntakeAdmission::Local(permit) => {
            submission.owner = Some(owner);
            finish_admitted_local(deps, permit, submission)
                .await
                .map_err(|error| Failure::from(error.to_string()))
        }
        IntakeAdmission::DeferredWriterBoot(..) => Err(held(Cause::WriterBoot, "writer_boot_held")),
        IntakeAdmission::Transient(reason, _) => {
            super::boot_custody::watch_transient(deps, &submission, reason);
            Err(held(Cause::CustodyRetry, "intake_transient_held"))
        }
        IntakeAdmission::ConsumedToHold => {
            release.arm("queued_route_released");
            Err(held(Cause::CustodyRetry, "existing_custody_held"))
        }
        IntakeAdmission::Forwarded { .. } | IntakeAdmission::SkippedDuplicate => {
            owner.complete_locally().await;
            Ok(super::super::IntakeExecution::Executed)
        }
        decision => {
            if matches!(
                decision,
                IntakeAdmission::DeferredOpenRoute { .. }
                    | IntakeAdmission::ReplayDeferred(_)
                    | IntakeAdmission::Blocked { .. }
                    | IntakeAdmission::WriterBlocked { .. }
            ) {
                release.arm("queued_route_released");
            }
            Err(held(Cause::FrontChanged, "owner_front_not_admitted"))
        }
    }
}

async fn turn_completed(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
) -> Result<bool, Failure> {
    let Some(pool) = deps.shared.pg_pool.as_ref() else {
        return Ok(false);
    };
    if !crate::services::tui_input::input_key::is_discord_key(message_id.get()) {
        return Ok(false);
    }
    let turn_id = super::super::turn_start::discord_turn_id(channel_id, message_id);
    match crate::db::turns::turn_completed(pool, &turn_id).await {
        Ok(true) => {
            tracing::info!(channel_id = channel_id.get(), %turn_id, "owner front retired: its recorded turn already completed");
            Ok(true)
        }
        Ok(false) => Ok(false),
        Err(error) => {
            tracing::warn!(channel_id = channel_id.get(), %turn_id, %error, "owner front completion unread; keeping it held");
            Err(Failure::veto(NoKey::new(
                Cause::CustodyRetry,
                "turn_completion_unread",
            )))
        }
    }
}

#[cfg(unix)]
async fn resend_requested(
    shared: &crate::services::discord::SharedData,
    provider: &ProviderKind,
    channel: u64,
    message: u64,
) -> Result<bool, Failure> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(false);
    };
    match crate::db::intake_outbox::exhausted_notice_sent(pool, provider.as_str(), channel, message)
        .await
    {
        Ok(sent) => Ok(sent),
        Err(error) => {
            tracing::warn!(channel_id = channel, user_msg_id = message, %error, "owner front resend notice unread; keeping it held");
            Err(Failure::veto(NoKey::new(
                Cause::CustodyRetry,
                "resend_notice_unread",
            )))
        }
    }
}

fn queued_submission(
    provider: ProviderKind,
    channel_id: serenity::ChannelId,
    intervention: &Intervention,
    (request_owner, request_owner_name): (serenity::UserId, String),
) -> IntakeSubmission {
    IntakeSubmission {
        provider,
        request: super::super::message_handler::IntakeRequest {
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

#[cfg(test)]
mod decision_tests;
#[cfg(all(test, unix))]
pub(in crate::services::discord::router) mod transition_busy_tests;

#[cfg(all(test, unix))]
fn local_admission_config_after_shared_test_env_lock(
    root: &std::path::Path,
) -> crate::config::TestEnvVarGuard {
    crate::config::test_env_lock::assert_shared_test_env_lock_held();
    let config = crate::runtime_layout::config_file_path(root);
    std::fs::create_dir_all(config.parent().expect("config dir")).expect("create config dir");
    std::fs::write(&config, "server: {}\ndata: {dir: data}\n").expect("write config");
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &config)
}
