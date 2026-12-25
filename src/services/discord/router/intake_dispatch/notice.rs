use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;

use super::{IntakeSubmission, message_handler};
use crate::services::cluster::intake_router_hook::IntakeBlockedReason;
use crate::services::discord::outbound::completed_turn_ledger::settle_without_turn;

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

fn replays(submission: &IntakeSubmission) -> bool {
    submission.origin == super::IntakeOrigin::LiveMessage
        && submission.attachments.is_empty()
        && submission.preloaded_uploads.is_empty()
}

fn resend_guidance(
    submission: &IntakeSubmission,
    reason: &IntakeBlockedReason,
    cause: Option<&str>,
) -> &'static str {
    let queued_later = replays(submission) && cause != Some("local_input_excluded");
    match (super::queue_discards(reason), queued_later) {
        (true, _) => "",
        (false, true) => {
            " 조건이 풀리면 서버가 자동으로 실행하니 다시 보내지 않으셔도 됩니다. clear로 이 입력을 지웠을 때만 다시 보내 주세요."
        }
        (false, false) => " 확인한 뒤 다시 보내 주세요.",
    }
}

pub(super) async fn notify_blocked_intake(
    deps: &message_handler::IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: &IntakeBlockedReason,
    notice: BlockedNotice,
) {
    let (code, detail, recovery) = match reason {
        IntakeBlockedReason::Transient(_) | IntakeBlockedReason::RemoteOWriter { .. } => return,
        IntakeBlockedReason::NonPortableAttachmentForeignOwner { owner_instance_id } => (
            "non_portable_attachment_foreign_owner",
            format!(
                "기존 세션 owner `{owner_instance_id}`는 다른 노드에 있고 첨부파일 경로는 현재 노드 전용입니다."
            ),
            "원본 파일을 새 메시지로 다시 첨부하면 지원하는 노드에 전송할 수 있습니다.",
        ),
        IntakeBlockedReason::NonPortableAttachmentRoutedTarget { target_instance_id } => (
            "non_portable_attachment_routed_target",
            format!(
                "새 routed target `{target_instance_id}`는 현재 노드 전용 첨부파일 경로를 받을 수 없습니다."
            ),
            "원본 파일을 새 메시지로 다시 첨부하면 지원하는 노드에 전송할 수 있습니다.",
        ),
        IntakeBlockedReason::ExternalSessionUnbound => (
            "external_session_unbound",
            "이 스레드에 연결했던 외부 세션은 해제됐습니다.".to_owned(),
            "`agentdesk herdr adopt`로 새 스레드에 다시 연결하세요.",
        ),
        IntakeBlockedReason::AttachmentUnavailable { detail } => (
            "attachment_unavailable",
            format!("첨부파일을 완전하게 준비할 수 없습니다: {detail}"),
            "보관 기한과 파일 크기를 확인하고 원본 파일을 새 메시지로 다시 첨부하세요.",
        ),
        IntakeBlockedReason::StaleSessionOwners { instance_ids } => (
            "stale_session_owners",
            format!(
                "기존 세션 owner 상태를 확인할 수 없습니다: `{}`.",
                instance_ids.join(", ")
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::ConflictingLiveSessionOwners { instance_ids } => (
            "conflicting_live_session_owners",
            format!(
                "여러 live 세션 owner가 충돌합니다: `{}`.",
                instance_ids.join(", ")
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::OwnerProtocolIncompatible { instance_id } => (
            "owner_protocol_incompatible",
            format!(
                "기존 세션 owner `{instance_id}`가 이 turn의 intake protocol을 지원하지 않습니다."
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::OverrideUnavailable { target_instance_id } => (
            "override_unavailable",
            format!(
                "선택한 `/node` 대상 `{target_instance_id}`가 현재 이 provider의 intake를 받을 수 없습니다."
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::RoutingDependencyFailed { detail } => (
            "routing_dependency_failed",
            format!("실행 조건을 확인할 수 없습니다: {detail}"),
            "대상 노드의 준비 상태와 설정을 확인해 주세요.",
        ),
        IntakeBlockedReason::OwnerLookupFailed { .. } => (
            "owner_lookup_failed",
            "세션 owner를 안전하게 확인하지 못했습니다.".to_string(),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
    };
    let channel = submission.request.channel_id;
    let provider = submission.provider.as_str();
    let discarded = super::queue_discards(reason);
    if !discarded
        && !claim_blocked_notice_slot((provider.to_owned(), channel.get()), Instant::now())
    {
        return;
    }
    let (cause, held) = match notice {
        BlockedNotice::Held => (None, replays(submission)),
        BlockedNotice::Refused(cause) => (cause, false),
    };
    let (content, reason_class, notice_kind) = if held {
        let content = format!(
            "⏳ 입력을 보관했고 준비되면 실행합니다. 다시 보내지 않으셔도 됩니다. {detail} clear로 이 입력을 지웠을 때만 다시 보내 주세요."
        );
        (content, "transient", "held")
    } else {
        let content = format!(
            "⛔ {detail} 잘못된 노드에 새 세션을 만들지 않도록 turn을 시작하지 않았습니다. {recovery}{}",
            resend_guidance(submission, reason, cause)
        );
        (content, "permanent", "blocked")
    };
    match crate::services::discord::http::send_channel_message(
        deps.http.as_ref(),
        channel,
        &content,
    )
    .await
    {
        Ok(message) => {
            tracing::info!(
                provider,
                channel_id = channel.get(),
                input_id = submission.request.user_msg_id.get(),
                notice_id = message.id.get(),
                reason = cause.unwrap_or(code),
                reason_class,
                notice_kind,
                "intake_notice_posted"
            );
            if discarded {
                settle_refused(submission);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "[intake_dispatch] failed to send blocked-intake notice")
        }
    }
}

fn settle_refused(submission: &IntakeSubmission) {
    let request = &submission.request;
    let ids = std::iter::once(request.user_msg_id)
        .chain(request.source_message_ids.iter().copied())
        .map(|id| id.get());
    let channel_id = request.channel_id.get();
    if let Err(error) = settle_without_turn(&submission.provider, channel_id, ids) {
        tracing::warn!(channel_id, input_id = request.user_msg_id.get(), %error,
            "refused input is not settled; catch-up may recover it");
    }
}

/// A queued original is released only after Discord acknowledges its terminal notice.
pub(super) async fn notify_failed_writer_custody(
    http: &poise::serenity_prelude::Http,
    provider: &str,
    channel: poise::serenity_prelude::ChannelId,
    input: poise::serenity_prelude::MessageId,
) -> Result<(), String> {
    use poise::serenity_prelude::{CreateMessage, model::channel::Nonce};
    let message = CreateMessage::new()
        .content("⛔ 실행 조건을 확인할 수 없습니다. writer 저장소를 복구해야 합니다. 보관했던 입력은 실행하지 않았습니다.")
        .nonce(Nonce::String(format!("fail-{input}")))
        .enforce_nonce(true);
    let posted = crate::services::discord::http::dispatch_channel_message(http, channel, message)
        .await
        .map_err(|error| error.to_string())?;
    tracing::info!(
        provider,
        channel_id = channel.get(),
        input_id = input.get(),
        notice_id = posted.id.get(),
        reason = "startup_failed",
        reason_class = "permanent",
        notice_kind = "blocked",
        "intake_notice_posted"
    );
    Ok(())
}
