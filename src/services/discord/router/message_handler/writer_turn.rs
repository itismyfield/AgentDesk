use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::inflight::InflightTurnState;
#[cfg(unix)]
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion;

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
        let started = shared.turn_start_times.get(&channel_id).map(|entry| *entry);
        tokio::spawn(async move {
            let submitted = producer.await.unwrap_or(false);
            let mut selector = None;
            let mut usage = crate::db::turns::TurnTokenUsage::default();
            let mut body = String::new();
            if submitted && !primary {
                for message in rx.try_iter() {
                    match message {
                        StreamMessage::Init { session_id, .. } if !session_id.trim().is_empty() => {
                            selector = Some(session_id)
                        }
                        StreamMessage::Done { session_id, result }
                        | StreamMessage::ClaudeTuiTerminalDone {
                            session_id, result, ..
                        }
                        | StreamMessage::CodexTuiTerminalDone {
                            session_id, result, ..
                        } => {
                            if let Some(id) = session_id.filter(|id| !id.trim().is_empty()) {
                                selector = Some(id);
                            }
                            body = result;
                        }
                        StreamMessage::StatusUpdate {
                            input_tokens,
                            cache_create_tokens,
                            cache_read_tokens,
                            output_tokens,
                            ..
                        } => {
                            usage.input_tokens = input_tokens.unwrap_or(usage.input_tokens);
                            usage.cache_create_tokens =
                                cache_create_tokens.unwrap_or(usage.cache_create_tokens);
                            usage.cache_read_tokens =
                                cache_read_tokens.unwrap_or(usage.cache_read_tokens);
                            usage.output_tokens = output_tokens.unwrap_or(usage.output_tokens);
                        }
                        _ => {}
                    }
                }
            }
            drop(rx);
            let unwind = !submitted
                && (!primary || !cancel_token.native_stop.receipt_sink().may_have_written());
            if submitted && !primary {
                use crate::services::discord::mailbox_finish::{
                    MailboxLookup, mailbox_finish_judged_turn,
                };
                use crate::services::turn_orchestrator::TokenFinish;
                #[cfg(unix)]
                if !inflight_state.routine_presentation.isolated_run()
                    && inflight_state.replay_receipt_id.is_none()
                    && !inflight_state.replay_rerun_blocked()
                    && cancel_token.replay_attempt().is_none()
                    && let Some(mailbox) = shared.mailbox_peek(channel_id)
                    && let Ok(Some(current)) = mailbox.cancel_token().await
                    && Arc::ptr_eq(&current, &cancel_token)
                    && !crate::services::provider::cancel_requested(Some(&cancel_token))
                {
                    native_completion::finish_unowned(
                        &shared,
                        &inflight_state,
                        selector.as_deref(),
                        selector_generation,
                        launched,
                        usage,
                        &body,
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
            } else if unwind {
                crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                    &shared,
                    channel_id,
                    &cancel_token,
                )
                .await;
            }
            if (submitted && !primary) || unwind {
                shared
                    .turn_start_times
                    .remove_if(&channel_id, |_, current| Some(*current) == started);
                #[cfg(unix)]
                native_completion::post_terminal_idle(&shared, &inflight_state, usage).await;
            }
            if !submitted {
                return Err("provider submission failed".to_string());
            }
            #[cfg(unix)]
            if primary && wait_for_completion {
                let mailbox = shared.mailbox(channel_id);
                super::turn_lifecycle::token_released(&shared, channel_id, &mailbox, &cancel_token)
                    .await?;
            }
            Ok::<_, String>(())
        })
    }
}
