#[cfg(unix)]
pub fn withdrawal_notice_expired(message_id: u64, now_ms: i64) -> bool {
    use crate::db::session_transcripts::discord_message_started_at_millis;
    use crate::domain::human_input::is_real_discord_message_id_value;
    use crate::domain::ids::MessageId;

    is_real_discord_message_id_value(message_id)
        && discord_message_started_at_millis(Some(MessageId::new(message_id)))
            .is_some_and(|created_ms| now_ms.saturating_sub(created_ms) > 86_400_000)
}

#[cfg(unix)]
#[path = "native_supply.rs"]
pub mod native_supply;
#[path = "writer_completion.rs"]
pub mod writer_completion;
