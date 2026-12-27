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
        .finish_turn_if_matches_episode_and_actor_started_before(
            msg,
            Some(nonce.to_owned()),
            Instant::now(),
            None,
            persistence(),
        )
        .await
        .removed_token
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
