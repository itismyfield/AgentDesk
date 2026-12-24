use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{ChannelId, CreateMessage, Http, MessageId, model::channel::Nonce};

use super::{IntakeSubmission, message_handler};
use crate::services::cluster::intake_router_hook::IntakeBlockedReason;
use crate::services::discord::catch_up::consumed_commands;
use crate::services::provider::ProviderKind;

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

const RUNS_LATER: &str = "조건이 풀리면 자동으로 실행하니 다시 보내지 않으셔도 됩니다.";
const SESSION_RELEASE: &str =
    "빨리 풀려면 기존 세션을 stop/clear하세요. clear는 이 입력도 지우므로 그때만 다시 보내 주세요.";

pub(super) struct BlockedInput {
    pub(super) provider: ProviderKind,
    pub(super) channel: ChannelId,
    pub(super) message: MessageId,
    pub(super) sources: Vec<MessageId>,
}

impl From<&IntakeSubmission> for BlockedInput {
    fn from(submission: &IntakeSubmission) -> Self {
        let request = &submission.request;
        Self {
            provider: submission.provider.clone(),
            channel: request.channel_id,
            message: request.user_msg_id,
            sources: request.source_message_ids.clone(),
        }
    }
}

fn describe(reason: &IntakeBlockedReason) -> Option<(&'static str, String)> {
    Some(match reason {
        IntakeBlockedReason::Transient(_) | IntakeBlockedReason::RemoteOWriter { .. } => {
            return None;
        }
        IntakeBlockedReason::NonPortableAttachmentForeignOwner { owner_instance_id } => (
            "non_portable_attachment_foreign_owner",
            format!(
                "기존 세션 owner `{owner_instance_id}`는 다른 노드에 있고 첨부파일 경로는 현재 노드 전용입니다."
            ),
        ),
        IntakeBlockedReason::NonPortableAttachmentRoutedTarget { target_instance_id } => (
            "non_portable_attachment_routed_target",
            format!(
                "새 routed target `{target_instance_id}`는 현재 노드 전용 첨부파일 경로를 받을 수 없습니다."
            ),
        ),
        IntakeBlockedReason::ExternalSessionUnbound => (
            "external_session_unbound",
            "이 스레드에 연결했던 외부 세션은 해제됐습니다.".to_owned(),
        ),
        IntakeBlockedReason::RoutedInputChanged => (
            "routed_input_changed",
            "이미 다른 노드로 넘긴 입력과 내용이 다릅니다.".to_owned(),
        ),
        IntakeBlockedReason::AttachmentUnavailable { detail } => (
            "attachment_unavailable",
            format!("첨부파일을 완전하게 준비할 수 없습니다: {detail}"),
        ),
        IntakeBlockedReason::StaleSessionOwners { instance_ids } => (
            "stale_session_owners",
            format!(
                "기존 세션 owner 상태를 확인할 수 없습니다: `{}`.",
                instance_ids.join(", ")
            ),
        ),
        IntakeBlockedReason::ConflictingLiveSessionOwners { instance_ids } => (
            "conflicting_live_session_owners",
            format!(
                "여러 live 세션 owner가 충돌합니다: `{}`.",
                instance_ids.join(", ")
            ),
        ),
        IntakeBlockedReason::OwnerProtocolIncompatible { instance_id } => (
            "owner_protocol_incompatible",
            format!(
                "기존 세션 owner `{instance_id}`가 이 turn의 intake protocol을 지원하지 않습니다."
            ),
        ),
        IntakeBlockedReason::OverrideUnavailable { target_instance_id } => (
            "override_unavailable",
            format!(
                "선택한 `/node` 대상 `{target_instance_id}`가 현재 이 provider의 intake를 받을 수 없습니다."
            ),
        ),
        IntakeBlockedReason::RoutingDependencyFailed { detail } => (
            "routing_dependency_failed",
            format!("실행 조건을 확인할 수 없습니다: {detail}"),
        ),
        IntakeBlockedReason::OwnerLookupFailed { .. } => (
            "owner_lookup_failed",
            "세션 owner를 안전하게 확인하지 못했습니다.".to_string(),
        ),
    })
}

