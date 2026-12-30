use crate::db::session_transcripts::record_terminal_clear;
use crate::services::tui_prompt_dedupe::binding_events;
use sqlx::PgPool;

pub(in crate::services::chat) async fn sync(pool: &PgPool, channel: u64) -> anyhow::Result<()> {
    if let Some(at) = binding_events::latest_clear(channel)? {
        record_terminal_clear(pool, channel, at).await?;
    }
    Ok(())
}

pub(in crate::services::chat) async fn prepare(pool: &PgPool, id: u64) -> anyhow::Result<bool> {
    sync(pool, id).await?;
    super::super::shared_state::HistoryFloor::prepare_without_message(Some(pool), id).await
}

pub(super) fn listen(name: String, connection: impl Fn() -> Option<PgPool> + Send + 'static) {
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
                && let Err(error) = record_terminal_clear(&pool, channel, at).await
            {
                tracing::warn!(channel, %error, "terminal clear will be retried on input");
            }
        }
    });
}
