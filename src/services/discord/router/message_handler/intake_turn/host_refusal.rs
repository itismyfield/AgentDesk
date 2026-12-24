use super::*;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

/// Refuses a turn on a Herdr-configured channel before it resets, reconciles or clears anything;
/// `Err` when its input has no session to go back to, so the caller fails the request instead.
/// A queued drain's refusal hands its uploads back so the queue owner restores the whole input.
pub(super) async fn admitted_owner_uploads(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (channel_id, original_channel_id, queued_drain): (ChannelId, ChannelId, bool),
    owner: Option<&super::super::OwnerTurn>,
    (uploads, agy_ready): (PendingUploads, Option<bool>),
) -> Result<Option<PendingUploads>, Error> {
    use crate::services::turn_host::HerdrRefusal;
    let agy_ready = agy_ready.filter(|_| owner.is_none());
    let refusal = if agy_ready == Some(false) {
        Some(HerdrRefusal::OWriterNotReady)
    } else {
        let session_key = || build_adk_session_key(shared, channel_id, provider, None);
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
        use super::super::super::intake_dispatch::QueuedTransitionBusyHandoff;
        return Err(Box::new(QueuedTransitionBusyHandoff {
            held_channel: None,
            owned_uploads: uploads,
        }));
    }
    let notice = if !cfg!(unix)
        && *provider == ProviderKind::Antigravity
        && matches!(refusal, HerdrRefusal::ProviderUnsupported { .. })
    {
        "Windows에서는 아직 agy 채널 대화를 지원하지 않아요."
    } else if *provider == ProviderKind::Antigravity
        && agy_ready.is_none()
        && owner.is_none()
        && matches!(refusal, HerdrRefusal::ProviderUnsupported { .. })
    {
        "Antigravity를 사용하려면 관리자에게 이 채널의 ACP 등록을 요청해 주세요."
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
        crate::services::discord::http::send_channel_message(http, original, &refusal, false).await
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
