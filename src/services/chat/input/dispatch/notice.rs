use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;

use super::{IntakeDeps, IntakeSubmission, SourceDisposition};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::intent::direct_intent;
use crate::domain::outbound::result::{DeliveryResult, delivery_message_id};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::outbound::completed_turn_ledger::{read_ledger, settle_without_turn};
use crate::services::cluster::intake_router_hook::IntakeBlockedReason;

pub(super) const UNBOUND: (&str, &str) = (
    "external_session_unbound",
    "⛔ 이 스레드와 세션의 연결이 끊겨 글을 전달하지 못했어요. 채널에 다시 쓰거나 세션을 새 스레드에 연결한 뒤 그곳에 써 주세요.",
);
pub(super) const START_FAILED: (&str, &str) = (
    "startup_failed",
    "⛔ 세션을 준비하지 못해 보관해 둔 글을 처리하지 못했어요.",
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
    let owner = |detail: String| {
        if held {
            return format!(
                "⏳ 입력을 보관했고 준비되면 실행합니다. 다시 보내지 않으셔도 됩니다. {detail} clear로 이 입력을 지웠을 때만 다시 보내 주세요."
            );
        }
        let guidance = if replays {
            "조건이 풀리면 서버가 자동으로 실행하니 다시 보내지 않으셔도 됩니다. clear로 이 입력을 지웠을 때만 다시 보내 주세요."
        } else {
            "확인한 뒤 다시 보내 주세요."
        };
        format!("⛔ {detail} 기존 세션을 stop/clear하면 풀립니다. {guidance}")
    };
    let content = match reason {
        IntakeBlockedReason::Transient(_) | IntakeBlockedReason::RemoteOWriter { .. } => {
            return SourceDisposition::LeaveUnread;
        }
        IntakeBlockedReason::NonPortableAttachmentForeignOwner {
            owner_instance_id: target,
        }
        | IntakeBlockedReason::NonPortableAttachmentRoutedTarget {
            target_instance_id: target,
        } => format!(
            "⛔ 서버 `{target}`로 이 첨부파일을 보낼 수 없습니다. 원본 파일을 새 메시지로 다시 첨부하세요."
        ),
        IntakeBlockedReason::StreamRequired => {
            crate::services::chat::actions::node::choice::STREAM_REQUIRED.to_owned()
        }
        IntakeBlockedReason::ExternalSessionUnbound => UNBOUND.1.to_owned(),
        IntakeBlockedReason::WriterStartupFailed => {
            "⛔ 세션을 시작할 수 없어 이 글을 처리하지 못했어요.".to_owned()
        }
        IntakeBlockedReason::AttachmentPending { detail } => {
            tracing::warn!(provider, channel_id = channel.get(), %detail, "attachment preparation deferred");
            "⏳ 지금은 첨부파일을 가져올 수 없어 이 글의 처리를 보류했어요.".to_owned()
        }
        IntakeBlockedReason::AttachmentUnavailable { detail }
            if deps
                .shared
                .require_input(
                    &submission.provider,
                    crate::domain::provider::ProviderInput::Attachment,
                )
                .is_err() =>
        {
            format!("⛔ {detail}")
        }
        IntakeBlockedReason::AttachmentUnavailable { detail } => format!(
            "⛔ 첨부파일을 완전하게 준비할 수 없습니다. {detail} 보관 기한과 파일 크기를 확인하고 원본 파일을 새 메시지로 다시 첨부하세요."
        ),
        IntakeBlockedReason::StaleSessionOwners { instance_ids } => owner(format!(
            "기존 세션 owner 상태를 확인할 수 없습니다. `{}`",
            instance_ids.join(", ")
        )),
        IntakeBlockedReason::ConflictingLiveSessionOwners { instance_ids } => owner(format!(
            "여러 live 세션 owner가 충돌합니다. `{}`",
            instance_ids.join(", ")
        )),
        IntakeBlockedReason::OwnerProtocolIncompatible { instance_id } => owner(format!(
            "기존 세션 owner `{instance_id}`가 이 turn의 intake protocol을 지원하지 않습니다."
        )),
        IntakeBlockedReason::OverrideUnavailable { target_instance_id } => owner(format!(
            "선택한 `/node` 대상 `{target_instance_id}`가 현재 이 provider의 intake를 받을 수 없습니다."
        )),
        IntakeBlockedReason::RoutingDependencyFailed { detail } => {
            tracing::warn!(provider, channel_id = channel.get(), %detail, "intake routing dependency failed");
            if held {
                "⏳ 이미 처리한 글인지 확인할 수 없어 처리를 잠시 보류했어요.".to_owned()
            } else {
                "⛔ 지금은 세션을 시작할 수 없어 이 글의 처리를 보류했어요.".to_owned()
            }
        }
        IntakeBlockedReason::OwnerLookupFailed { .. } => {
            owner("세션 owner를 안전하게 확인하지 못했습니다.".into())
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
        let notice = direct_intent(channel, &content, false);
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
    let mut notice = direct_intent(channel, text, false);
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