fn refusal_guidance(reason: &IntakeBlockedReason) -> &'static str {
    match reason {
        IntakeBlockedReason::ExternalSessionUnbound => {
            "`agentdesk herdr adopt`로 새 스레드에 다시 연결하세요."
        }
        IntakeBlockedReason::RoutedInputChanged => "바뀐 내용은 새 메시지로 보내 주세요.",
        IntakeBlockedReason::AttachmentUnavailable { .. } => {
            "보관 기한과 파일 크기를 확인하고 원본 파일을 새 메시지로 다시 첨부하세요."
        }
        _ => "원본 파일을 새 메시지로 다시 첨부하면 지원하는 노드에 전송할 수 있습니다.",
    }
}

fn waiting_guidance(reason: &IntakeBlockedReason, cause: Option<&str>) -> String {
    match (reason, cause) {
        (_, Some("local_input_excluded")) => {
            "이 노드는 이 입력을 실행하지 않습니다. 연결된 원격 에이전트의 처리 여부를 확인해 주세요."
                .to_owned()
        }
        (_, Some("cleared")) => {
            "clear로 지운 입력이라 실행하지 않습니다. 필요하면 다시 보내 주세요.".to_owned()
        }
        (_, Some(_)) => format!("{RUNS_LATER} 실행하지 못하면 따로 알려 드립니다."),
        (IntakeBlockedReason::RoutingDependencyFailed { .. }, None) => {
            format!("{RUNS_LATER} 대상 노드의 준비 상태와 설정을 확인해 주세요.")
        }
        _ => format!("{RUNS_LATER} {SESSION_RELEASE}"),
    }
}

fn blocked_text(detail: &str, guidance: &str) -> String {
    format!(
        "⛔ {detail} 잘못된 노드에 새 세션을 만들지 않도록 turn을 시작하지 않았습니다. {guidance}"
    )
}

fn log_posted(input: &BlockedInput, notice: MessageId, reason: &str) {
    tracing::info!(
        provider = input.provider.as_str(),
        channel_id = input.channel.get(),
        input_id = input.message.get(),
        notice_id = notice.get(),
        reason,
        reason_class = "permanent",
        notice_kind = "blocked",
        "intake_notice_posted"
    );
}

pub(super) async fn notify_blocked_intake(
    deps: &message_handler::IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: &IntakeBlockedReason,
    cause: Option<&'static str>,
) {
    notify_waiting_input(deps.http, &submission.into(), reason, cause).await;
}

pub(super) async fn notify_waiting_input(
    http: &Http,
    input: &BlockedInput,
    reason: &IntakeBlockedReason,
    cause: Option<&'static str>,
) {
    let Some((code, detail)) = describe(reason) else {
        return;
    };
    let slot = (input.provider.as_str().to_owned(), input.channel.get());
    if !claim_blocked_notice_slot(slot, Instant::now()) {
        return;
    }
    let content = blocked_text(&detail, &waiting_guidance(reason, cause));
    match crate::services::discord::http::send_channel_message(http, input.channel, &content).await
    {
        Ok(message) => log_posted(input, message.id, cause.unwrap_or(code)),
        Err(error) => {
            tracing::warn!(%error, "[intake_dispatch] failed to send blocked-intake notice")
        }
    }
}

pub(super) async fn refuse_input(
    http: &Http,
    input: &BlockedInput,
    reason: &IntakeBlockedReason,
) -> bool {
    let Some((code, detail)) = describe(reason) else {
        return false;
    };
    let message = CreateMessage::new()
        .content(blocked_text(&detail, refusal_guidance(reason)))
        .nonce(Nonce::String(format!("deny-{}", input.message)))
        .enforce_nonce(true);
    let posted =
        crate::services::discord::http::dispatch_channel_message(http, input.channel, message);
    match posted.await {
        Ok(posted) => log_posted(input, posted.id, code),
        Err(error) => {
            tracing::warn!(%error, input_id = input.message.get(), "input refusal notice failed; refusal not recorded");
            return false;
        }
    }
    for source in std::iter::once(&input.message).chain(&input.sources) {
        consumed_commands::record(&input.provider, input.channel, *source).await;
    }
    true
}

/// A queued original is released only after Discord acknowledges its terminal notice.
pub(super) async fn notify_failed_writer_custody(
    http: &Http,
    provider: &str,
    channel: ChannelId,
    input: MessageId,
) -> Result<(), String> {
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
