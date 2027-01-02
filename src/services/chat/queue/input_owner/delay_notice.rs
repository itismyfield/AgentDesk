use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::{DeliveryResult, OutboundOperationKey};
use crate::domain::provider::ProviderKind;

use super::drive::{Drive, arm_deadline};
use crate::services::chat::SharedData;
#[cfg(unix)]
use crate::services::chat::external_sessions::wait::window_wait;
use crate::services::turn_orchestrator::queued_head::v2::hold_notice::{
    HoldNoticeAnswer, HoldNoticeRequest,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Post {
        channel: u64,
        reply_to: Option<u64>,
        title: &'static str,
        content: String,
        correlation_id: String,
        semantic_id: String,
    },
    Patch {
        channel: u64,
        message: u64,
        title: &'static str,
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

pub(super) fn waiting_message(
    title: &str,
    body: String,
    recipient: Option<u64>,
) -> (String, Option<&str>) {
    match recipient {
        Some(id) => (format!("<@{id}> {body}"), None),
        None => (body, Some(title)),
    }
}

async fn discord(
    shared: &SharedData,
    request: Request,
    recipient: Option<u64>,
) -> Result<Option<MessageId>, SendFailure> {
    match request {
        Request::Post {
            channel,
            reply_to,
            title,
            content,
            correlation_id,
            semantic_id,
        } => {
            let reply_to = reply_to.filter(|id| *id != 0).map(MessageId::new);
            let channel = ChannelId::new(channel);
            let (content, title) = waiting_message(title, content, recipient);
            let sent = shared.lifecycle_notice(
                channel,
                reply_to,
                &content,
                correlation_id,
                semantic_id,
                title,
            );
            sent.await.map_err(|_| SendFailure::Other)
        }
        Request::Patch {
            channel,
            message,
            title,
            content,
        } => {
            use crate::domain::outbound::intent::direct_intent;
            use crate::domain::outbound::result::delivery_message_id;
            let edit = OutboundOperationKey::Edit {
                message_id: MessageId::new(message),
            };
            let intent = direct_intent(ChannelId::new(channel), &content, false).notice(title);
            let outbound = shared
                .outbound(ChannelId::new(channel))
                .map_err(|_| SendFailure::Other)?;
            match outbound.deliver(intent.with_operation(edit)).await {
                DeliveryResult::ConfirmedMissing { .. } => Err(SendFailure::ConfirmedMissing),
                edited => delivery_message_id(edited).map_err(|_| SendFailure::Other),
            }
        }
    }
}

pub async fn waiting_text(notice: &DelayNotice, channel: u64, hold: &HoldNoticeRequest) -> String {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    use crate::services::chat::session_canonical_identity::{lookup_hosted, window_instructions};
    let open = if let (DelayNotice::Discord(shared), Some(nonce)) = (notice, &hold.start_nonce)
        && shared.provider == ProviderKind::Claude
        && let Some(pool) = &shared.pg_pool
        && let HostedLookup::Found(row) =
            lookup_hosted(pool, &shared.token_hash, "claude", &channel.to_string()).await
        && let HostedRecord::Known(run) = row.record
        && run.state == HostedState::Pending
        && run.execution_nonce == *nonce
    {
        Some(window_instructions(&run))
    } else {
        None
    };
    let (delay, hint) = match hold.stage {
        1 if open.is_some() => ("아직", ""),
        1 => ("아직", " 따로 하실 일은 없어요."),
        _ => ("2분째", " 기다리기 어려우면 이 글을 취소해 주세요."),
    };
    let guide = match open {
        Some(open) => format!(
            "이 컴퓨터에서 Claude를 처음 켜면 동의 창이 뜰 수 있어요. {open} 화면의 안내를 확인해 주세요."
        ),
        None => "준비되면 자동으로 전달해요.".into(),
    };
    let body = format!("{delay} 글을 전달하지 못했어요. {guide}{hint}");
    crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&body)
}

async fn send_notice(
    notice: &DelayNotice,
    channel: u64,
    claimed: &HoldNoticeRequest,
    choice: Option<(String, Option<u64>)>,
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
    let recipient = choice
        .as_ref()
        .and_then(|(_, id)| *id)
        .filter(|_| !claimed.delivered);
    let (title, content) = match (choice, source) {
        _ if claimed.delivered => (
            "입력 전달",
            alert("보관한 글을 전달했어요. 따로 하실 일은 없어요."),
        ),
        (Some((text, _)), _) => ("전달 대기", alert(&text)),
        #[cfg(unix)]
        (_, Some((pool, provider))) if window_wait(pool, channel, provider).await => (
            "전달 대기",
            alert("원래 창을 닫아 주세요. 닫으면 자동으로 전달해요."),
        ),
        _ => ("전달 대기", waiting_text(notice, channel, claimed).await),
    };
    let request = match claimed.edit {
        Some(message) => Request::Patch {
            channel,
            message,
            title,
            content,
        },
        None => Request::Post {
            channel,
            reply_to: claimed.reply_to,
            title,
            content,
            correlation_id: claimed.correlation_id(),
            semantic_id: claimed.semantic_id(),
        },
    };
    let result = match notice {
        DelayNotice::Discord(shared) => discord(shared, request, recipient).await,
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

pub(super) fn spawn(
    drive: Arc<Drive>,
    claimed: HoldNoticeRequest,
    choice: Option<(String, Option<u64>)>,
) {
    let Some(notice) = drive.notice.clone() else {
        return;
    };
    tokio::spawn(async move {
        let Some(answer) = send_notice(&notice, drive.channel, &claimed, choice).await else {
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
