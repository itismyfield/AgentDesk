use super::*;

pub(in crate::services::turn_orchestrator) fn answer_close_if_idle(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    msg: ChannelMailboxMsg,
) {
    let ChannelMailboxMsg::CloseIfIdle { purge, reply } = msg else {
        unreachable!("only CloseIfIdle reaches its reply handler");
    };
    let outcome = purge.registry.unlink_idle_handle(
        channel_id,
        &purge.handle,
        purge.turn_finished.as_ref(),
        Some(state),
        purge.expected_claim,
    );
    let _ = reply.send(outcome);
}
