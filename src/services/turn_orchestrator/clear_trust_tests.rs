use super::*;

#[test]
fn a_successor_preserves_unknown_head_after_failed_clear() {
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_995_101);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        let items = [human(61, 7, "status?"), human(62, 8, "b")];
        plant_head(&ctx(), channel, &items, HeadPhase::Unknown, &[]);
        hydrate(&handle, ctx(), channel).await;
        let before = std::fs::read(queue_path(channel)).unwrap();
        let watch = Watch::new(
            &queue_path(channel),
            Plan {
                fail: vec![Step::CreateTemp],
                ..Default::default()
            },
        );
        let cleared = handle.clear(ctx()).await;
        assert!(!cleared.persistence.failed.is_empty());
        assert!(cleared.persistence.count_unknown);
        assert!(cleared.discarded_message_ids.is_empty());
        assert_eq!(std::fs::read(queue_path(channel)).unwrap(), before);
        drop(watch);
        drop(handle);
        let fresh = registry.handle(channel);
        hydrate(&fresh, ctx(), channel).await;
        assert_eq!(
            queue(&fresh).await,
            [(61, "status?".into()), (62, "b".into())]
        );
        assert!(!starts(&fresh, 64, TurnAdmissionOrder::BehindQueue).await);
        let succeeded = fresh.clear(ctx()).await;
        assert!(succeeded.persistence.failed.is_empty());
        drop(fresh);
        let after = ChannelMailboxRegistry::default().handle(channel);
        hydrate(&after, ctx(), channel).await;
        assert!(queue(&after).await.is_empty());
        assert!(starts(&after, 64, TurnAdmissionOrder::BehindQueue).await);
    });
}
