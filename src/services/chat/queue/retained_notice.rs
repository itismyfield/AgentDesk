use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::SharedData;
use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_with_persistent_identity};
use crate::services::tui_input::input_key::{is_discord_key, is_real_discord_message_id_value};
use crate::services::turn_orchestrator::queued_head::v2_types::RetainedInput;
#[cfg(unix)]
use crate::services::turn_orchestrator::{PendingQueueItem, pending_queue_item_to_intervention};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

pub(crate) const UNCONFIRMED_NOTICE: &str = "보낸 글이 전달됐는지 확인하지 못했어요.";
pub(crate) const NO_AUTO_RESEND: &str =
    "이미 시작한 일이 두 번 실행될 수 있어 자동으로 다시 보내지 않아요.";
pub const HOST_CHANGE: &str = "대화를 시작한 컴퓨터와 지금 설정이 달라요. 관리자에게 이전 컴퓨터에서 대화를 끝낸 뒤 설정을 확인하고 다시 시작해 달라고 알려 주세요. 종료가 확인될 때까지 연결을 유지해 주세요.";

pub const SOURCE: &str = "retained_input_notice";
pub const RESEND: &str = "retained.resend";

async fn enqueue_notice(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    body: &str,
    reason_code: &str,
    session_key: &str,
    resend: Option<&str>,
) -> Result<i64, String> {
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(body);
    enqueue_outbox_pg_with_persistent_identity(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            source: SOURCE,
            reason_code: Some(resend.map_or(reason_code, |_| RESEND)),
            session_key: Some(resend.unwrap_or(session_key)),
        },
        (Some(reason_code), Some(session_key)),
    )
    .await
    .map_err(|error| error.to_string())
}

type Lookup<'a> = Option<(&'a SharedData, Instant)>;

pub(crate) enum ResendInput {
    #[cfg(unix)]
    Queued(Box<PendingQueueItem>),
    Text(String),
    Discord,
}

#[cfg(unix)]
pub(crate) fn original(
    item: Option<PendingQueueItem>,
    channel: ChannelId,
    message: u64,
) -> (String, Option<ResendInput>) {
    use crate::services::cluster::attachment_transfer::uploads::Upload;
    let Some(mut item) = item else {
        return (String::new(), Some(ResendInput::Discord));
    };
    if item.channel_id.is_some_and(|c| c != channel.get()) {
        return (String::new(), None);
    }
    let discord = (!item.author_is_bot).then_some(ResendInput::Discord);
    let mut complete = true;
    if item.source_message_ids.len() > 1 {
        let merged = pending_queue_item_to_intervention(
            item.clone(),
            std::time::SystemTime::now(),
            std::time::Instant::now(),
        );
        let parts = merged.source_text_segments();
        if item.source_text_segments.is_empty() && item.text.split('\n').count() != parts.len() {
            return (String::new(), discord);
        }
        item.text = parts
            .into_iter()
            .find(|p| p.message_id.get() == message)
            .map(|p| p.text)
            .unwrap_or_default();
        item.pending_uploads.retain(|upload| {
            let owner = match upload {
                Upload::Local(_) => None,
                Upload::Bundle(b) => b.identity.user_msg_id.parse().ok(),
                Upload::Staged(b) => b.staged_attachment.user_msg_id.parse().ok(),
            };
            complete &= owner.is_some_and(|id| item.source_message_ids.contains(&id));
            owner == Some(message)
        });
    }
    let mut text = excerpt(&item.text);
    if text.is_empty() && (!item.pending_uploads.is_empty() || !complete) {
        text = "첨부 파일".into();
    }
    let input = if !complete || item.text.trim().is_empty() && item.pending_uploads.is_empty() {
        discord
    } else {
        (!item.author_is_bot).then(|| ResendInput::Queued(Box::new(item)))
    };
    (text, input)
}

pub(crate) fn excerpt(content: &str) -> String {
    use crate::services::chat::{session_notice::preview, tui_task_card::truncate_chars_ascii};
    let raw = crate::utils::redact::redact_known_secrets(content);
    let visible = raw.split("||").next().unwrap_or_default();
    let visible = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = preview(&truncate_chars_ascii(&visible, 72)).replace('@', "＠");
    crate::domain::outbound::intent::notice_links(&text, true).into_owned()
}

