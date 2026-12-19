use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::inflight::InflightTurnState;

pub(super) fn owns(provider: &ProviderKind, channel: ChannelId) -> bool {
    matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        && crate::services::tui_o::cutover::owns_output(channel.get())
}

pub(super) struct WriterTurn {
    primary: bool,
    selector_generation: Option<u64>,
    launched: chrono::DateTime<chrono::Utc>,
}

impl WriterTurn {
    pub(super) fn new(primary: bool, selector_generation: Option<u64>) -> Self {
        Self {
            primary,
            selector_generation,
            launched: chrono::Utc::now(),
        }
    }

    pub(super) fn finish(
        self,
        shared: Arc<SharedData>,
        cancel_token: Arc<CancelToken>,
        inflight_state: InflightTurnState,
        rx: mpsc::Receiver<StreamMessage>,
        producer: tokio::task::JoinHandle<bool>,
        wait_for_completion: bool,
    ) -> tokio::task::JoinHandle<Result<(), String>> {
        let Self {
            primary,
            selector_generation,
            launched,
        } = self;
        let channel_id = ChannelId::new(inflight_state.channel_id);
        tokio::spawn(async move {
            let submitted = producer.await.unwrap_or(false);
            #[cfg(unix)]
            let selector = if submitted && !primary {
                rx.try_iter()
                    .filter_map(|message| match message {
                        StreamMessage::Init { session_id, .. }
                        | StreamMessage::Done {
                            session_id: Some(session_id),
                            ..
                        }
                        | StreamMessage::ClaudeTuiTerminalDone {
                            session_id: Some(session_id),
                            ..
                        }
                        | StreamMessage::CodexTuiTerminalDone {
                            session_id: Some(session_id),
                            ..
                        } if !session_id.trim().is_empty() => Some(session_id),
                        _ => None,
                    })
                    .last()
            } else {
                None
            };
            drop(rx);
            if submitted && !primary {
                use crate::services::discord::mailbox_finish::{
                    MailboxLookup, mailbox_finish_judged_turn,
                };
                use crate::services::turn_orchestrator::TokenFinish;
                #[cfg(unix)]
                if let Some(session) = selector
                    && !inflight_state.routine_presentation.isolated_run()
                    && inflight_state.replay_receipt_id.is_none()
                    && !inflight_state.replay_rerun_blocked()
                    && cancel_token.replay_attempt().is_none()
                    && let Some(mailbox) = shared.mailbox_peek(channel_id)
                    && let Ok(Some(current)) = mailbox.cancel_token().await
                    && Arc::ptr_eq(&current, &cancel_token)
                    && !crate::services::provider::cancel_requested(Some(&cancel_token))
                {
                    use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion;
                    native_completion::record_selector(
                        &shared,
                        &inflight_state,
                        &session,
                        selector_generation,
                        launched,
                    )
                    .await;
                }
                if let TokenFinish::Finished(result) = mailbox_finish_judged_turn(
                    &shared,
                    &shared.provider,
                    channel_id,
                    Some(&cancel_token),
                    MailboxLookup::Peek,
                )
                .await
                {
                    if let Some(removed) = result.removed_token {
                        removed.mark_completion_cleanup();
                    }
                    crate::services::discord::saturating_decrement_global_active(&shared);
                    if result.has_pending {
                        crate::services::discord::schedule_deferred_idle_queue_kickoff(
                            shared.clone(),
                            shared.provider.clone(),
                            channel_id,
                            "writer_completed",
                        );
                    }
                }
            } else if !submitted
                && (!primary || !cancel_token.native_stop.receipt_sink().may_have_written())
            {
                crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                    &shared,
                    channel_id,
                    &cancel_token,
                )
                .await;
            }
            if !submitted {
                return Err("provider submission failed".to_string());
            }
            #[cfg(unix)]
            if primary && wait_for_completion {
                let mailbox = shared.mailbox(channel_id);
                super::provider_dispatch::start_failure::token_released(
                    &shared,
                    channel_id,
                    &mailbox,
                    &cancel_token,
                )
                .await?;
            }
            Ok::<_, String>(())
        })
    }
}
