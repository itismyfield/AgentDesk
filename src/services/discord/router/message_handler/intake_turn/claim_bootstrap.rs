use super::*;

pub(super) async fn bootstrap_claimed_turn(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    started: bool,
    channel_id: ChannelId,
    user_msg_id: MessageId,
) {
    if started && let Some(pool) = shared.pg_pool.as_ref().cloned() {
        let recap =
            crate::logging::intake_stage::Span::start(user_msg_id.get(), "claim_idle_recap_pg");
        crate::services::discord::session_idle_cleanup::spawn_clear_captured_idle_recap_for_channel(
            http.clone(), pool, channel_id.get(),
        ).await;
        recap.finish("checked");
    }
}