async fn original_detail(input: &Value, target: u64, lookup: Lookup<'_>) -> Option<String> {
    let (shared, until) = lookup?;
    let original = &input["original"];
    let id = input["identity"]["primary"]
        .as_u64()
        .filter(|id| is_real_discord_message_id_value(*id))?;
    if target == 0
        || Instant::now() >= until
        || original["channel_id"].as_u64().is_some_and(|c| c != target)
        || original["message_id"].as_u64().is_some_and(|m| m != id)
    {
        return None;
    }
    let channel = ChannelId::new(target);
    let (ports, http) = (shared.messenger(channel), &shared.http);
    let read = (ports.message)(http, (channel, MessageId::new(id)));
    let msg = timeout_at(until, read).await.ok()?.ok()?;
    if msg.channel_id != channel
        || msg.id.get() != id
        || original["author_is_bot"]
            .as_bool()
            .is_some_and(|bot| bot != msg.author_is_bot)
        || original["author_id"]
            .as_u64()
            .is_some_and(|a| a != msg.author_id.get())
    {
        return None;
    }
    let text = excerpt(&msg.content);
    let mut detail = String::new();
    if !text.is_empty() {
        detail = format!("\n원문: {text}");
    }
    let guild = match msg.guild_id {
        Some(guild) => Some(guild),
        None => match timeout_at(until, shared.channel(channel)).await {
            Ok(Ok(Some(info))) if info.id == channel => Some(info.guild_id),
            Ok(Ok(None)) => None,
            _ => return Some(detail),
        },
    };
    let guild = guild.map_or_else(|| "@me".to_owned(), |guild| guild.to_string());
    detail.push_str(&format!(
        "\n원본 메시지: <https://discord.com/channels/{guild}/{target}/{id}>"
    ));
    Some(detail)
}

fn resendable(entry: &Value) -> Option<u64> {
    let original = &entry["input"]["original"];
    let single = original["source_message_ids"]
        .as_array()
        .is_none_or(|ids| ids.len() <= 1);
    (single
        && entry["notice"]["kind"] == "retained_retry_required"
        && entry["disposition"] == "known_not_sent"
        && original["author_is_bot"] == false)
        .then(|| original["message_id"].as_u64())
        .flatten()
        .filter(|id| is_real_discord_message_id_value(*id))
}

pub(crate) async fn held(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    namespace: &str,
    input: &RetainedInput,
    shared: &SharedData,
) -> Result<i64, String> {
    let entry = serde_json::to_value(input).map_err(|error| error.to_string())?;
    let until = Instant::now() + std::time::Duration::from_secs(2);
    enqueue(
        pool,
        provider,
        channel,
        namespace,
        &entry,
        Some((shared, until)),
    )
    .await
}

