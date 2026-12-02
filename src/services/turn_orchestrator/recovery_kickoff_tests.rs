//! RecoveryKickoff claims only an empty slot; an occupied slot and its
//! finished signal stay untouched whatever the occupant's identity or state.

use super::*;

const OWNER_A: UserId = UserId::new(51);
const OWNER_B: UserId = UserId::new(52);

fn episode(nonce: Option<&str>) -> Arc<CancelToken> {
    Arc::new(CancelToken::from_persisted_turn_nonce(
        nonce.map(str::to_owned),
    ))
}

fn persistence() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "recovery-kickoff-cas-test", None)
}

fn is_activated(result: &RecoveryKickoffResult) -> bool {
    result.activated_turn()
}

async fn signal_latched(registry: &ChannelMailboxRegistry, channel_id: ChannelId) -> bool {
    let signal = registry.turn_finished(channel_id);
    tokio::time::timeout(std::time::Duration::from_millis(25), signal.wait())
        .await
        .is_ok()
}

async fn recovery_done_latched(registry: &ChannelMailboxRegistry, channel_id: ChannelId) -> bool {
    let signal = registry.recovery_done(channel_id);
    tokio::time::timeout(std::time::Duration::from_millis(25), signal.wait())
        .await
        .is_ok()
}

/// Every field an occupant's release or liveness gates read back.
#[derive(Debug, PartialEq)]
struct Occupant {
    token: usize,
    owner: Option<UserId>,
    msg: Option<MessageId>,
    nonce: Option<String>,
    kind: ActiveTurnKind,
    recovery_started_at: Option<Instant>,
    turn_started_at: Option<DateTime<Utc>>,
}

async fn occupant(handle: &ChannelMailboxHandle) -> Occupant {
    let snapshot = handle.snapshot().await;
    Occupant {
        token: snapshot
            .cancel_token
            .as_ref()
            .map_or(0, |token| Arc::as_ptr(token) as usize),
        owner: snapshot.active_request_owner,
        msg: snapshot.active_user_message_id,
        nonce: snapshot.active_turn_nonce,
        kind: snapshot.active_turn_kind,
        recovery_started_at: snapshot.recovery_started_at,
        turn_started_at: snapshot.turn_started_at,
    }
}

async fn finish_episode(
    handle: &ChannelMailboxHandle,
    msg: MessageId,
    nonce: &str,
) -> Option<Arc<CancelToken>> {
    handle
        .finish_turn_if_matches_episode_started_before(
            msg,
            Some(nonce.to_owned()),
            Instant::now(),
            persistence(),
        )
        .await
        .removed_token
}

async fn start_a(handle: &ChannelMailboxHandle, msg: u64, nonce: &str) -> Arc<CancelToken> {
    let token = episode(Some(nonce));
    assert!(
        handle
            .try_start_turn(token.clone(), OWNER_A, MessageId::new(msg))
            .await
    );
    token
}

#[tokio::test]
async fn empty_slot_kickoff_installs_and_releases_its_own_episode() {
    let registry = ChannelMailboxRegistry::default();
    let channel_id = ChannelId::new(5_951_104);
    let handle = registry.handle(channel_id);
    registry.turn_finished(channel_id).mark_done();
    registry.recovery_done(channel_id).mark_done();
    let token = episode(Some("r"));

    let result = handle
        .recovery_kickoff(token.clone(), OWNER_A, Some(MessageId::new(301)))
        .await;

    assert_eq!(result, RecoveryKickoffResult::Activated);
    let installed = occupant(&handle).await;
    assert_eq!(installed.token, Arc::as_ptr(&token) as usize);
    assert_eq!(installed.owner, Some(OWNER_A));
    assert_eq!(installed.msg, Some(MessageId::new(301)));
    assert_eq!(installed.nonce.as_deref(), Some("r"));
    assert!(installed.recovery_started_at.is_some());
    assert!(installed.turn_started_at.is_some());
    assert!(!signal_latched(&registry, channel_id).await);
    assert!(!recovery_done_latched(&registry, channel_id).await);
    let removed = finish_episode(&handle, MessageId::new(301), "r").await;
    assert!(removed.is_some_and(|removed| Arc::ptr_eq(&removed, &token)));
    assert!(!handle.has_active_turn().await.unwrap());
}

#[tokio::test]
async fn kickoff_then_try_start_preserves_the_recovery_claim() {
    let registry = ChannelMailboxRegistry::default();
    let channel_id = ChannelId::new(5_951_111);
    let handle = registry.handle(channel_id);
    let token_a = episode(Some("a"));
    assert!(is_activated(
        &handle
            .recovery_kickoff(token_a.clone(), OWNER_A, Some(MessageId::new(101)))
            .await
    ));
    let before = occupant(&handle).await;

    assert!(
        !handle
            .try_start_turn(episode(Some("b")), OWNER_B, MessageId::new(202))
            .await
    );

    assert_eq!(occupant(&handle).await, before);
    let removed = finish_episode(&handle, MessageId::new(101), "a").await;
    assert!(removed.is_some_and(|token| Arc::ptr_eq(&token, &token_a)));
}
