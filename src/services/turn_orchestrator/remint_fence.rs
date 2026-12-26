use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use super::{ChannelMailboxRegistry, QueuePersistenceContext};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId};

#[derive(Clone, Debug, Default)]
pub(super) struct RemintFence {
    raised: bool,
    latest_started: Option<(Option<MessageId>, Option<String>)>,
    clear: ClearTrust,
    discarded: BTreeSet<MessageId>,
}

pub(super) type Namespace = (ProviderKind, String);

pub(super) fn namespace(persistence: &QueuePersistenceContext) -> Namespace {
    (persistence.provider.clone(), persistence.token_hash.clone())
}

#[derive(Clone, Debug, Default)]
struct ClearTrust {
    epoch: u64,
    queue: Option<(Namespace, u64)>,
    marker: Option<(Namespace, u64)>,
}

impl ClearTrust {
    fn trusts(&self, slot: &Option<(Namespace, u64)>, namespace: &Namespace) -> bool {
        self.epoch == 0 || slot.as_ref() == Some(&(namespace.clone(), self.epoch))
    }
}

impl RemintFence {
    pub(super) fn note_started(
        &mut self,
        user_message_id: Option<MessageId>,
        turn_nonce: Option<&str>,
    ) {
        self.latest_started = Some((user_message_id, turn_nonce.map(str::to_owned)));
    }

    pub(super) fn note_kickoff(
        &mut self,
        claimed_empty_slot: bool,
        user_message_id: Option<MessageId>,
        token: &CancelToken,
    ) {
        if claimed_empty_slot {
            self.note_started(user_message_id, token.turn_nonce());
        }
    }

    pub(super) fn note_exact_release(&mut self, user_message_id: MessageId, turn_nonce: &str) {
        self.raised = true;
        if self.is_latest_started(user_message_id, Some(turn_nonce)) {
            self.latest_started = None;
        }
    }

    pub(super) fn refuses(&self, user_message_id: MessageId, turn_nonce: Option<&str>) -> bool {
        self.raised && !self.is_latest_started(user_message_id, turn_nonce)
    }

