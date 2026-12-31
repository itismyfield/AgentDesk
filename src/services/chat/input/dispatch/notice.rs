use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;

use super::{IntakeDeps, IntakeSubmission, SourceDisposition};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::intent::direct_intent;
use crate::domain::outbound::result::{DeliveryResult, delivery_message_id};
use crate::domain::provider::{ProviderInput, ProviderKind};
use crate::services::chat::SharedData;
use crate::services::chat::outbound::completed_turn_ledger::{read_ledger, settle_without_turn};
use crate::services::cluster::intake_router_hook::IntakeBlockedReason;

pub(super) const UNBOUND: (&str, &str) = (
    "external_session_unbound",
    "대화 연결이 끊겼어요. 채널에 다시 쓰거나 연결을 복구해 주세요.",
);
pub(super) const START_FAILED: (&str, &str) = (
    "startup_failed",
    "대화를 준비하지 못했어요. 보관한 글을 확인해 주세요.",
);
const BLOCK_NOTICE_INTERVAL: Duration = Duration::from_secs(60);
static BLOCK_NOTICE_AT: LazyLock<DashMap<(String, u64), Instant>> = LazyLock::new(DashMap::new);

fn claim_blocked_notice_slot(key: (String, u64), now: Instant) -> bool {
    match BLOCK_NOTICE_AT.entry(key) {
        dashmap::mapref::entry::Entry::Occupied(mut entry) => {
            if now.saturating_duration_since(*entry.get()) < BLOCK_NOTICE_INTERVAL {
                return false;
            }
            entry.insert(now);
        }
        dashmap::mapref::entry::Entry::Vacant(entry) => {
            entry.insert(now);
        }
    }
    true
}

