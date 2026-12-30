pub(in crate::services::chat) async fn sync(
    pool: &sqlx::PgPool,
    channel: u64,
) -> anyhow::Result<()> {
    use crate::services::tui_prompt_dedupe::binding_events;
    if let Some(at) = binding_events::latest_clear(channel)? {
        crate::db::session_transcripts::record_terminal_clear(pool, channel, at).await?;
    }
    Ok(())
}

pub(super) fn listen(name: String, connection: impl Fn() -> Option<sqlx::PgPool> + Send + 'static) {
    use crate::services::tui_prompt_dedupe::binding_events;
    use tokio::sync::broadcast::error::RecvError;
    let mut events = binding_events::subscribe_clears();
    super::super::task_supervisor::spawn_observed("terminal_clear", async move {
        loop {
            let (source, channel, at) = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "terminal clears will be recovered on input");
                    continue;
                }
            };
            let Some(pool) = connection() else {
                break;
            };
            if source == name
                && let Err(error) =
                    crate::db::session_transcripts::record_terminal_clear(&pool, channel, at).await
            {
                tracing::warn!(channel, %error, "terminal clear will be retried on input");
            }
        }
    });
}
