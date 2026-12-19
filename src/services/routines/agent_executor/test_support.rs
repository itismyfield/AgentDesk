pub async fn assert_assistant_transcript(
    pool: &sqlx::PgPool,
    turn: &str,
    channel: &str,
    session: &str,
    provider: &str,
    messages: Option<(&str, &str)>,
) {
    let stored: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT channel_id, session_key, provider, user_message, assistant_message FROM session_transcripts WHERE turn_id=$1",
    )
    .bind(turn)
    .fetch_optional(pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        messages.map(|(user, assistant)| (
            channel.into(),
            session.into(),
            provider.into(),
            user.into(),
            assistant.into()
        ))
    );
}
