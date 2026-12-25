use super::absorbed_active_tests::absorb_and_claim;
use super::*;

#[tokio::test(flavor = "current_thread")]
async fn alias_is_durable_before_the_claim_returns() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_552);
    let (h, p) = (id(2, 150), id(3, 120));
    let nonce = absorb_and_claim(&fx.shared, &fx.provider, channel_id, &[h], p).await;
    let ledger = completed_turn_ledger::read_ledger(&fx.provider, channel_id.get()).unwrap();
    assert_eq!(ledger.absorbed_by_episode(p.get(), &nonce), vec![h.get()]);
    assert!(
        ledger
            .absorbed_by_episode(p.get(), "another-episode")
            .is_empty()
    );
    assert!(ledger.settled_ids().is_empty());
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
}