    fn is_latest_started(&self, user_message_id: MessageId, turn_nonce: Option<&str>) -> bool {
        self.latest_started.as_ref().is_some_and(|(id, nonce)| {
            *id == Some(user_message_id) && nonce.as_deref() == turn_nonce
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct FenceCell {
    state: Arc<Mutex<RemintFence>>,
    pub(super) purge: Arc<tokio::sync::RwLock<()>>,
}

impl FenceCell {
    fn with<T>(&self, f: impl FnOnce(&mut RemintFence) -> T) -> T {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn note_discarded(&self, ids: &[MessageId]) {
        self.with(|fence| fence.discarded.extend(ids.iter().copied()));
    }

    pub(super) fn refuses_discarded(&self, ids: &[MessageId]) -> bool {
        self.with(|fence| ids.iter().any(|id| fence.discarded.contains(id)))
    }

    pub(super) fn note_started(
        &self,
        user_message_id: Option<MessageId>,
        turn_nonce: Option<&str>,
    ) {
        self.with(|fence| fence.note_started(user_message_id, turn_nonce));
    }

    pub(super) fn note_kickoff(
        &self,
        claimed_empty_slot: bool,
        user_message_id: Option<MessageId>,
        token: &CancelToken,
    ) {
        self.with(|fence| fence.note_kickoff(claimed_empty_slot, user_message_id, token));
    }

    pub(super) fn note_exact_release(&self, user_message_id: MessageId, turn_nonce: &str) {
        self.with(|fence| fence.note_exact_release(user_message_id, turn_nonce));
    }

    pub(super) fn refuses(&self, user_message_id: MessageId, turn_nonce: Option<&str>) -> bool {
        self.with(|fence| fence.refuses(user_message_id, turn_nonce))
    }

    pub(super) fn begin_clear(&self) {
        self.with(|fence| fence.clear.epoch += 1);
    }

    pub(super) fn trust_queue(&self, namespace: &Namespace) {
        self.with(|fence| fence.clear.queue = Some((namespace.clone(), fence.clear.epoch)));
    }

    pub(super) fn trust_marker(&self, namespace: &Namespace) {
        self.with(|fence| fence.clear.marker = Some((namespace.clone(), fence.clear.epoch)));
    }

    pub(super) fn trusts_queue(&self, namespace: &Namespace) -> bool {
        self.with(|fence| fence.clear.trusts(&fence.clear.queue, namespace))
    }

    pub(super) fn trusts_marker(&self, namespace: &Namespace) -> bool {
        self.with(|fence| fence.clear.trusts(&fence.clear.marker, namespace))
    }
}

impl ChannelMailboxRegistry {
    pub(super) fn fence_cell(&self, channel_id: ChannelId) -> FenceCell {
        self.remint_fences.entry(channel_id).or_default().clone()
    }

    pub fn remint_fence_cells(&self) -> usize {
        self.remint_fences.len()
    }
}

#[cfg(test)]
mod remint_fence_tests {
    use super::super::*;
    use super::*;

    fn episode_token(nonce: &str) -> Arc<CancelToken> {
        Arc::new(CancelToken::from_persisted_turn_nonce(Some(
            nonce.to_string(),
        )))
    }

    fn persistence() -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, "l5951", None)
    }

    async fn release_exactly(handle: &ChannelMailboxHandle, message: u64, nonce: &str) {
        let owner = UserId::new(5951);
        assert!(
            handle
                .try_start_turn(episode_token(nonce), owner, MessageId::new(message))
                .await
        );
        let exact = handle
            .finish_turn_if_matches_episode_and_actor_started_before(
                MessageId::new(message),
                Some(nonce.to_string()),
                std::time::Instant::now(),
                None,
                persistence(),
            )
            .await;
        assert!(exact.removed_token.is_some());
    }

    async fn remint_refused(handle: &ChannelMailboxHandle, message: u64, nonce: &str) -> bool {
        let remint = handle
            .request(|reply| ChannelMailboxMsg::TryStartTurn {
                cancel_token: episode_token(nonce),
                request_owner: UserId::new(5951),
                user_message_id: MessageId::new(message),
                turn_kind: ActiveTurnKind::UserOrAgent,
                admission_order: TurnAdmissionOrder::Immediate,
                fence_episode: Some(Some(nonce.to_owned())),
                owner_front: None,
                persistence: Some(persistence()),
                reply,
            })
            .await
            .unwrap();
        assert_eq!(remint.started, !remint.refused_released_episode);
        if remint.started {
            let _ = handle.hard_stop().await;
        }
        remint.refused_released_episode
    }

    fn forget_globals(channel: ChannelId) {
        GLOBAL_TURN_FINISHED_SIGNALS.remove(&channel);
    }

    #[tokio::test]
    async fn a_recreated_actor_still_refuses_an_episode_released_before_the_purge() {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(5_951_001);
        let first = registry.handle(channel);
        release_exactly(&first, 7, "episode-a").await;
        assert!(remint_refused(&first, 7, "episode-a").await, "control");

        assert_eq!(
            registry.remove_idle_entry(channel).await,
            registry_purge::MailboxPurgeOutcome::Removed
        );
        let successor = registry.handle(channel);
        assert!(!successor.sender.same_channel(&first.sender));
        assert!(
            remint_refused(&successor, 7, "episode-a").await,
            "the purge that recreated the actor forgot the fence"
        );
        forget_globals(channel);
    }

    #[test]
    fn only_the_episode_started_since_the_last_release_is_recoverable() {
        let (a, live) = (MessageId::new(7), MessageId::new(200));
        let mut fence = RemintFence::default();
        fence.note_started(Some(a), Some("episode-a"));
        assert!(!fence.refuses(MessageId::new(8), Some("never-started")));
        fence.note_exact_release(a, "episode-a");
        assert!(fence.refuses(a, Some("episode-a")));
        assert!(fence.refuses(a, None));
        assert!(fence.refuses(a, Some("episode-b")));

        for later in 1..=100 {
            let id = MessageId::new(100 + later);
            fence.note_started(Some(id), Some("later"));
            fence.note_exact_release(id, "later");
        }
        assert!(
            fence.refuses(a, Some("episode-a")),
            "later releases never lower the fence under an ended episode"
        );

        fence.note_started(Some(live), Some("live"));
        assert!(!fence.refuses(live, Some("live")));
        assert!(fence.refuses(live, None));
        assert!(fence.refuses(MessageId::new(201), Some("live")));
        assert!(fence.refuses(a, Some("episode-a")));
    }
}
