use super::*;

/// Record the claimed request anchor and clear its previously stored idle card.
pub(super) async fn bootstrap_claimed_turn(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    started: bool,
    channel_id: ChannelId,
    user_msg_id: MessageId,
) {
    // #3811: record the original-request anchor (the real Discord user_msg_id)
    // ONLY once THIS message won the mailbox claim (`started == true`) and the
    // caller's stale-dispatch guard passed. A message that merely QUEUES behind
    // an active turn (`started == false`) must NOT touch that active turn's
    // anchor — it records its own anchor when later dequeued/promoted and
    // re-enters intake with `started == true`. Internal ids back no real
    // Discord message → `None` (no fake link).
    if started {
        let anchor =
            crate::logging::intake_stage::Span::start(user_msg_id.get(), "claim_anchor_http");
        shared
            .ui
            .placeholder_live_events
            .resolve_turn_request_anchor(
                http,
                channel_id,
                (!crate::services::discord::is_internal_message_id(user_msg_id))
                    .then(|| user_msg_id.get()),
            )
            .await;
        anchor.finish("checked");
    }

    if started && let Some(pool) = shared.pg_pool.as_ref().cloned() {
        let recap =
            crate::logging::intake_stage::Span::start(user_msg_id.get(), "claim_idle_recap_pg");
        crate::services::discord::session_idle_cleanup::spawn_clear_captured_idle_recap_for_channel(
            http.clone(), pool, channel_id.get(),
        ).await;
        recap.finish("checked");
    }
}
