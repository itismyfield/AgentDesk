use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use poise::serenity_prelude::ChannelId;
use serde_json::json;

pub(crate) fn original(id: u64, text: &str) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":7272,
        "source_message_ids":[id],"queued_generation":5,"text":text}))
    .unwrap()
}

pub(crate) fn fixture_path(channel: u64) -> std::path::PathBuf {
    crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path(
        &crate::services::provider::ProviderKind::Claude,
        "s3b",
        ChannelId::new(channel),
    )
    .unwrap()
}

fn owner() -> Owner {
    Owner::adopt(fixture_path(727370), "s3b".into()).unwrap()
}

#[test]
fn queue_notice_claim_preserves_front_grants_and_ticket_identity() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let mut original = original(7_930_001, "queued body");
    original.queue_notice_claimed = Some(false);
    let ticket = Ticket::new("notice-grant").unwrap();
    Custody::with_ticket(&original, ticket.clone())
        .advance(&mut owner)
        .unwrap();
    assert_eq!(owner.snapshot.items[0].queue_notice_claimed, Some(false));
    let unclaimed = std::fs::read_to_string(&owner.path).unwrap();
    assert!(!unclaimed.contains("queue_notice_claimed"));
    let front = owner.front().unwrap();
    owner.grant_front(&front).unwrap();
    assert!(owner.claim_queue_notice(&ticket.0, &original).unwrap());
    let claimed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&owner.path).unwrap()).unwrap();
    assert_eq!(claimed["items"][0]["queue_notice_claimed"], true);
    assert!(owner.claim_turn(original.message_id, &front).is_some());
    assert_eq!(owner.exact_turn(&ticket, &original), Ok(TurnBind::NotArmed));
    let mut edited = original.clone();
    edited.text.push_str(" changed");
    assert!(owner.exact_turn(&ticket, &edited).is_err());
    let mut restored = Owner::adopt(owner.path.clone(), "s3b".into()).unwrap();
    assert_eq!(restored.snapshot.items[0].queue_notice_claimed, Some(true));
    assert_eq!(
        restored.exact_turn(&ticket, &original),
        Ok(TurnBind::NotArmed)
    );
    assert!(!restored.claim_queue_notice(&ticket.0, &original).unwrap());
}

#[tokio::test]
async fn two_mailbox_requests_share_custody_and_ack_once() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(727_371));
    handle
        .v2_adopt(fixture_path(727371), "two".into())
        .await
        .unwrap();
    let custody = Arc::new(Mutex::new(Custody::new(&original(
        8_000_000_000_000_001_100,
        "same input",
    ))));
    let (a, b) = tokio::join!(handle.v2_admit(custody.clone()), handle.v2_admit(custody));
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(
        results.iter().filter(|r| **r == Admitted::Queued).count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == Admitted::Duplicate)
            .count(),
        1
    );
    assert_eq!(
        handle
            .v2_request(|s| Ok(s.as_ref().unwrap().snapshot.items.len()))
            .await
            .unwrap(),
        1
    );
}

#[test]
fn s3d_regression_admission_receipt_survives_later_owner_commits() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let mut custody = Custody::new(&original(8_000_000_000_000_001_310, "synthetic original"));
    let watch = Watch::new(
        &owner.path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    assert_eq!(custody.advance(&mut owner), Err(AdmitError::Pending));
    drop(watch);
    owner.recover().unwrap();
    owner
        .enqueue_fixture(&original(8_000_000_000_000_001_311, "later original"))
        .unwrap();
    assert_eq!(
        custody.advance(&mut owner),
        Ok(Admitted::Queued),
        "committed admission must survive later snapshot changes"
    );
    assert_eq!(
        owner.snapshot.items.len(),
        2,
        "pending custody cannot reenqueue its synthetic original"
    );
    assert_eq!(custody.advance(&mut owner), Ok(Admitted::Duplicate));
}

type Handle = crate::services::turn_orchestrator::ChannelMailboxHandle;

