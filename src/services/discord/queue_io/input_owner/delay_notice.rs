//! Sends the delay notice the owner claimed for a held front, outside the owner's actor: the
//! request is spawned, never awaited by a pass, and only its own answer ends the stage.
#![cfg(unix)]
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};

use super::drive::{Drive, arm_deadline};
use crate::services::discord::SharedData;
use crate::services::turn_orchestrator::queued_head::v2::hold_notice::HoldNoticeRequest;

/// One delay notice request: the first stage's post under its fixed nonce, or an edit of it.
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

/// Sends one request: the message a post made or found under its nonce, `None` when skipped.
pub(crate) type Sender = Arc<
    dyn Fn(Request) -> Pin<Box<dyn Future<Output = Result<Option<MessageId>, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct DelayNotice {
    send: Sender,
}

impl DelayNotice {
    pub(crate) fn new(send: Sender) -> Self {
        Self { send }
    }

    pub(super) fn delivered(&self, channel: u64, message: u64) {
        let send = self.send.clone();
        tokio::spawn(async move {
            let content = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
                "✅ 대기 중이던 입력을 세션에 전달했습니다.",
            );
            if let Err(error) = send(Request::Patch {
                channel,
                message,
                content,
            })
            .await
            {
                tracing::warn!(channel_id = channel, message_id = message, %error, "delay notice update failed");
            }
        });
    }

    /// Posts and edits through Discord HTTP only; no database is needed.
    pub fn discord(shared: Arc<SharedData>) -> Self {
        Self::new(Arc::new(move |request| {
            let shared = shared.clone();
            Box::pin(async move { discord(shared, request).await })
        }))
    }
}

async fn discord(shared: Arc<SharedData>, request: Request) -> Result<Option<MessageId>, String> {
    use crate::services::discord::outbound::serenity_reference as notice;
    let http =
        (shared.serenity_http_or_token_fallback()).ok_or("delay notice runtime unavailable")?;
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
                    sent.await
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
                    sent.await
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
            edited
                .await
                .map(|edited| Some(edited.id))
                .map_err(|e| e.to_string())
        }
    }
}

/// Why the original waits, in the notice's words.
fn reason(cause: &str) -> &'static str {
    match cause {
        "first_attempt" => "첫 전달 시도 중",
        "start_unproven" => "세션 시작 상태를 확인하지 못함",
        "writer_unbound" => "입력 경로가 아직 연결되지 않음",
        "owner_refused" => "입력 순서를 기다리는 중",
        _ => "입력 준비 상태를 확인하지 못함",
    }
}

/// The notice text of `stage`; the 2 min stage edits the 30 s one into this.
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

/// What an answer ends: a post only with the message it made, an edit with any success.
fn finished(edit: bool, answer: Result<Option<MessageId>, String>) -> Option<Option<u64>> {
    match answer {
        Ok(Some(message)) => Some(Some(message.get())),
        Ok(None) if edit => Some(None),
        _ => None,
    }
}

/// Sends `claimed` without waiting for it. An answer that ends the stage commits its message and
/// arms the next due; any other answer commits nothing and the claim's retry due sends it again.
pub(super) fn spawn(drive: Arc<Drive>, claimed: HoldNoticeRequest) {
    let Some(notice) = drive.notice.clone() else {
        return;
    };
    tokio::spawn(async move {
        let content = if let Some((branch, matched_line)) = claimed.modal {
            let elapsed = if claimed.stage == 1 { "60초" } else { "2분" };
            let body = format!(
                "⏳ Claude에서 확인 창이 감지돼 {elapsed}째 입력을 보류하고 있습니다. 창을 닫으면 전달을 다시 시도합니다. 근거: branch={branch} · matched_line={matched_line}"
            );
            crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&body)
        } else {
            text(claimed.stage, &claimed.cause)
        };
        let request = match claimed.edit {
            Some(message) => Request::Patch {
                channel: drive.channel,
                message,
                content,
            },
            None => Request::Post {
                channel: drive.channel,
                reply_to: claimed.reply_to,
                content,
                correlation_id: claimed.correlation_id(),
                semantic_id: claimed.semantic_id(),
            },
        };
        let answer = (notice.send)(request).await;
        let Some(posted) = finished(claimed.edit.is_some(), answer) else {
            return;
        };
        let recorded = drive.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if claimed.delivered(owner) {
                return Ok(claimed.edit.or(posted));
            }
            owner.finish_hold_notice(&claimed, posted)?;
            Ok(None)
        });
        match recorded.await {
            Ok(Some(message)) => notice.delivered(drive.channel, message),
            Ok(None) => arm_deadline(drive),
            Err(error) => {
                tracing::warn!(channel_id = drive.channel, %error, "delay notice unrecorded")
            }
        }
    });
}