#[derive(Clone, Copy)]
pub(super) enum BlockedNotice {
    Held,
    Refused(Option<&'static str>),
}

pub(super) async fn notify_blocked_intake(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: &IntakeBlockedReason,
    notice: BlockedNotice,
) -> SourceDisposition {
    let permanent = super::permanent_refusal(reason);
    if !permanent && matches!(submission.origin, super::IntakeOrigin::QueuedDrain(_)) {
        return SourceDisposition::LeaveUnread;
    }
    let channel = submission.request.channel_id;
    let provider = submission.provider.as_str();
    let replays = submission.origin == super::IntakeOrigin::LiveMessage
        && submission.attachments.is_empty()
        && submission.preloaded_uploads.is_empty();
    let (cause, held) = match notice {
        BlockedNotice::Held => (None, replays),
        BlockedNotice::Refused(cause) => (cause, false),
    };
    let owner = |detail: &str| {
        let guidance = if held || replays {
            "준비되면 자동으로 전달해요. /clear로 지운 글만 다시 보내 주세요."
        } else {
            "확인한 뒤 다시 보내 주세요."
        };
        format!("{detail} {guidance}")
    };
    let content = match reason {
        IntakeBlockedReason::Transient(_) | IntakeBlockedReason::RemoteOWriter { .. } => {
            return SourceDisposition::LeaveUnread;
        }
        IntakeBlockedReason::NonPortableAttachmentForeignOwner { .. }
        | IntakeBlockedReason::NonPortableAttachmentRoutedTarget { .. } => {
            "원본 파일을 새 글에 다시 첨부해 주세요. 다른 컴퓨터로 보낼 수 없어요.".into()
        }
        IntakeBlockedReason::StreamRequired => {
            crate::services::chat::actions::node::choice::STREAM_REQUIRED.to_owned()
        }
        IntakeBlockedReason::ChannelUnknown { target_instance_id } => {
            use crate::services::chat::actions::node::choice::{computer_name, registry_nodes};
            let nodes = registry_nodes(deps.shared.pg_pool.as_ref()).await.ok();
            let computer = computer_name(target_instance_id, nodes.as_deref());
            format!(
                "{computer}에는 이 채널 설정이 없어서 답할 수 없어요. 다른 컴퓨터를 고르거나 그 컴퓨터에 채널을 추가해 주세요."
            )
        }
        IntakeBlockedReason::ExternalSessionUnbound => UNBOUND.1.to_owned(),
        IntakeBlockedReason::WriterStartupFailed => match submission.origin {
            super::IntakeOrigin::QueuedDrain(_) => START_FAILED.1.to_owned(),
            _ => "대화를 시작하지 못했어요. 잠시 뒤 다시 보내 주세요.".to_owned(),
        },
        IntakeBlockedReason::AttachmentPending { detail } => {
            tracing::warn!(provider, channel_id = channel.get(), %detail, "attachment preparation deferred");
            "파일을 기다리고 있어요. 따로 하실 일은 없어요.".to_owned()
        }
        IntakeBlockedReason::AttachmentUnavailable { detail } => {
            match deps
                .shared
                .require_input(&submission.provider, ProviderInput::Attachment)
            {
                Err(reason) => reason.to_string(),
                Ok(()) => {
                    tracing::warn!(provider, channel_id = channel.get(), %detail, "attachment unavailable");
                    "파일 크기와 보관 기한을 확인하고 원본을 다시 첨부해 주세요.".into()
                }
            }
        }
        IntakeBlockedReason::StaleSessionOwners { .. } => {
            owner("이전 대화 상태를 확인할 수 없어요.")
        }
        IntakeBlockedReason::ConflictingLiveSessionOwners { .. } => {
            owner("같은 대화가 여러 곳에 열려 있어요. 쓰지 않는 쪽에서 /stop을 실행해 주세요.")
        }
        IntakeBlockedReason::OwnerProtocolIncompatible { .. } => {
            owner("이전 대화에서 새 글을 받을 수 없어요.")
        }
        IntakeBlockedReason::OverrideUnavailable { .. } => {
            owner("/node에서 다른 컴퓨터를 골라 주세요.")
        }
        IntakeBlockedReason::RoutingDependencyFailed { detail } => {
            tracing::warn!(provider, channel_id = channel.get(), %detail, "intake routing dependency failed");
            if held {
                "이미 처리한 글인지 확인하고 있어요. 따로 하실 일은 없어요.".to_owned()
            } else {
                "아직 대화를 시작할 수 없어요. 따로 하실 일은 없어요.".to_owned()
            }
        }
        IntakeBlockedReason::OwnerLookupFailed { .. } => {
            owner("글을 받을 컴퓨터를 확인하지 못했어요.")
        }
    };
    let code = crate::services::cluster::intake_routing_telemetry::blocked_reason_code(reason);
    let request = &submission.request;
    if permanent {
        if let Err(error) = notify_refusal(
            deps.shared,
            &submission.provider,
            channel,
            request.user_msg_id,
            request.source_message_ids.iter().map(|id| id.get()),
            (code, &content),
        )
        .await
        {
            tracing::warn!(%error, "refusal not posted; preserving input");
            return SourceDisposition::LeaveUnread;
        }
        return SourceDisposition::Refused;
    }
    if claim_blocked_notice_slot((provider.to_owned(), channel.get()), Instant::now()) {
        let notice = direct_intent(channel, &content, false).notice("입력 보류");
        match deps.shared.deliver(notice).await {
            Ok(posted) => tracing::info!(
                provider,
                channel_id = channel.get(),
                input_id = request.user_msg_id.get(),
                notice_id = posted.map(|id| id.get()),
                reason = cause.unwrap_or(code),
                reason_class = "transient",
                notice_kind = if held { "held" } else { "blocked" },
                "intake_notice_posted"
            ),
            Err(error) => {
                tracing::warn!(%error, "[intake_dispatch] failed to send blocked-intake notice")
            }
        }
    }
    SourceDisposition::LeaveUnread
}

pub(super) async fn notify_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    input: MessageId,
    sources: impl Iterator<Item = u64> + Clone,
    (reason, text): (&str, &str),
) -> Result<(), String> {
    let ids = std::iter::once(input.get()).chain(sources);
    if read_ledger(provider, channel.get()).is_some_and(|ledger| {
        ids.clone()
            .all(|id| ledger.cancelled_at_ms.contains_key(&id))
    }) {
        return Ok(());
    }
    let mut notice = direct_intent(channel, text, false).notice("입력 실패");
    notice.nonce = Some(format!("fail-{input}"));
    let result = shared.outbound()?.deliver(notice).await;
    if matches!(result, DeliveryResult::ConfirmedMissing { .. }) {
        return settle_without_turn(provider, channel.get(), ids);
    }
    let posted = delivery_message_id(result)?.ok_or("refusal notice not posted")?;
    tracing::info!(
        provider = provider.as_str(),
        channel_id = channel.get(),
        input_id = input.get(),
        notice_id = posted.get(),
        reason,
        reason_class = "permanent",
        notice_kind = "blocked",
        "intake_notice_posted"
    );
    if let Err(error) = settle_without_turn(provider, channel.get(), ids) {
        tracing::warn!(channel_id = channel.get(), input_id = input.get(), %error,
            "refused input is not settled; catch-up may recover it");
    }
    Ok(())
}