pub async fn enqueue(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    namespace: &str,
    entry: &Value,
    lookup: Lookup<'_>,
) -> Result<i64, String> {
    let input = &entry["input"];
    let kind = entry["notice"]["kind"].as_str();
    let message_id = input["identity"]["primary"]
        .as_u64()
        .filter(|id| is_discord_key(*id));
    let bytes = if let Some(id) = message_id {
        serde_json::to_vec(&(channel, id, kind))
    } else {
        let stable = (&input["identity"], &input["attempt"]["nonce"], kind);
        serde_json::to_vec(&(provider, channel, namespace, stable))
    }
    .map_err(|error| error.to_string())?;
    let digest = Sha256::digest(bytes);
    let key = format!("retained:{digest:x}");
    let refused = kind == Some("readiness_unproven");
    let reason = &entry["reason"]["reason"];
    let mut body = match kind {
        _ if refused => "대화가 준비되지 않아 글을 전달하지 못했어요. 원문을 보관하지 않으니 새 글로 다시 보내 주세요.".to_owned(),
        _ if reason == "readiness_cap: first_screen_closed" => "확인 창이 닫혀 글을 전달하지 못했어요. 새 글로 다시 보내 주세요.".into(),
        _ if entry["disposition"] == "opaque_unsent" => "일부 글은 이미 접수돼 나머지를 보관했어요. 중복 실행을 막으려면 필요한 새 부분을 따로 보내 주세요.".into(),
        _ if reason == "readiness_cap: restricted_tools" => format!("{} 글은 보관했어요. 관리자에게 실행 방식을 확인한 뒤 다시 보내 주세요.", crate::services::agy_acp::RESTRICTED_TOOLS),
        _ if reason == "readiness_cap: auth_profile" => "선택한 AI의 계정 설정을 확인할 수 없어 글을 보관했어요. 계정 설정을 확인한 뒤 다시 보내 주세요.".into(),
        _ if reason == "readiness_cap: adapter_missing" => "공식 통신 프로그램이 없어서 글을 보관했어요. 설치한 뒤 다시 보내 주세요.".into(),
        _ if reason == "readiness_cap: node_required" => "공식 통신에 Node.js 22 이상이 필요해서 글을 보관했어요. 설치한 뒤 다시 보내 주세요.".into(),
        _ if reason == "readiness_cap: unsupported_provider" => "이 AI는 공식 통신을 지원하지 않아 글을 보관했어요. 지원하는 AI를 선택한 뒤 다시 보내 주세요.".into(),
        _ if reason == "readiness_cap: cli_missing" => "AI의 CLI를 찾지 못해 글을 보관했어요. 설치한 뒤 다시 보내 주세요.".into(),
        _ if reason == "readiness_cap: cli_version" => "AI의 CLI 버전이 공식 통신 요구 사항에 맞지 않아 글을 보관했어요. 업데이트한 뒤 다시 보내 주세요.".into(),
        _ if reason == "readiness_cap: setup_failed" => "AI가 켜지지 않아 글을 보관했어요. 새 글을 쓰거나 다시 보내면 보관한 글부터 다시 시도해요.".into(),
        Some("retained_retry_required") if reason == "start_rejected: hosted_session_unconfigured" => format!("{HOST_CHANGE} 원문은 보관했어요. 재시작 후 다시 보내 주세요."),
        Some("retained_retry_required") if reason == "start_rejected: host_unconfigured" => "대화를 시작할 컴퓨터가 설정되지 않았어요. 글을 전달하지 못해 원문을 보관했어요. 설정을 확인한 뒤 다시 보내 주세요.".into(),
        Some("retained_retry_required") if reason.as_str().is_some_and(|why| why.starts_with("readiness_cap: ")) => "대화 준비 시간이 초과됐어요. 글을 전달하지 못해 원문을 보관했어요. 준비가 끝나면 다시 보내 주세요.".into(),
        Some("retained_retry_required") => "글을 전달하지 못해 원문을 보관했어요. 필요하면 다시 보내 주세요.".into(),
        _ => format!("{UNCONFIRMED_NOTICE} 원문은 보관했어요. {NO_AUTO_RESEND} 결과를 먼저 확인해 주세요."),
    };
    let reason_code = if refused {
        "refused.readiness_unproven"
    } else {
        "retained.unconfirmed"
    };
    let resend = resendable(entry).map(|id| {
        let claim = u64::from_be_bytes(digest[..8].try_into().expect("digest prefix"));
        format!("{RESEND}:{id}:claim-{claim}")
    });
    if let Some(detail) = original_detail(input, channel, lookup).await {
        body.push_str(&detail);
    }
    enqueue_notice(
        pool,
        provider,
        channel,
        &body,
        reason_code,
        &key,
        resend.as_deref(),
    )
    .await
}

#[cfg(unix)]
pub async fn provider_exit(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    nonce: &str,
    body: &str,
) -> Result<i64, String> {
    let key = format!("provider-exit:{nonce}");
    enqueue_notice(pool, provider, channel, body, "provider.exit", &key, None).await
}

#[cfg(unix)]
pub async fn pending_unproven(
    pool: &sqlx::PgPool,
    channel: u64,
    nonce: &str,
) -> Result<i64, String> {
    let key = format!("pending-unproven:{channel}:{nonce}");
    let body = "대화 상태를 확인하는 동안 글을 보관해요. 확인되면 자동으로 이어가요. 따로 하실 일은 없어요.";
    enqueue_notice(
        pool,
        "claude",
        channel,
        body,
        "pending.unproven",
        &key,
        None,
    )
    .await
}

#[cfg(any(test, feature = "test-support"))]
pub fn is_non_turn(text: &str) -> bool {
    super::super::turn_admission::has_non_turn_provenance(text)
}

#[cfg(all(test, unix))]
#[path = "retained_notice_tests.rs"]
mod tests;
