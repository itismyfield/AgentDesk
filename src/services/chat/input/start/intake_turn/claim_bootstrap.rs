use super::*;

pub async fn bootstrap_claimed_turn<F>(
    shared: &Arc<SharedData>,
    started: bool,
    channel_id: ChannelId,
    user_msg_id: MessageId,
    delete: impl FnOnce(u64, u64) -> F + Send + 'static,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if started && let Some(pool) = shared.pg_pool.as_ref().cloned() {
        let recap =
            crate::logging::intake_stage::Span::start(user_msg_id.get(), "claim_idle_recap_pg");
        crate::services::chat::session_idle_cleanup::spawn_clear_captured_idle_recap_for_channel(
            pool,
            channel_id.get(),
            delete,
        )
        .await;
        recap.finish("checked");
    }
}
