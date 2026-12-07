//! Only the existing O Hold branch retains input here; ordinary local execution is unchanged.
use super::{
    IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission, TransientIntake, intake_route,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::queue_io;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::ownership::GatewayOwnership;
use crate::services::tui_o::{cutover, ownership, writer::host};

mod retry {
    use std::sync::{Arc, LazyLock};
    use std::time::Duration;

    use dashmap::DashSet;
    use poise::serenity_prelude::{ChannelId, Http, MessageId};
    use tokio::time::{Instant, sleep_until};

    use super::TransientIntake;
    use super::{IntakeDeps, ProviderKind, intake_route, ownership, queue_io};
    use crate::services::discord::{SharedData, mailbox_snapshot, task_supervisor};

    const NOTICE_AFTER: Duration = Duration::from_secs(30);
    const RECHECK: Duration = Duration::from_secs(2);
    type Source = (String, String, ChannelId, MessageId);
    static WATCHING: LazyLock<DashSet<Source>> = LazyLock::new(DashSet::new);

    struct Watch(Source);

    impl Drop for Watch {
        fn drop(&mut self) {
            WATCHING.remove(&self.0);
        }
    }

    pub(in crate::services::discord::router::intake_dispatch) fn start(
        deps: &IntakeDeps<'_>,
        provider: ProviderKind,
        (channel, input): (ChannelId, MessageId),
        reason: TransientIntake,
    ) {
        let shared = deps.shared.clone();
        let http = deps.http.clone();
        let key = (
            shared.token_hash.clone(),
            provider.as_str().to_owned(),
            channel,
            input,
        );
        if !WATCHING.insert(key.clone()) {
            return;
        }
        let watch = Watch(key);
        let deadline = Instant::now() + NOTICE_AFTER;
        tracing::info!(
            provider = provider.as_str(),
            channel_id = channel.get(),
            input_id = input.get(),
            reason_class = "transient",
            ?reason,
            "intake_hold"
        );
        task_supervisor::spawn_observed("transient_intake_retry", async move {
            let _watch = watch;
            retry(shared, provider, channel, input, http, deadline).await;
        });
    }

    async fn still_pending(shared: &SharedData, channel: ChannelId, input: MessageId) -> bool {
        let snapshot = mailbox_snapshot(shared, channel).await;
        if snapshot.v2_queue.is_some() {
            return shared
                .mailbox(channel)
                .v2_request(move |owner| {
                    Ok(owner.as_ref().is_some_and(|owner| {
                        owner.snapshot.items.iter().any(|item| {
                            item.message_id == input.get()
                                || item.source_message_ids.contains(&input.get())
                        })
                    }))
                })
                .await
                .unwrap_or(false);
        }
        snapshot.pending_user_dispatch == Some(input)
            || snapshot.pending_user_dispatch_source_ids.contains(&input)
            || snapshot
                .intervention_queue
                .iter()
                .any(|item| item.message_id == input || item.source_message_ids.contains(&input))
    }

    async fn ready(shared: &SharedData, provider: &ProviderKind, channel: ChannelId) -> bool {
        if ownership::gate(provider.as_str()).current() == ownership::GatewayOwnership::Unknown {
            return false;
        }
        tokio::time::timeout(RECHECK, async {
            if let Some(pool) = &shared.pg_pool
                && sqlx::query("SELECT 1").execute(pool).await.is_err()
            {
                return false;
            }
            intake_route::classify_input_placement(provider.as_str(), channel.get())
                .await
                .is_ok_and(|route| {
                    matches!(
                        route,
                        super::IntakeRoute::Gateway | super::IntakeRoute::Unselected
                    )
                })
        })
        .await
        .unwrap_or(false)
    }

    async fn retry(
        shared: Arc<SharedData>,
        provider: ProviderKind,
        channel: ChannelId,
        input: MessageId,
        http: Arc<Http>,
        deadline: Instant,
    ) {
        let mut was_ready = false;
        let mut noticed = false;
        let mut failed = false;
        while still_pending(&shared, channel, input).await {
            let startup_failed = intake_route::startup_failed(provider.as_str(), channel.get());
            if startup_failed && !failed {
                tracing::warn!(
                    provider = provider.as_str(),
                    channel_id = channel.get(),
                    input_id = input.get(),
                    reason_class = "permanent",
                    "intake_hold failed"
                );
            }
            failed = startup_failed;
            let available = !failed && ready(&shared, &provider, channel).await;
            if available && !was_ready {
                tracing::info!(
                    provider = provider.as_str(),
                    channel_id = channel.get(),
                    input_id = input.get(),
                    reason_class = "transient",
                    "intake_hold recovered"
                );
            }
            // Placement readiness does not prove that the next admission read will succeed.
            if failed || available {
                queue_io::schedule_writer_ready_queue_kick(
                    shared.clone(),
                    provider.clone(),
                    channel,
                );
            }
            was_ready = available;
            let now = Instant::now();
            if !failed
                && !noticed
                && now >= deadline
                && crate::services::tui_input::input_key::is_discord_key(input.get())
                && still_pending(&shared, channel, input).await
            {
                let notice = poise::serenity_prelude::CreateMessage::new()
                    .content("잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.")
                    .nonce(poise::serenity_prelude::model::channel::Nonce::String(format!("hold-{input}")))
                    .enforce_nonce(true);
                match crate::services::discord::http::dispatch_channel_message(
                    &http, channel, notice,
                )
                .await
                {
                    Ok(message) => {
                        noticed = true;
                        tracing::info!(
                            provider = provider.as_str(),
                            channel_id = channel.get(),
                            input_id = input.get(),
                            notice_id = message.id.get(),
                            reason_class = "transient",
                            notice_kind = "custody",
                            "intake_notice_posted"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(provider = provider.as_str(), channel_id = channel.get(), input_id = input.get(),
                    %error, "intake_hold notice send failed")
                    }
                }
            }
            let next = now + RECHECK;
            sleep_until(if !failed && now < deadline {
                next.min(deadline)
            } else {
                next
            })
            .await;
        }
    }
}
pub(super) fn watch_transient(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: TransientIntake,
) {
    let req = &submission.request;
    retry::start(
        deps,
        submission.provider.clone(),
        (req.channel_id, req.user_msg_id),
        reason,
    );
}

pub(in crate::services::discord) const WRITER_HELD: &str = "NotSent(\"writer_boot_held\")";

/// Gateway custody and channel execution use independent gates on managed hosts.
pub(super) fn can_hold(provider: &str, channel: u64) -> bool {
    let gateway = ownership::gate(provider);
    if !matches!(gateway.current(), GatewayOwnership::Owned { .. })
        || host::channel_startup_failure(channel).is_some()
    {
        return false;
    }
    let Some(snapshot) = cutover::boot_snapshot() else {
        return false;
    };
    let kind = match provider {
        "claude" => RuntimeHandoffKind::ClaudeTui,
        "codex" => RuntimeHandoffKind::CodexTui,
        _ => return false,
    };
    if snapshot.kind(channel) != Some(kind) {
        return false;
    }
    let Some(permit) = snapshot
        .execution(channel)
        .and_then(|view| view.permit.ok())
    else {
        return false;
    };
    permit.identity.provider() == provider
        && permit.identity.raw_channel_id() == channel.to_string()
        && permit.gate().current().epoch().is_some()
}

pub(in crate::services::discord) async fn writer_boot_held(
    shared: Option<&std::sync::Arc<crate::services::discord::SharedData>>,
    provider: &ProviderKind,
    channel: u64,
    input: poise::serenity_prelude::MessageId,
) -> bool {
    if cutover::codex_turn_awaited(channel).is_some() {
        return false;
    }
    match intake_route::classify_input_placement(provider.as_str(), channel).await {
        Err(reason) => {
            if let Some(shared) = shared
                && let Some(transport) = queue_io::transport::QueueTransport::from_runtime(shared)
            {
                retry::start(
                    &transport.intake_deps(shared),
                    provider.clone(),
                    (poise::serenity_prelude::ChannelId::new(channel), input),
                    reason,
                );
            }
            true
        }
        Ok(IntakeRoute::Hold(detail)) => {
            !intake_route::fresh_input_refused(&detail) && can_hold(provider.as_str(), channel)
        }
        _ => false,
    }
}

pub(super) async fn retain(
    deps: &IntakeDeps<'_>,
    mut submission: IntakeSubmission,
    prepared: Result<
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
        String,
    >,
) -> Result<(), crate::services::discord::Error> {
    let provider = submission.provider.clone();
    let channel = submission.request.channel_id;
    let uploads = match prepared {
        Ok(uploads) if can_hold(provider.as_str(), channel.get()) => uploads,
        Ok(_) => {
            return refuse(
                deps,
                &submission,
                "local writer ownership changed before custody".into(),
            )
            .await;
        }
        Err(detail) => return refuse(deps, &submission, detail).await,
    };
    submission.preloaded_uploads.extend(uploads);
    submission.attachments.clear();
    commit_writer_custody(deps, submission, "writer is held".into()).await?;
    // A ready edge before this commit saw an empty queue; this level check closes that window.
    if host::channel_accepts(channel.get()) {
        queue_io::schedule_writer_ready_queue_kick(deps.shared.clone(), provider, channel);
    }
    Ok(())
}

pub(super) async fn retain_transient(
    deps: &IntakeDeps<'_>,
    mut submission: IntakeSubmission,
    reason: TransientIntake,
) -> Result<(), crate::services::discord::Error> {
    use crate::services::cluster::attachment_transfer::AttachmentMessageIdentity;
    if !submission.attachments.is_empty() {
        let request = &submission.request;
        let identity = AttachmentMessageIdentity {
            provider: submission.provider.as_str().into(),
            channel_id: request.channel_id.to_string(),
            user_msg_id: request.user_msg_id.to_string(),
        };
        let uploads = super::message_handler::prepare_portable_attachments(
            None,
            identity,
            &submission.attachments,
        )
        .await?;
        submission.preloaded_uploads.extend(uploads);
        submission.attachments.clear();
    }
    let provider = submission.provider.clone();
    let source = (
        submission.request.channel_id,
        submission.request.user_msg_id,
    );
    commit_writer_custody(deps, submission, format!("{reason:?}")).await?;
    retry::start(deps, provider, source, reason);
    Ok(())
}

/// Preserve the checkpoint on any failed commit. Only definitive loss warrants a refusal.
async fn commit_writer_custody(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    why: String,
) -> Result<(), crate::services::discord::Error> {
    let provider = submission.provider.clone();
    let request = submission.request.clone();
    let outcome = super::enqueue_live_submission(deps, submission, true).await;
    let Some(outcome) = outcome.filter(|outcome| !super::live_enqueue_committed(outcome)) else {
        return Ok(());
    };
    let channel = request.channel_id.get();
    if outcome.owner_pending {
        return Err(format!("{why}; channel {channel} awaits custody confirmation").into());
    }
    let notice = IntakeSubmission {
        provider,
        request,
        origin: super::IntakeOrigin::LiveMessage,
        preserve_on_cancel: false,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    };
    refuse(
        deps,
        &notice,
        format!("{why}; channel {channel} refused custody"),
    )
    .await
}

async fn refuse(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    detail: String,
) -> Result<(), crate::services::discord::Error> {
    let reason = IntakeBlockedReason::RoutingDependencyFailed {
        detail: detail.clone(),
    };
    super::notify_blocked_intake(deps, submission, &reason).await;
    Err(detail.into())
}
