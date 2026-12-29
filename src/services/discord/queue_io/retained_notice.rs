use crate::domain::ids::{ChannelId, MessageId};
use crate::services::discord::SharedData;
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
};
use crate::services::tui_input::input_key::{is_discord_key, is_real_discord_message_id_value};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

pub const HOST_CHANGE: &str = "기존 세션의 호스트와 현재 설정이 달라 입력을 전달하지 못했습니다. 관리자에게 이전 호스트에서 세션을 종료하고 필요하면 호스트 설정을 변경한 뒤 서버를 재시작해 달라고 요청해 주세요. 서버가 종료를 확인할 때까지 이전 호스트에 연결할 수 있어야 합니다.";

async fn enqueue_notice(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    body: &str,
    reason_code: &str,
    session_key: &str,
) -> Result<i64, String> {
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(body);
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            source: "retained_input_notice",
            reason_code: Some(reason_code),
            session_key: Some(session_key),
        },
    )
    .await
    .map_err(|error| error.to_string())
}

type Lookup<'a> = Option<(&'a SharedData, Instant)>;

async fn original_detail(input: &Value, target: u64, lookup: Lookup<'_>) -> Option<String> {
    use crate::services::discord::{session_notice::preview, tui_task_card::truncate_chars_ascii};
    let (shared, until) = lookup?;
    let original = &input["original"];
    let id = input["identity"]["primary"]
        .as_u64()
        .filter(|id| is_real_discord_message_id_value(*id))?;
    if target == 0
        || Instant::now() >= until
        || original["author_is_bot"] == true
        || original["channel_id"].as_u64().is_some_and(|c| c != target)
        || original["message_id"].as_u64().is_some_and(|m| m != id)
    {
        return None;
    }
    let channel = ChannelId::new(target);
    let (ports, http) = (&shared.runtime_ports, &shared.http);
    let read = (ports.message)(http, (channel, MessageId::new(id)));
    let msg = timeout_at(until, read).await.ok()?.ok()?;
    if msg.channel_id != channel
        || msg.id.get() != id
        || msg.author_is_bot
        || original["author_id"]
            .as_u64()
            .is_some_and(|a| a != msg.author_id.get())
    {
        return None;
    }
    let raw = crate::utils::redact::redact_known_secrets(&msg.content);
    let visible = raw.split("||").next()?;
    let visible = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = preview(&truncate_chars_ascii(&visible, 72)).replace('@', "＠");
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
    let key = format!("retained:{:x}", Sha256::digest(bytes));
    let refused = kind == Some("readiness_unproven");
    let host_change;
    let body = match kind {
        _ if refused => {
            "⚠️ 세션이 끝내 준비되지 않아 이 입력은 전달하지 못했습니다. 원문은 보관하지 않으며 자동으로 다시 보내지 않습니다. 필요하면 같은 내용을 새 메시지로 보내 주세요."
        }
        _ if entry["reason"]["reason"] == "readiness_cap: first_screen_closed" => {
            "Claude 확인 창이 닫혀 이 글을 전달하지 못했어요. 다시 보내려면 새 글로 올려 주세요."
        }
        _ if entry["disposition"] == "opaque_unsent" => {
            "⚠️ 일부 출처가 이미 접수되어 이 묶음은 추가로 전달하지 않고 보관했습니다. 다음 입력은 계속 처리합니다. 필요한 새 부분을 따로 보내 주세요. 전체를 다시 보내면 중복 실행될 수 있습니다."
        }
        Some("retained_retry_required")
            if entry["reason"]["reason"] == "start_rejected: hosted_session_unconfigured" =>
        {
            host_change =
                format!("⚠️ {HOST_CHANGE} 원문은 보관했습니다. 재시작 후 다시 보내 주세요.");
            host_change.as_str()
        }
        Some("retained_retry_required") => {
            "⚠️ 이 입력은 전달되지 않은 것을 확인해 원문을 보관했습니다. 필요하면 같은 내용을 다시 보내 주세요."
        }
        _ => {
            "⚠️ 이 입력은 전달 여부를 확인하지 못해 원문을 보관했습니다. 다음 입력은 계속 처리합니다. 자동으로 다시 보내지 않습니다. 같은 내용을 새 메시지로 보내면 중복 실행될 수 있습니다."
        }
    };
    let reason_code = if refused {
        "refused.readiness_unproven"
    } else {
        "retained.unconfirmed"
    };
    let detail = original_detail(input, channel, lookup).await;
    let body = format!("{body}{}", detail.unwrap_or_default());
    enqueue_notice(pool, provider, channel, &body, reason_code, &key).await
}

#[cfg(unix)]
pub async fn provider_exit(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    nonce: &str,
) -> Result<i64, String> {
    let key = format!("provider-exit:{nonce}");
    let body = "⚠️ 공급자 프로세스가 종료되어 진행 중이던 응답이 끝났습니다. 이어서 진행하려면 새 메시지를 보내 주세요.";
    enqueue_notice(pool, provider, channel, body, "provider.exit", &key).await
}

#[cfg(unix)]
pub async fn pending_unproven(
    pool: &sqlx::PgPool,
    channel: u64,
    nonce: &str,
) -> Result<i64, String> {
    let key = format!("pending-unproven:{channel}:{nonce}");
    let body = "⚠️ Claude 세션의 시작 또는 종료를 확인하지 못해 입력을 대기열에 보관하고 있습니다. 상태가 확인되면 자동으로 이어집니다.";
    enqueue_notice(pool, "claude", channel, body, "pending.unproven", &key).await
}

#[cfg(any(test, feature = "test-support"))]
pub fn is_non_turn(text: &str) -> bool {
    super::super::turn_admission::has_non_turn_provenance(text)
}

#[cfg(all(test, unix))]
#[path = "retained_notice_tests.rs"]
mod tests;
