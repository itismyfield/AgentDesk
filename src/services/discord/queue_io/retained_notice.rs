//! Durable retention, and a refusal for good, each project one immutable, non-turn event into
//! the existing outbox.
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
};
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{Channel, ChannelId, Http, MessageId};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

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

type Lookup<'a> = Option<(&'a Http, Instant)>;

async fn original_detail(input: &Value, target: u64, lookup: Lookup<'_>) -> Option<String> {
    use crate::services::discord::{session_notice::preview, tui_task_card::truncate_chars_ascii};
    use crate::services::tui_input::input_key::is_real_discord_message_id_value;
    let (http, until) = lookup?;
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
    let read = admitted(channel.message(http, MessageId::new(id)));
    let msg = timeout_at(until, read).await.ok()?.ok()?;
    if msg.channel_id != channel
        || msg.id.get() != id
        || msg.author.bot
        || original["author_id"]
            .as_u64()
            .is_some_and(|a| a != msg.author.id.get())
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
        None => match timeout_at(until, admitted(channel.to_channel(http))).await {
            Ok(Ok(Channel::Guild(c))) if c.id == channel => Some(c.guild_id),
            Ok(Ok(Channel::Private(c))) if c.id == channel => None,
            _ => return Some(detail),
        },
    };
    detail.push_str(&format!("\n원본 메시지: <{}>", msg.id.link(channel, guild)));
    Some(detail)
}

pub async fn enqueue(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    namespace: &str,
    identity: &serde_json::Value,
    lookup: Lookup<'_>,
) -> Result<i64, String> {
    let stable = (
        &identity["input"]["identity"],
        &identity["input"]["attempt"]["nonce"],
        &identity["notice"]["kind"],
    );
    let key = format!(
        "retained:{:x}",
        Sha256::digest(
            serde_json::to_vec(&(provider, channel, namespace, stable))
                .map_err(|error| error.to_string())?
        )
    );
    // A proven-unsent original asks for a resend; only a true ambiguity warns of a duplicate.
    // A batch some of whose sources were already taken asks only for its new part.
    // An input refused for good says why it ended and that nothing of it was kept.
    let kind = identity["notice"]["kind"].as_str();
    let refused = kind == Some("readiness_unproven");
    let body = match kind {
        _ if refused => {
            "⚠️ 이 입력은 세션이 입력을 받을 준비가 됐다는 증거를 확보하지 못해 전달하지 않고 종료했습니다. 원문은 보관하지 않으며 자동으로 다시 보내지 않습니다. 다음 입력은 계속 처리합니다. 필요하면 같은 내용을 새 메시지로 보내 주세요."
        }
        _ if identity["disposition"] == "opaque_unsent" => {
            "⚠️ 일부 출처가 이미 접수되어 이 묶음은 추가로 전달하지 않고 보관했습니다. 다음 입력은 계속 처리합니다. 필요한 새 부분을 따로 보내 주세요. 전체를 다시 보내면 중복 실행될 수 있습니다."
        }
        Some(crate::services::turn_orchestrator::queued_head::v2_types::RESTART_KEYED_NOTICE) => {
            "⚠️ 재시작 시 이 입력의 전달 여부를 확인하지 못해 원문을 보관했습니다. 중복 실행을 막기 위해 자동으로 다시 보내지 않습니다. 같은 내용을 새 메시지로 보내면 중복 실행될 수 있습니다."
        }
        Some("retained_retry_required") => {
            "⚠️ 이 입력은 전달되지 않은 것을 확인해 원문을 보관했습니다. 다음 입력은 계속 처리합니다. 필요하면 같은 내용을 다시 보내 주세요."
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
    let detail = original_detail(&identity["input"], channel, lookup).await;
    let body = format!("{body}{}", detail.unwrap_or_default());
    enqueue_notice(pool, provider, channel, &body, reason_code, &key).await
}

/// The one retention notice for this hold, keyed by execution and hold ID.
pub async fn input_hold(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    (nonce, hold): (&str, &str),
) -> Result<i64, String> {
    let key = format!("input-hold:{nonce}:{hold}");
    let body = "⚠️ 앞선 입력의 전달 기록을 확인하지 못해 미전달로 처리했습니다. 자동으로 다시 보내지 않습니다. 다음 입력은 계속 처리합니다. 필요하면 앞선 내용을 새 메시지로 보내 주세요.";
    enqueue_notice(pool, provider, channel, body, "input.hold", &key).await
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
pub fn hold_bound_notice_dir(provider: &str, token_hash: &str) -> Option<std::path::PathBuf> {
    Some(
        crate::services::discord::runtime_store::runtime_root()?
            .join("discord_hold_bound_notices")
            .join(provider)
            .join(token_hash),
    )
}

#[cfg(unix)]
pub fn confirm_native_hold_bound(token_hash: &str, id: uuid::Uuid) -> Result<(), String> {
    use crate::services::discord::runtime_store::{self, durable_publish::sync_moved};

    let dir =
        hold_bound_notice_dir("claude", token_hash).ok_or("hold bound notice root unavailable")?;
    let pending = dir.join(format!("{id}.pending"));
    if pending
        .with_extension("released")
        .try_exists()
        .map_err(|error| error.to_string())?
    {
        return Ok(());
    }
    let receipt = pending.with_extension("json");
    let root = runtime_store::runtime_root().ok_or("hold bound notice root unavailable")?;
    match std::fs::rename(&pending, &receipt) {
        Ok(()) => {
            sync_moved(&root, &pending, &receipt);
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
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

#[test]
fn retained_notice_provenance_prevents_allowed_bot_turn_admission() {
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
        "retained original",
    );
    assert!(is_non_turn(&text));
}

#[cfg(all(test, unix))]
#[path = "retained_notice_tests.rs"]
mod tests;
