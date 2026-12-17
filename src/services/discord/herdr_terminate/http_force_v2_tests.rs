//! A forced Herdr cancel on a channel whose queue the V2 input owner holds.
use super::*;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem, QueuePersistenceContext, v2_queue,
};

pub(super) async fn owner_queue(
    node: &Node,
    context: Option<QueuePersistenceContext>,
    items: &[(u64, &str)],
) -> ChannelMailboxHandle {
    let handle = node.shared.mailbox(channel());
    let persistence = context.unwrap_or_else(|| {
        crate::services::discord::queue_persistence_context(
            &node.shared,
            &ProviderKind::Claude,
            channel(),
        )
    });
    let (path, namespace) = v2_queue(&persistence, channel()).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
    for &(id, text) in items {
        let queued: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
            "message_id":id,"channel_id":CHANNEL,"source_message_ids":[id],
            "queued_generation":1,"text":text}))
        .unwrap();
        let enqueued = handle.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner
                .enqueue_fixture(&queued)
                .map_err(|error| format!("{error:?}"))
        });
        assert_eq!(enqueued.await, Ok(true));
    }
    handle
}

/// The cancel captures the owner's queue and purges it as captured, so the input it drops never
/// starts afterwards and the reply counts it.
#[test]
fn a_forced_herdr_cancel_purges_the_owner_queue_pg() {
    let name = "a_forced_herdr_cancel_purges_the_owner_queue_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, herdr::HostedState::Bound, Some(DISPATCH)).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let handle = owner_queue(&node, None, &[(62, "queued behind the cancelled turn")]).await;

        let (status, reply) = node.cancel().await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["queue_purged"], 1, "{reply}");
        let front = handle.v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.front()));
        assert!(
            front.await.unwrap().is_none(),
            "a purged input never starts"
        );
        node.finish().await;
    });
}

/// A purge the owner refuses keeps its input, and the reply's depth is the count the owner kept,
/// not the empty legacy snapshot the receipt was measured against.
#[test]
fn a_refused_herdr_purge_reports_the_depth_the_owner_kept_pg() {
    let name = "a_refused_herdr_purge_reports_the_depth_the_owner_kept_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, herdr::HostedState::Bound, Some(DISPATCH)).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        // The owner holds another token's queue file, so the cancel names a file that is not its own.
        let owned = QueuePersistenceContext::new(&ProviderKind::Claude, "owner-token", None);
        let handle = owner_queue(&node, Some(owned), &[(62, "queued 62"), (63, "queued 63")]).await;

        let (status, reply) = node.cancel().await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        let context = &reply["context"];
        assert_eq!(
            (&context["queued_remaining"], &context["queue_purged"]),
            (&json!(2), &json!(0)),
            "{reply}"
        );
        let kept =
            handle.v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.snapshot.items.len()));
        assert_eq!(
            kept.await,
            Ok(2),
            "the refused purge kept the owner's input"
        );
        node.finish().await;
    });
}
