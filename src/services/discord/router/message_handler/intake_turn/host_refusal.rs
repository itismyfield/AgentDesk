use super::*;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

/// Refuses a turn on a Herdr-configured channel before it resets, reconciles or clears anything;
/// `Err` when its input has no session to go back to, so the caller fails the request instead.
/// A queued drain's refusal hands its uploads back so the queue owner restores the whole input.
pub(super) async fn admitted_owner_uploads(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    (provider, channel): (&ProviderKind, Option<&serenity::Channel>),
    (channel_id, original_channel_id, queued_drain): (ChannelId, ChannelId, bool),
    owner: Option<&super::super::OwnerTurn>,
    (uploads, agy_ready): (PendingUploads, Option<bool>),
) -> Result<Option<PendingUploads>, Error> {
    use super::super::headless_turn::planned_session_key;
    use crate::services::discord::session_runtime::is_actual_thread_kind;
    use crate::services::turn_host::HerdrRefusal;
    let agy_ready = agy_ready.filter(|_| owner.is_none());
    let refusal = if agy_ready == Some(false) {
        Some(HerdrRefusal::OWriterNotReady)
    } else {
        let channel_name = match channel {
            Some(serenity::Channel::Guild(guild)) if !is_actual_thread_kind(guild.kind) => {
                Some(guild.name.as_str())
            }
            _ => None,
        };
        let session_key =
            || planned_session_key(shared, channel_id, provider, channel_name, None, None);
        crate::services::turn_host::intake_refusal_before_turn(
            shared.pg_pool.as_ref(),
            provider,
            channel_id.get(),
            session_key,
        )
        .await
        .filter(|refusal| {
            agy_ready != Some(true) || !matches!(refusal, HerdrRefusal::ProviderUnsupported { .. })
        })
    };
    let Some(refusal) = refusal else {
        return Ok(Some(uploads));
    };
    #[cfg(unix)]
    if let Some(owner) = owner {
        owner.refused(refusal.clone());
    }
    tracing::warn!(channel_id = channel_id.get(), "{refusal}");
    let restore = super::super::super::super::admin_host_guard::return_intake_input;
    if queued_drain {
        return Err(hold_queued_uploads(uploads));
    }
    let notice = if *provider == ProviderKind::Antigravity
        && matches!(refusal, HerdrRefusal::ProviderUnsupported { .. })
    {
        if cfg!(unix) {
            "이 채널에서 agy를 사용하려면 관리자에게 ACP 채널 등록을 요청해 주세요."
        } else {
            "Windows에서는 아직 agy 채널 대화를 지원하지 않아요."
        }
    } else {
        "세션을 준비할 수 없어 요청을 시작하지 못했어요. 잠시 후 다시 시도해 주세요. 문제가 계속되면 관리자에게 문의해 주세요."
    };
    let channels = (channel_id, original_channel_id);
    notify(http, shared, channels, notice.into()).await;
    let take = pre_admission_control::take_channel_input_state;
    let (mut taken, cleared) = take(shared, original_channel_id).await;
    taken.extend(uploads);
    let input = (taken, Some(cleared));
    if !restore(shared, original_channel_id, input).await {
        return Err(notice.into());
    }
    Ok(None)
}

pub(super) async fn notify(
    http: &Arc<serenity::http::Http>,
    shared: &SharedData,
    (channel, original): (ChannelId, ChannelId),
    refusal: String,
) {
    rate_limit_wait(shared, original).await;
    if let Err(error) =
        crate::services::discord::http::send_channel_message(http, original, &refusal).await
    {
        tracing::warn!(channel_id = channel.get(), %error, "intake refusal notice failed");
    }
}

#[cfg(unix)]
pub(super) async fn restore_expiry_uploads(
    shared: &SharedData,
    channel: ChannelId,
    uploads: PendingUploads,
) {
    super::super::super::super::admin_host_guard::return_intake_input(
        shared,
        channel,
        (uploads, None),
    )
    .await;
}

pub(super) fn hold_queued_uploads(uploads: PendingUploads) -> Error {
    Box::new(
        super::super::super::intake_dispatch::QueuedTransitionBusyHandoff {
            held_channel: None,
            owned_uploads: uploads,
        },
    )
}
