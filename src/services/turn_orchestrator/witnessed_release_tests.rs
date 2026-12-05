//! The witnessed release finishes only the exact episode and runs its withdrawal only
//! on that match, before the token leaves.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A withdrawal that counts its runs and reports `parents`.
struct Probe {
    runs: Arc<AtomicUsize>,
    parents: Vec<ChannelId>,
}

impl ReleaseWithdrawal for Probe {
    fn withdraw(self: Box<Self>) -> Vec<ChannelId> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.parents
    }
}

fn persistence() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "witnessed-release", None)
}

fn release(
    anchor: MessageId,
    nonce: &str,
    started_before: Instant,
    runs: &Arc<AtomicUsize>,
) -> WitnessedEpisodeRelease {
    let probe = Probe {
        runs: runs.clone(),
        parents: vec![ChannelId::new(6_199_900)],
    };
    let probe = Box::new(probe);
    WitnessedEpisodeRelease::new(anchor, nonce.into(), started_before, probe, persistence())
        .expect("a named episode")
}

/// A turn on `channel` under `message`, with its token's own nonce.
async fn started(handle: &ChannelMailboxHandle, message: MessageId) -> (Arc<CancelToken>, String) {
    let token = Arc::new(CancelToken::new());
    let owner = UserId::new(7);
    assert!(handle.try_start_turn(token.clone(), owner, message).await);
    let nonce = token.turn_nonce().expect("a minted nonce").to_string();
    (token, nonce)
}

#[tokio::test]
async fn the_witnessed_episode_is_released_after_its_withdrawal() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let handle = ChannelMailboxRegistry::default().handle(ChannelId::new(6_199_901));
    let anchor = MessageId::new(6_199_902);
    let (token, nonce) = started(&handle, anchor).await;
    let runs = Arc::new(AtomicUsize::new(0));

    let result = handle
        .release_witnessed_episode(release(anchor, &nonce, Instant::now(), &runs))
        .await;

    let removed = result.finish.removed_token.expect("the witnessed token");
    assert!(Arc::ptr_eq(&removed, &token));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(result.withdrawn, vec![ChannelId::new(6_199_900)]);
    assert!(handle.snapshot().await.cancel_token.is_none());
}
