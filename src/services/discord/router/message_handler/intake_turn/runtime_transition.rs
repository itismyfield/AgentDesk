use super::*;
use crate::services::discord::router::turn_start::IntakeRuntimeTransition;

pub(super) async fn acquire_after_redirect_or_requeue(
    runtime: (
        &Arc<serenity::http::Http>,
        &Arc<SharedData>,
        &str,
        &ProviderKind,
    ),
    channels: (ChannelId, ChannelId),
    request: (TurnKind, UserId, MessageId, &str),
    reply: (&Option<String>, bool, bool),
    pending_uploads: &mut crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    requeue: (
        bool,
        &Option<String>,
        Option<crate::services::discord::turn_view_reconciler::TurnStartAttempt>,
        bool,
        (bool, super::adk_thread::Route),
    ),
    fallback_state: (Option<String>, bool, String),
) -> Result<Option<IntakeRuntimeTransition>, Error> {
    let (http, shared, token, provider) = runtime;
    let (channel_id, original_channel_id) = channels;
    let (turn_kind, request_owner, user_msg_id, user_text) = request;
    let (reply_context, has_reply_boundary, merge_consecutive) = reply;
    let (
        reply_to_user_message,
        dispatch_id_for_thread,
        turn_start_attempt,
        preserve_on_cancel,
        (queued_drain, route),
    ) = requeue;
    // Busy queued drains return their already owned uploads to the restore owner.
    // Fresh input keeps the durable tail enqueue and slow wake policy.
    let admitted = try_intake_runtime_transition_after_redirect(shared, channel_id, fallback_state)
        .await
        .ok();
    match admitted {
        Some(transition) => Ok(Some(transition)),
        None => {
            if queued_drain {
                // An owner's front stays queued and its owner looks again once this holder
                // releases; a legacy queue parks no transition waiter and keeps its backstop.
                #[cfg(unix)]
                let (waker, lock) = (
                    shared.clone(),
                    shared.session_transition_locks.lock(channel_id),
                );
                #[cfg(unix)]
                crate::services::discord::task_supervisor::spawn_observed(
                    "transition_busy_owner_wake",
                    async move {
                        let Some(mailbox) = waker.mailbox_peek(original_channel_id) else {
                            return;
                        };
                        if mailbox.v2_request(|slot| Ok(slot.is_some())).await != Ok(true) {
                            return;
                        }
                        drop(lock.lock_owned().await);
                        crate::services::discord::router::wake_installed_owner(
                            &waker,
                            original_channel_id,
                        )
                        .await;
                    },
                );
                return Err(Box::new(
                    super::super::super::intake_dispatch::QueuedTransitionBusyHandoff {
                        owned_uploads: std::mem::take(pending_uploads),
                    },
                ));
            }
            tracing::warn!(
                channel_id = channel_id.get(),
                "session transition is busy; preserving intake immediately as a durable queued intervention"
            );
            // Ordinary input already owns its R1 uploads; later arrivals stay
            // in the session. Locally completable input leaves them there too.
            race_loss::handle_race_loss_enqueue(
                http,
                shared,
                token,
                provider,
                channel_id,
                original_channel_id,
                turn_kind,
                request_owner,
                user_msg_id,
                user_text,
                reply_context,
                has_reply_boundary,
                merge_consecutive,
                pending_uploads,
                reply_to_user_message,
                dispatch_id_for_thread,
                turn_start_attempt,
                preserve_on_cancel,
                race_loss::QueuedIntakeCause::SessionTransitionBusy,
                route,
            )
            .await?;
            Ok(None)
        }
    }
}
