#![cfg(unix)]
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};

use super::drive::{Drive, arm_deadline};
use crate::services::discord::SharedData;
use crate::services::turn_orchestrator::queued_head::v2::hold_notice::{
    HoldNoticeAnswer, HoldNoticeRequest,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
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
pub(crate) enum SendFailure {
    ConfirmedMissing,
    Other,
}

pub(crate) type Sender = Arc<
    dyn Fn(Request) -> Pin<Box<dyn Future<Output = Result<Option<MessageId>, SendFailure>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct DelayNotice {
    send: Sender,
    pool: Option<sqlx::PgPool>,
}

impl DelayNotice {
    pub(crate) fn new(send: Sender, pool: Option<sqlx::PgPool>) -> Self {
        Self { send, pool }
    }

    pub fn discord(shared: Arc<SharedData>) -> Self {
        let pool = shared.pg_pool.clone();
        let send: Sender = Arc::new(move |request| {
            let shared = shared.clone();
            Box::pin(async move { discord(shared, request).await })
        });
        Self::new(send, pool)
    }
}

async fn discord(
    shared: Arc<SharedData>,
    request: Request,
) -> Result<Option<MessageId>, SendFailure> {
    use crate::services::discord::outbound::serenity_reference as notice;
    let http = (shared.serenity_http_or_token_fallback()).ok_or(SendFailure::Other)?;
    match request {
        Request::Post {
            channel,
            reply_to,
            content,
            correlation_id,
            semantic_id,
        } => {
            let channel = ChannelId::new(channel);
            match reply_to.filter(|id| *id != 0).map(MessageId::new) {
                Some(reply) => {
                    let sent = notice::send_referenced_lifecycle_notice(
                        http,
                        shared,
                        channel,
                        reply,
                        &content,
                        correlation_id,
                        semantic_id,
                    );
                    sent.await.map_err(|_| SendFailure::Other)
                }
                None => {
                    let sent = notice::send_unreferenced_lifecycle_notice(
                        http,
                        shared,
                        channel,
                        &content,
                        correlation_id,
                        semantic_id,
                    );
                    sent.await.map_err(|_| SendFailure::Other)
                }
            }
        }
        Request::Patch {
            channel,
            message,
            content,
        } => {
            let edit = crate::services::discord::http::edit_channel_message;
            let edited = edit(
                &http,
                ChannelId::new(channel),
                MessageId::new(message),
                &content,
            );
            edited.await.map(|edited| Some(edited.id)).map_err(|error| {
                if crate::services::discord::http::is_unknown_message(&error) {
                    SendFailure::ConfirmedMissing
                } else {
                    SendFailure::Other
                }
            })
        }
    }
}

fn reason(cause: &str) -> &'static str {
    match cause {
        "first_attempt" => "첫 전달 시도 중",
        "start_unproven" => "세션 시작 상태를 확인하지 못함",
        "writer_unbound" => "입력 경로가 아직 연결되지 않음",
        "owner_refused" => "입력 순서를 기다리는 중",
        _ => "입력 준비 상태를 확인하지 못함",
    }
}

pub(crate) fn text(stage: u8, cause: &str) -> String {
    let reason = reason(cause);
    let body = match stage {
        1 => format!(
            "⏳ 이 입력은 세션이 입력을 받을 준비가 됐다는 증거를 아직 얻지 못해 맨 앞에서 기다리고 있습니다(사유: {reason}). 대기 한도에 도달하면 전달을 종료하고 안내합니다."
        ),
        _ => format!(
            "⏳ 이 입력은 세션이 입력을 받을 준비가 됐다는 증거를 아직 얻지 못해 맨 앞에서 2분째 기다리는 중입니다(사유: {reason}). 대기 한도에 도달하면 전달을 종료하고 안내합니다. 기다리지 않으려면 이 입력을 취소할 수 있습니다."
        ),
    };
    crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&body)
}

async fn send_notice(
    notice: &DelayNotice,
    channel: u64,
    claimed: &HoldNoticeRequest,
) -> Option<HoldNoticeAnswer> {
    if !claimed.delivered
        && let Some(input) = claimed.reply_to.filter(|id| *id != 0)
        && let Some(pool) = &notice.pool
    {
        let turn = crate::db::turns::discord_turn_id(channel, input);
        if crate::db::turns::turn_completed(pool, &turn).await.ok()? {
            return Some(HoldNoticeAnswer::Completed);
        }
    }
    let content = if claimed.delivered {
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
            "✅ 대기 중이던 입력을 세션에 전달했습니다.",
        )
    } else {
        text(claimed.stage, &claimed.cause)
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
    let posted = match (notice.send)(request).await {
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
