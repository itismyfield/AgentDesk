use super::*;

pub(super) const RECOVERED_COMPLETION: &str = "o_recovered_completion";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct CompletionView {
    channel: u64,
    message: u64,
    generation: u64,
    pub(super) attempt: TurnStartAttempt,
    pub(super) token_hash: String,
    nonce: String,
}

impl CompletionView {
    pub(super) fn target(&self) -> TurnViewTarget {
        TurnViewTarget::intake_user_message(
            ChannelId::new(self.channel),
            MessageId::new(self.message),
        )
    }

    pub(super) fn owner(&self) -> TurnViewOwner {
        let target = self.target();
        TurnViewOwner::for_message(target.channel_id, target.message_id, self.generation)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::services::discord) enum CompletionViewResult {
    Applied,
    AlreadyApplied,
    Gone,
    Superseded,
    Retry,
}

impl CompletionView {
    pub(super) fn matches_record(
        &self,
        persisted: &store::CompletionMarker,
        provider: &str,
    ) -> bool {
        let owner = self.owner();
        let record = &persisted.state;
        persisted.nonce.as_deref() == Some(self.nonce.as_str())
            && record.provider == provider
            && record.owner_generation == owner.generation
            && record.owner_turn_id == owner.turn_id
            && record.token_hash.as_deref() == Some(self.token_hash.as_str())
            && record.start_attempt_id == Some(self.attempt.get())
            && TurnViewState::from_str(&record.applied) == Some(TurnViewState::Pending)
    }
}

pub async fn bind_intake_completion_view(
    shared: &SharedData,
    channel_id: ChannelId,
    message_id: MessageId,
    attempt: TurnStartAttempt,
    nonce: &str,
) {
    if nonce.is_empty() {
        return;
    }
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner =
        TurnViewOwner::for_message(channel_id, message_id, shared.restart.current_generation);
    let reconciler = &shared.turn_view_reconciler;
    let lock = reconciler.target_lock(target);
    let guard = lock.lock().await;
    if let Err(error) =
        TurnViewReconciler::bind_completion_nonce(shared, target, &owner, attempt, nonce)
    {
        tracing::warn!(channel_id = channel_id.get(), message_id = message_id.get(), %error,
            "completion reaction cannot be linked to this execution");
    }
    drop(guard);
    drop(lock);
    reconciler.prune_target_lock_if_idle(target);
}

pub(in crate::services::discord) fn capture_completion_view(
    provider: &str,
    channel: u64,
    message: u64,
    generation: u64,
    nonce: &str,
) -> Result<Option<CompletionView>, String> {
    let target =
        TurnViewTarget::intake_user_message(ChannelId::new(channel), MessageId::new(message));
    if !reaction_lifecycle::is_real_discord_message_id(target.message_id) {
        return Ok(None);
    }
    let Some(persisted) = TurnViewReconciler::read_completion_target(target)? else {
        return Ok(None);
    };
    if persisted.nonce.as_deref() != Some(nonce) {
        return Ok(None);
    }
    let record = persisted.state;
    let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, generation);
    if record.owner_generation != generation || record.owner_turn_id != owner.turn_id {
        return Ok(None);
    }
    if record.provider != provider {
        return Err("completion reaction provider differs from the recorded owner".into());
    }
    if TurnViewState::from_str(&record.applied) != Some(TurnViewState::Pending) {
        return Ok(None);
    }
    let (Some(attempt), Some(token_hash)) = (
        record.start_attempt_id.filter(|attempt| *attempt != 0),
        record.token_hash.filter(|hash| !hash.is_empty()),
    ) else {
        return Err("completion reaction attempt or bot identity is unproved".into());
    };
    Ok(Some(CompletionView {
        channel,
        message,
        generation,
        attempt: TurnStartAttempt(attempt),
        token_hash,
        nonce: nonce.to_owned(),
    }))
}

pub(in crate::services::discord) async fn settle_completion_view(
    shared: &SharedData,
    view: &CompletionView,
) -> CompletionViewResult {
    shared
        .turn_view_reconciler
        .finish_recovered_completion(shared, view)
        .await
}

pub fn turn_view_owner_for_message(
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
) -> TurnViewOwner {
    TurnViewOwner::for_message(channel_id, message_id, generation)
}

pub(in crate::services::discord) async fn note_intake_turn_started(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_started_with_attempt(shared, http, channel_id, message_id, generation, source)
        .await
        .delivered()
}

