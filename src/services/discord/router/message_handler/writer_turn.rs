use super::*;
use crate::services::agent_protocol::StreamMessage;
#[cfg(unix)]
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion;

pub fn owns(provider: &ProviderKind, channel: ChannelId) -> bool {
    !crate::services::session_host::surface_policy::uses_relay(provider, channel.get())
        && matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        && crate::services::tui_o::cutover::owns_output(channel.get())
}

pub fn finish(
    shared: Arc<SharedData>,
    cancel_token: Arc<CancelToken>,
    turn: ExecutionContext,
    rx: mpsc::Receiver<StreamMessage>,
    producer: tokio::task::JoinHandle<bool>,
    wait_for_completion: bool,
) -> tokio::task::JoinHandle<Result<(), String>> {
    let channel_id = ChannelId::new(turn.channel_id);
    tokio::spawn(async move {
        let submitted = producer.await.unwrap_or(false);
        drop(rx);
        if !submitted {
            if !cancel_token.native_stop.first_key().may_have_written() {
                crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                    &shared,
                    channel_id,
                    &cancel_token,
                )
                .await;
                #[cfg(unix)]
                native_completion::post_terminal_idle(&shared, &turn, Default::default()).await;
            }
            return Err("provider submission failed".to_string());
        }
        #[cfg(unix)]
        if wait_for_completion {
            let mailbox = shared.mailbox(channel_id);
            super::turn_lifecycle::token_released(&shared, channel_id, &mailbox, &cancel_token)
                .await?;
        }
        Ok(())
    })
}
