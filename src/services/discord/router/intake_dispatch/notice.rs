use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;

use super::{IntakeSubmission, message_handler};
use crate::services::cluster::intake_router_hook::IntakeBlockedReason;
use crate::services::discord::outbound::completed_turn_ledger::settle_without_turn;

const UNBOUND: (&str, &str) = (
    "external_session_unbound",
    "⛔ 이 스레드에 연결했던 외부 세션은 해제됐습니다. `agentdesk bind`로 새 스레드에 다시 연결하세요.",
);
const START_FAILED: (&str, &str) = (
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

fn replays(submission: &IntakeSubmission) -> bool {
    submission.origin == super::IntakeOrigin::LiveMessage
        && submission.attachments.is_empty()
        && submission.preloaded_uploads.is_empty()
}

fn resend_guidance(submission: &IntakeSubmission, reason: &IntakeBlockedReason) -> &'static str {
    match (super::queue_discards(reason), replays(submission)) {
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
    let channel = submission.request.channel_id;
    let provider = submission.provider.as_str();
    let (cause, held) = match notice {
        BlockedNotice::Held => (None, replays(submission)),
        BlockedNotice::Refused(cause) => (cause, false),
    };
    let explain = |code: &'static str, detail: String, recovery: &str| {
        let content = if held {
            format!(
                "⏳ 입력을 보관했고 준비되면 실행합니다. 다시 보내지 않으셔도 됩니다. {detail} clear로 이 입력을 지웠을 때만 다시 보내 주세요."
            )
        } else {
            format!(
                "⛔ {detail} {recovery}{}",
                resend_guidance(submission, reason)
            )
        };
        (code, content)
    };
    let (code, content) = match reason {
        IntakeBlockedReason::Transient(_) | IntakeBlockedReason::RemoteOWriter { .. } => return,
        IntakeBlockedReason::NonPortableAttachmentForeignOwner { owner_instance_id } => explain(
            "non_portable_attachment_foreign_owner",
            format!(
                "기존 세션 owner `{owner_instance_id}`는 다른 노드에 있고 첨부파일 경로는 현재 노드 전용입니다."
            ),
            "원본 파일을 새 메시지로 다시 첨부하면 지원하는 노드에 전송할 수 있습니다.",
        ),
        IntakeBlockedReason::NonPortableAttachmentRoutedTarget { target_instance_id } => explain(
            "non_portable_attachment_routed_target",
            format!(
                "새 routed target `{target_instance_id}`는 현재 노드 전용 첨부파일 경로를 받을 수 없습니다."
            ),
            "원본 파일을 새 메시지로 다시 첨부하면 지원하는 노드에 전송할 수 있습니다.",
        ),
        IntakeBlockedReason::ExternalSessionUnbound => (UNBOUND.0, UNBOUND.1.to_owned()),
        IntakeBlockedReason::AttachmentUnavailable { detail } => explain(
            "attachment_unavailable",
            format!("첨부파일을 완전하게 준비할 수 없습니다: {detail}"),
            "보관 기한과 파일 크기를 확인하고 원본 파일을 새 메시지로 다시 첨부하세요.",
        ),
        IntakeBlockedReason::StaleSessionOwners { instance_ids } => explain(
            "stale_session_owners",
            format!(
                "기존 세션 owner 상태를 확인할 수 없습니다: `{}`.",
                instance_ids.join(", ")
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::ConflictingLiveSessionOwners { instance_ids } => explain(
            "conflicting_live_session_owners",
            format!(
                "여러 live 세션 owner가 충돌합니다: `{}`.",
                instance_ids.join(", ")
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::OwnerProtocolIncompatible { instance_id } => explain(
            "owner_protocol_incompatible",
            format!(
                "기존 세션 owner `{instance_id}`가 이 turn의 intake protocol을 지원하지 않습니다."
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::OverrideUnavailable { target_instance_id } => explain(
            "override_unavailable",
            format!(
                "선택한 `/node` 대상 `{target_instance_id}`가 현재 이 provider의 intake를 받을 수 없습니다."
            ),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
        IntakeBlockedReason::RoutingDependencyFailed { detail } => {
            tracing::warn!(provider, channel_id = channel.get(), %detail, "intake routing dependency failed");
            let text = if held {
                "⏳ 이미 처리한 글인지 확인할 수 없어 처리를 잠시 보류했어요."
            } else {
                "⛔ 세션을 시작할 수 없어 이 글을 처리하지 못했어요."
            };
            ("routing_dependency_failed", text.to_owned())
        }
        IntakeBlockedReason::OwnerLookupFailed { .. } => explain(
            "owner_lookup_failed",
            "세션 owner를 안전하게 확인하지 못했습니다.".to_string(),
            "기존 세션을 stop/clear하면 풀립니다.",
        ),
    };
    let discarded = super::queue_discards(reason);
    if !discarded
        && !claim_blocked_notice_slot((provider.to_owned(), channel.get()), Instant::now())
    {
        return;
    }
    let (reason_class, notice_kind) = if held {
        ("transient", "held")
    } else {
        ("permanent", "blocked")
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

pub(super) async fn notify_failed_writer_custody(
    http: &poise::serenity_prelude::Http,
    provider: &str,
    channel: poise::serenity_prelude::ChannelId,
    input: poise::serenity_prelude::MessageId,
    released: bool,
) -> Result<(), String> {
    use poise::serenity_prelude::{CreateMessage, model::channel::Nonce};
    let (reason, text) = if released { UNBOUND } else { START_FAILED };
    let message = CreateMessage::new()
        .content(text)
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
        reason,
        reason_class = "permanent",
        notice_kind = "blocked",
        "intake_notice_posted"
    );
    Ok(())
}