pub(in crate::services::discord) async fn note_intake_turn_started_with_attempt(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> TurnViewStartRecord {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_turn_started_with_attempt(
            shared,
            target,
            owner,
            TurnViewIdentity::IntakeHttp(http.clone()),
            source,
        )
        .await
}

pub async fn note_intake_queue_marker_added(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    emoji: char,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_queue_marker_added(
            shared,
            target,
            owner,
            TurnViewIdentity::IntakeHttp(http.clone()),
            emoji,
            source,
        )
        .await
}

pub async fn note_intake_start_rolled_back_to_queued(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    start_attempt: TurnStartAttempt,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_start_rolled_back_to_queued(shared, target, owner, start_attempt, source)
        .await
}

pub async fn note_intake_turn_completed(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_state(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewIdentity::IntakeHttp(http.clone()),
        TurnViewState::Completed,
        source,
    )
    .await
}

pub(in crate::services::discord) async fn note_intake_turn_failed(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_state(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewIdentity::IntakeHttp(http.clone()),
        TurnViewState::Failed,
        source,
    )
    .await
}

pub async fn note_intake_turn_cleared(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_turn_cleared(
            shared,
            target,
            owner,
            TurnViewIdentity::IntakeHttp(http.clone()),
            source,
        )
        .await
}

pub(in crate::services::discord) async fn note_intake_turn_cleared_if_attempt_matches(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    start_attempt: TurnStartAttempt,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_turn_cleared_if_attempt_matches(
            shared,
            target,
            owner,
            TurnViewIdentity::IntakeHttp(http.clone()),
            start_attempt,
            source,
        )
        .await
}

pub async fn note_intake_turn_cleared_current_if_attempt_matches(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    start_attempt: Option<TurnStartAttempt>,
    source: &'static str,
) -> bool {
    let Some(start_attempt) = start_attempt else {
        return true;
    };
    note_intake_turn_cleared_if_attempt_matches(
        shared,
        http,
        channel_id,
        message_id,
        shared.restart.current_generation,
        start_attempt,
        source,
    )
    .await
}

pub(in crate::services::discord) async fn note_intake_queue_marker_removed(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    emoji: char,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_queue_marker_removed(
            shared,
            target,
            owner,
            TurnViewIdentity::IntakeHttp(http.clone()),
            emoji,
            source,
        )
        .await
}

pub async fn note_intake_turn_started_current(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    source: &'static str,
) -> bool {
    note_intake_turn_started(
        shared,
        http,
        channel_id,
        message_id,
        shared.restart.current_generation,
        source,
    )
    .await
}

pub async fn note_intake_turn_started_current_with_attempt(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    source: &'static str,
) -> TurnViewStartRecord {
    note_intake_turn_started_with_attempt(
        shared,
        http,
        channel_id,
        message_id,
        shared.restart.current_generation,
        source,
    )
    .await
}

pub async fn note_intake_queue_marker_added_current(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    source: &'static str,
) -> bool {
    note_intake_queue_marker_added(
        shared,
        http,
        channel_id,
        message_id,
        shared.restart.current_generation,
        emoji,
        source,
    )
    .await
}

pub async fn note_intake_start_rolled_back_to_queued_current(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    start_attempt: TurnStartAttempt,
    source: &'static str,
) -> bool {
    note_intake_start_rolled_back_to_queued(
        shared,
        channel_id,
        message_id,
        shared.restart.current_generation,
        start_attempt,
        source,
    )
    .await
}

pub async fn note_intake_turn_cleared_current(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    source: &'static str,
) -> bool {
    note_intake_turn_cleared(
        shared,
        http,
        channel_id,
        message_id,
        shared.restart.current_generation,
        source,
    )
    .await
}

pub(in crate::services::discord) async fn note_intake_queue_marker_removed_current(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    source: &'static str,
) -> bool {
    note_intake_queue_marker_removed(
        shared,
        http,
        channel_id,
        message_id,
        shared.restart.current_generation,
        emoji,
        source,
    )
    .await
}

pub(super) async fn note_intake_turn_state(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    identity: TurnViewIdentity,
    state: TurnViewState,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_state(shared, target, owner, identity, state, source)
        .await
}

pub(in crate::services::discord) async fn note_intake_turn_completed_via_shared(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_state(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewIdentity::IntakeShared,
        TurnViewState::Completed,
        source,
    )
    .await
}

pub(in crate::services::discord) async fn note_intake_turn_failed_via_shared(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_state(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewIdentity::IntakeShared,
        TurnViewState::Failed,
        source,
    )
    .await
}

pub(in crate::services::discord) async fn note_intake_turn_stopped_via_shared(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_state(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewIdentity::IntakeShared,
        TurnViewState::Stopped,
        source,
    )
    .await
}

pub async fn note_intake_turn_cleared_via_shared(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    note_intake_turn_state(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewIdentity::IntakeShared,
        TurnViewState::None,
        source,
    )
    .await
}

pub async fn note_tui_anchor_started(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::tui_direct_bot_anchor(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_turn_started(shared, target, owner, TurnViewIdentity::ProviderBot, source)
        .await
}

pub(in crate::services::discord) async fn note_tui_anchor_completed(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> bool {
    let target = TurnViewTarget::tui_direct_bot_anchor(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_turn_completed(shared, target, owner, TurnViewIdentity::ProviderBot, source)
        .await
}

pub(in crate::services::discord) async fn note_tui_anchor_completed_delivery(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> TurnViewDelivery {
    note_tui_anchor_delivery(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewState::Completed,
        source,
    )
    .await
}

pub(in crate::services::discord) async fn note_tui_anchor_failed_delivery(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    source: &'static str,
) -> TurnViewDelivery {
    note_tui_anchor_delivery(
        shared,
        channel_id,
        message_id,
        generation,
        TurnViewState::Failed,
        source,
    )
    .await
}

async fn note_tui_anchor_delivery(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    generation: u64,
    state: TurnViewState,
    source: &'static str,
) -> TurnViewDelivery {
    let target = TurnViewTarget::tui_direct_bot_anchor(channel_id, message_id);
    let owner = turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_state_delivery(
            shared,
            target,
            owner,
            TurnViewIdentity::ProviderBot,
            state,
            source,
        )
        .await
}
