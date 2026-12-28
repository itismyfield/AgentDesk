use super::*;
use crate::domain::channel::{ChannelInfo, ChannelKind};
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

pub(super) async fn admitted_owner_uploads(
    shared: &Arc<SharedData>,
    (provider, channel): (&ProviderKind, Option<&ChannelInfo>),
    (channel_id, original_channel_id): (ChannelId, ChannelId),
    owner: Option<&super::super::OwnerTurn>,
    (uploads, agy_ready): (PendingUploads, Option<bool>),
) -> Result<Option<PendingUploads>, Error> {
    use super::super::headless_turn::planned_session_key;
    use crate::services::turn_host::HostedRefusal;
    let refusal = {
        let channel_name = match channel {
            Some(guild) if guild.kind != ChannelKind::Thread => Some(guild.name.as_str()),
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
    };
    let refusal = match (refusal, agy_ready) {
        (Some(reason @ HostedRefusal::HostedUnconfigured { state: Some(_) }), _) => Some(reason),
        (_, Some(false)) => Some(HostedRefusal::OWriterNotReady),
        (Some(HostedRefusal::ProviderUnsupported { .. }), Some(true)) => None,
        (reason, _) => reason,
    };
    let Some(refusal) = refusal else {
        return Ok(Some(uploads));
    };
    #[cfg(unix)]
    if let Some(owner) = owner {
        owner.refused(refusal.clone());
    }
    tracing::warn!(channel_id = channel_id.get(), "{refusal}");
    if owner.is_some() {
        return Err(refusal.to_string().into());
    }
    let notice = if matches!(
        refusal,
        HostedRefusal::HostedUnconfigured { state: Some(_) }
    ) {
        crate::services::discord::queue_io::retained_notice::HOST_CHANGE
    } else if *provider == ProviderKind::Antigravity
        && matches!(refusal, HostedRefusal::ProviderUnsupported { .. })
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
    notify(shared, channels, notice.into()).await;
    let take = pre_admission_control::take_channel_input_state;
    let (mut taken, cleared) = take(shared, original_channel_id).await;
    taken.extend(uploads);
    let input = (taken, Some(cleared));
    if !shared.return_intake_input(original_channel_id, input).await {
        return Err(notice.into());
    }
    Ok(None)
}

pub(super) async fn notify(
    shared: &SharedData,
    (channel, original): (ChannelId, ChannelId),
    refusal: String,
) {
    if let Err(error) = shared.say(original, &refusal, true).await {
        tracing::warn!(channel_id = channel.get(), %error, "intake refusal notice failed");
    }
}
