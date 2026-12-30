use crate::domain::bot_role::UtilityBotRole;

use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
use crate::services::message_outbox::source_registry::IMESSAGE_INPUT_NOTICE_SOURCE;
use crate::services::message_outbox::{self, OutboxMessage};
use sqlx::PgPool;

pub(super) fn notice_line(source: Option<&str>, text: &str) -> Option<String> {
    if source.map(str::trim) != Some("imessage") {
        return None;
    }
    let text = format!("iMessage: {text}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(crate::services::chat::session_notice::input_notice::input_notice_line(&text))
}

pub(super) fn not_echoed(line: Option<&str>, channel: u64, identity: &str, status: &str) {
    if line.is_some() {
        tracing::info!(
            reason = "imessage_input_not_echoed",
            status,
            channel,
            identity,
            "iMessage input was not echoed"
        );
    }
}

pub(super) async fn echo(pool: &PgPool, channel: u64, identity: &str, line: Option<&str>) {
    let Some(line) = line else { return };
    #[cfg(all(test, unix))]
    let _ = super::imessage_input_notice_tests::ENQUEUE_ATTEMPTS
        .try_with(|calls| calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let target = format!("channel:{channel}");
    let key = format!("imessage_input_notice:{channel}:{identity}");
    let message = OutboxMessage {
        target: &target,
        content: line,
        bot: UtilityBotRole::Notify.alias(),
        source: IMESSAGE_INPUT_NOTICE_SOURCE,
        reason_code: Some("imessage_input_notice"),
        session_key: Some(&key),
    };
    if let Err(error) =
        message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(pool, message).await
    {
        tracing::warn!(reason = "imessage_input_not_echoed", status = "enqueue_failed", channel, identity, %error, "iMessage input echo enqueue failed");
    }
}

pub(super) async fn delivered(
    pool: &PgPool,
    channel: u64,
    identity: &str,
    line: Option<&str>,
    result: Result<HumanInputDelivery, HumanInputError>,
) -> Result<HumanInputDelivery, HumanInputError> {
    match &result {
        Ok(_) => echo(pool, channel, identity, line).await,
        Err(_) => not_echoed(line, channel, identity, "backend_error"),
    }
    result
}