/// An actor that adopted `channel`'s fixture file; the registry keeps it alive.
async fn ticket_owner(channel: u64, namespace: &str) -> (ChannelMailboxRegistry, Handle) {
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(channel));
    handle
        .v2_adopt(fixture_path(channel), namespace.into())
        .await
        .unwrap();
    (registry, handle)
}

/// The owner's queued texts and admission receipts.
async fn held(handle: &Handle) -> (Vec<String>, Vec<String>) {
    handle
        .v2_request(|slot| {
            let owner = slot.as_ref().ok_or("no owner")?;
            let texts = owner
                .snapshot
                .items
                .iter()
                .map(|i| i.text.clone())
                .collect();
            Ok((texts, owner.snapshot.admission_receipts.clone()))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn stable_ticket_readmission_is_duplicate() {
    let _root = TestRuntimeRootGuard::new();
    let (_registry, handle) = ticket_owner(727_381, "tickets").await;
    let input = original(8_000_000_000_000_001_810, "routine prompt");
    let ticket = || "run-7272-a".to_string();
    assert_eq!(
        handle.v2_admit_ticket(input.clone(), ticket()).await,
        Ok(Admitted::Queued)
    );
    assert_eq!(
        handle.v2_admit_ticket(input, ticket()).await,
        Ok(Admitted::Duplicate),
        "the same ticket is acknowledged once"
    );
    let (texts, receipts) = held(&handle).await;
    assert_eq!(texts, ["routine prompt"]);
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0].starts_with("tk:run-7272-a:"), "{receipts:?}");
    assert_eq!(
        handle.v2_admission_status(ticket()).await,
        Ok(TicketStatus::Committed)
    );
}

mod idle_head {
    use super::super::{Admitted, PendingQueueItem};
    use crate::config::TestRuntimeRootGuard;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::sync::Arc;

    fn item(id: u64) -> PendingQueueItem {
        serde_json::from_value(
            serde_json::json!({"author_id":7,"message_id":id,"channel_id":7301,
            "source_message_ids":[id],"queued_generation":5,"text":format!("input {id}")}),
        )
        .unwrap()
    }

    fn same(stored: &PendingQueueItem, offered: &PendingQueueItem) -> bool {
        stored.message_id == offered.message_id
    }

    async fn adopted(registry: &ChannelMailboxRegistry, channel: u64) -> ChannelMailboxHandle {
        let channel = ChannelId::new(channel);
        let path =
            crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path(
                &ProviderKind::Claude,
                "idle-head",
                channel,
            )
            .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let handle = registry.handle(channel);
        handle.v2_adopt(path, "idle-head".into()).await.unwrap();
        handle
    }

    async fn admit(handle: &ChannelMailboxHandle, id: u64) -> (Admitted, bool) {
        let ticket = format!("idle-head-{id}");
        let (admitted, _, opened) = handle
            .v2_resume_ticket_at_head(item(id), ticket, same)
            .await
            .unwrap();
        (admitted, opened)
    }

    #[tokio::test]
    async fn only_the_first_input_of_an_idle_owner_opens_its_head() {
        let _root = TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let handle = adopted(&registry, 7_301).await;

        assert_eq!(admit(&handle, 1).await, (Admitted::Queued, true));
        assert_eq!(
            admit(&handle, 2).await.1,
            false,
            "a second input waits behind the head"
        );
        assert_eq!(
            admit(&handle, 1).await.1,
            false,
            "a re-entry of the head opens nothing"
        );
    }

    #[tokio::test]
    async fn a_running_turn_keeps_the_head_closed() {
        let _root = TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let handle = adopted(&registry, 7_302).await;
        let token = Arc::new(CancelToken::new());
        assert!(
            handle
                .try_start_turn(token, UserId::new(7), MessageId::new(99))
                .await
        );

        assert_eq!(admit(&handle, 3).await, (Admitted::Queued, false));
    }
}
