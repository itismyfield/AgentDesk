//! Durable retention, and a refusal for good, each project one immutable, non-turn event into
//! the existing outbox.
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
};
use sha2::{Digest, Sha256};

pub async fn enqueue(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    namespace: &str,
    identity: &serde_json::Value,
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
        Some("retained_retry_required") => {
            "⚠️ 이 입력은 전달되지 않은 것을 확인해 원문을 보관했습니다. 다음 입력은 계속 처리합니다. 필요하면 같은 내용을 다시 보내 주세요."
        }
        _ => {
            "⚠️ 이 입력은 전달 여부를 확인하지 못해 원문을 보관했습니다. 다음 입력은 계속 처리합니다. 자동으로 다시 보내지 않습니다. 같은 내용을 새 메시지로 보내면 중복 실행될 수 있습니다."
        }
    };
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(body);
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            source: "retained_input_notice",
            reason_code: Some(match refused {
                true => "refused.readiness_unproven",
                false => "retained.unconfirmed",
            }),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// The one notice an original owes when its input was pasted beside a draft C-s could not park;
/// keyed by the original's sources, so a retry of the same original posts nothing more.
pub async fn draft_unproven(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    sources: &[String],
) -> Result<i64, String> {
    let stable = serde_json::to_vec(&(provider, channel, sources)).map_err(|e| e.to_string())?;
    let key = format!("draft-unproven:{:x}", Sha256::digest(stable));
    let body = "⚠️ 입력을 전달했지만 작성 중이던 초안은 보존 여부를 확인하지 못했습니다.";
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(body);
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            // The owner's input-notice source; the reason code tells this notice apart.
            source: "retained_input_notice",
            reason_code: Some("draft.unproven"),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// The one notice a carried turn closed without proof its input ran owes; keyed by that turn, so
/// a repeat close of the same row posts nothing more.
pub async fn carried_unverified_closed(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    (turn, nonce): (u64, Option<&str>),
) -> Result<i64, String> {
    let stable =
        serde_json::to_vec(&(provider, channel, turn, nonce)).map_err(|e| e.to_string())?;
    let key = format!("carried-unverified:{:x}", Sha256::digest(stable));
    let body = "⚠️ 재시작 전에 받은 입력이 처리됐는지 확인하지 못한 채 그 턴을 닫았습니다. 다음 입력은 계속 처리합니다. 답을 받지 못했다면 같은 내용을 다시 보내 주세요.";
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(body);
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            source: "retained_input_notice",
            reason_code: Some("carried.unverified_closed"),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// The one notice an input hold owes, keyed by the hold; its one text serves a hold that stays
/// and one released unconfirmed, since a hold never posts a second row.
pub async fn input_hold(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    (nonce, hold): (&str, &str),
) -> Result<i64, String> {
    let key = format!("input-hold:{nonce}:{hold}");
    let body = "⚠️ 앞선 입력이 입력창에 남아 있거나 전달 여부를 확인하지 못해 다음 메시지가 기다리고 있습니다. 입력창이 비거나 다시 읽히면 자동으로 이어집니다. 앞선 입력은 전달되지 않았을 수 있고 자동으로 다시 보내지 않습니다. 이어진 뒤에도 앞선 입력에 응답이 없으면 그 내용을 다시 보내 주세요.";
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(body);
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            source: "retained_input_notice",
            reason_code: Some("input.hold"),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|e| e.to_string())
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
pub fn hold_bound_excerpt(text: &str) -> String {
    let excerpt: String = text
        .trim()
        .chars()
        .take(40)
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    let excerpt = excerpt.trim().replace("<@", "<\u{200b}@");
    if excerpt.is_empty() {
        "본문 없음".into()
    } else {
        excerpt
    }
}

#[cfg(unix)]
pub async fn hold_bound(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    message_id: u64,
    excerpt: &str,
    waiting_reason: Option<&str>,
) -> Result<i64, String> {
    let (kind, reason_code, body) = match waiting_reason {
        Some(reason) => (
            "waiting",
            "hold_bound.waiting",
            format!(
                "⏱️ 이 입력(「{excerpt}」)은 3분 넘게 보류 중입니다(사유: {reason}). 상태가 풀리면 전달합니다."
            ),
        ),
        None => (
            "released",
            "hold_bound.released",
            format!(
                "⏱️ 이 입력(「{excerpt}」)은 앞 턴 기록이 정리되지 않아 3분 넘게 보류됐습니다. 세션이 입력 대기 상태임을 확인하고 남은 턴 기록을 정리한 뒤 전달합니다."
            ),
        ),
    };
    let key = format!("hold_bound:{channel}:{message_id}:{kind}");
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&body);
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: provider,
            source: "retained_input_notice",
            reason_code: Some(reason_code),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(unix)]
pub async fn pending_unproven(
    pool: &sqlx::PgPool,
    channel: u64,
    nonce: &str,
) -> Result<i64, String> {
    let target = format!("channel:{channel}");
    let key = format!("pending-unproven:{channel}:{nonce}");
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
        "⚠️ Claude 세션의 시작 또는 종료를 확인하지 못해 입력을 대기열에 보관하고 있습니다. 상태가 확인되면 자동으로 이어집니다.",
    );
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &target,
            content: &text,
            bot: "claude",
            source: "retained_input_notice",
            reason_code: Some("pending.unproven"),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(any(test, feature = "test-support"))]
pub fn is_non_turn(text: &str) -> bool {
    super::super::dispatch_policy::has_non_turn_provenance(text)
        && !super::super::dispatch_policy::should_process_allowed_bot_turn_text(text)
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
