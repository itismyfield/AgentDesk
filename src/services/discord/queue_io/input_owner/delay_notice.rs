use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::{DeliveryResult, OutboundOperationKey};
#[cfg(any(test, feature = "test-support"))]
use crate::domain::provider::ProviderKind;

use super::drive::{Drive, arm_deadline};
use crate::services::discord::SharedData;
#[cfg(unix)]
use crate::services::discord::external_adopt::wait::window_wait;
use crate::services::turn_orchestrator::queued_head::v2::hold_notice::{
    HoldNoticeAnswer, HoldNoticeRequest,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Post {
        channel: u64,
        reply_to: Option<u64>,
        content: String,
        correlation_id: String,
        semantic_id: String,
    },
    Patch {
        channel: u64,
        message: u64,
        content: String,
    },
}

#[derive(Clone, Copy)]
pub enum SendFailure {
    ConfirmedMissing,
    Other,
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) type Sender = Arc<
    dyn Fn(Request) -> futures::future::BoxFuture<'static, Result<Option<MessageId>, SendFailure>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub enum DelayNotice {
    Discord(Arc<SharedData>),
    #[cfg(any(test, feature = "test-support"))]
    Recorded(Sender, Option<(sqlx::PgPool, ProviderKind)>),
}

async fn discord(shared: &SharedData, request: Request) -> Result<Option<MessageId>, SendFailure> {
    match request {
        Request::Post {
            channel,
            reply_to,
            content,
            correlation_id,
            semantic_id,
        } => {
            let reply_to = reply_to.filter(|id| *id != 0).map(MessageId::new);
            let channel = ChannelId::new(channel);
            let sent =
                shared.lifecycle_notice(channel, reply_to, &content, correlation_id, semantic_id);
            sent.await.map_err(|_| SendFailure::Other)
        }
        Request::Patch {
            channel,
            message,
            content,
        } => {
            use crate::domain::outbound::intent::direct_intent;
            use crate::domain::outbound::result::delivery_message_id;
            let edit = OutboundOperationKey::Edit {
                message_id: MessageId::new(message),
            };
            let intent = direct_intent(ChannelId::new(channel), &content, false);
            let outbound = shared.outbound().map_err(|_| SendFailure::Other)?;
            match outbound.deliver(intent.with_operation(edit)).await {
                DeliveryResult::ConfirmedMissing { .. } => Err(SendFailure::ConfirmedMissing),
                edited => delivery_message_id(edited).map_err(|_| SendFailure::Other),
            }
        }
    }
}

pub(crate) fn text(stage: u8) -> String {
    let (delay, hint) = match stage {
        1 => ("아직", "다시 보내지 않으셔도 됩니다."),
        _ => ("2분째", "기다리지 않으려면 이 입력을 취소할 수 있습니다."),
    };
    let body = format!(
        "⏳ 세션이 {delay} 준비되지 않아 이 입력을 전달하지 못하고 있습니다. 기다리는 동안 준비되면 자동으로 전달합니다. 대기 시간이 지나면 알려 드릴게요. {hint}"
    );
    crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&body)
}

async fn send_notice(
    notice: &DelayNotice,
    channel: u64,
    claimed: &HoldNoticeRequest,
) -> Option<HoldNoticeAnswer> {
    let source = match notice {
        DelayNotice::Discord(shared) => {
            shared.pg_pool.as_ref().map(|pool| (pool, &shared.provider))
        }
        #[cfg(any(test, feature = "test-support"))]
        DelayNotice::Recorded(_, source) => {
            source.as_ref().map(|(pool, provider)| (pool, provider))
        }
    };
    use crate::domain::outbound::alert_origin::prepend_operational_alert_origin as alert;
    if !claimed.delivered
        && let Some(input) = claimed.reply_to.filter(|id| *id != 0)
        && let Some((pool, _)) = source
    {
        let turn = crate::db::turns::discord_turn_id(channel, input);
        if crate::db::turns::turn_completed(pool, &turn).await.ok()? {
            return Some(HoldNoticeAnswer::Completed);
        }
    }
    let content = match source {
        _ if claimed.delivered => alert("✅ 대기 중이던 입력을 세션에 전달했습니다."),
        #[cfg(unix)]
        Some((pool, provider)) if window_wait(pool, channel, provider).await => {
            alert("⏳ 원래 창을 닫으면 이 입력을 자동으로 전달합니다.")
        }
        _ => text(claimed.stage),
    };
    let request = match claimed.edit {
        Some(message) => Request::Patch {
            channel,
            message,
            content,
        },
        None => Request::Post {
            channel,
            reply_to: claimed.reply_to,
            content,
            correlation_id: claimed.correlation_id(),
            semantic_id: claimed.semantic_id(),
        },
    };
    let result = match notice {
        DelayNotice::Discord(shared) => discord(shared, request).await,
        #[cfg(any(test, feature = "test-support"))]
        DelayNotice::Recorded(send, _) => send(request).await,
    };
    let posted = match result {
        Ok(posted) => posted.map(MessageId::get),
        Err(SendFailure::ConfirmedMissing) if claimed.edit.is_some() => {
            return Some(HoldNoticeAnswer::ConfirmedMissing);
        }
        Err(_) => return None,
    };
    (claimed.edit.is_some() || posted.is_some()).then_some(HoldNoticeAnswer::Sent(posted))
}

pub(super) fn spawn(drive: Arc<Drive>, claimed: HoldNoticeRequest) {
    let Some(notice) = drive.notice.clone() else {
        return;
    };
    tokio::spawn(async move {
        let Some(answer) = send_notice(&notice, drive.channel, &claimed).await else {
            return;
        };
        let recorded = drive.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.finish_hold_notice(&claimed, answer)
        });
        match recorded.await {
            Ok(_) => arm_deadline(drive),
            Err(error) => {
                tracing::warn!(channel_id = drive.channel, %error, "delay notice unrecorded")
            }
        }
    });
}
