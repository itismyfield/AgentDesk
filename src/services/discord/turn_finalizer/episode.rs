use super::*;

pub(super) fn publish_released(shared: &SharedData, key: TurnKey) {
    super::super::turn_completion_events::publish_turn_completion_event(
        shared,
        super::super::turn_completion_events::TurnCompletionEvent::mailbox_released(
            key.channel_id,
            Some(key.user_msg_id),
        ),
    );
}

pub(super) fn publish_queue_eligible(shared: &SharedData, key: TurnKey) {
    super::super::turn_completion_events::publish_queue_eligible_completion_event(
        shared,
        key.channel_id,
        Some(key.user_msg_id),
    );
}

pub(super) async fn claim(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    token: Arc<CancelToken>,
) -> (Option<Arc<CancelToken>>, Option<String>) {
    let nonce = token.turn_nonce().filter(|nonce| !nonce.is_empty());
    if key.user_msg_id == 0
        || key.generation != shared.restart.current_generation
        || key.episode.is_none()
        || nonce.is_none()
        || !key.matches_episode_nonce(nonce)
    {
        return (None, Some("captured turn identity differs".into()));
    }
    let nonce = nonce.map(str::to_owned);
    let finish =
        crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            shared,
            provider,
            key.channel_id,
            serenity::model::id::MessageId::new(key.user_msg_id),
            nonce,
            std::time::Instant::now(),
            Some(token),
        )
        .await;
    (finish.removed_token, finish.persistence_error)
}
