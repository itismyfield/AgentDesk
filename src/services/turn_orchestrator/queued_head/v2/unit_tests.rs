//! One reserved unit carries several queued originals, each under its own ticket.
use super::source_admission::Custody;
use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;
use serde_json::json;

const BASE: u64 = 1_490_000_000_000_000_000;

fn item(n: u64, text: &str) -> PendingQueueItem {
    by(n, 70 + n, text)
}

fn by(n: u64, author: u64, text: &str) -> PendingQueueItem {
    serde_json::from_value(
        json!({"author_id":author,"message_id":BASE + n,"channel_id":7272,
        "source_message_ids":[BASE + n],"queued_generation":5,"text":text}),
    )
    .unwrap()
}

fn ticket(n: u64) -> Ticket {
    Ticket::new(&format!("unit-{n}")).unwrap()
}

fn attempt(nonce: &str) -> AttemptIdentity {
    AttemptIdentity {
        nonce: nonce.into(),
        provider: "claude".into(),
        target: TargetIdentity {
            host: "tmux".into(),
            owner: format!("unit-{nonce}"),
            root: "/test".into(),
            execution_nonce: "execution".into(),
        },
        source: AttemptSource::PreSource {
            expected_session_id: None,
            expected_transcript: None,
            binding_watermark: None,
        },
    }
}

fn path(channel: u64) -> PathBuf {
    let provider = ProviderKind::Claude;
    super::super::pending_queue_file_path(&provider, "v2-unit", ChannelId::new(channel)).unwrap()
}

fn owner(channel: u64) -> Owner {
    Owner::adopt(path(channel), "unit".into()).unwrap()
}

fn admit(owner: &mut Owner, n: u64, text: &str) -> PendingQueueItem {
    admit_item(owner, n, item(n, text))
}

fn admit_item(owner: &mut Owner, n: u64, original: PendingQueueItem) -> PendingQueueItem {
    Custody::with_ticket(&original, ticket(n))
        .advance(owner)
        .unwrap();
    original
}

fn named(item: &PendingQueueItem) -> Option<(String, String)> {
    Some((format!("user{}", item.author_id), item.text.clone()))
}

#[tokio::test]
async fn cancel_and_clear_leave_every_reserved_member_in_custody() {
    use super::super::super::{ChannelMailboxRegistry, QueuePersistenceContext};
    let _root = TestRuntimeRootGuard::new();
    let ctx = || QueuePersistenceContext::new(&ProviderKind::Claude, "v2-unit", None);
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(727_206));
    handle.v2_adopt(path(6), "unit".into()).await.unwrap();
    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            for n in 1..=3 {
                admit(owner, n, "queued");
            }
            let unit = |item: &PendingQueueItem| {
                (item.message_id != BASE + 3).then(|| named(item)).flatten()
            };
            owner.reserve_unit(attempt("unit-f"), unit).map(drop)
        })
        .await
        .unwrap();
    let follower = handle
        .cancel_queued_primary_message(poise::serenity_prelude::MessageId::new(BASE + 2), ctx())
        .await;
    assert!(
        follower.removed.is_none(),
        "a reserved member is never cancelled"
    );
    let cleared = handle.clear(ctx()).await;
    let discarded: Vec<u64> = cleared
        .discarded_message_ids
        .iter()
        .map(|id| id.get())
        .collect();
    assert_eq!(
        discarded,
        [BASE + 1, BASE + 2, BASE + 3],
        "explicit clear discards the entire reserved unit too"
    );
    let left = handle
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|i| i.message_id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert!(left.is_empty());
}

#[test]
fn refusing_another_input_keeps_the_unsubmitted_effort_original() {
    use crate::services::claude_tui::owner_input;
    use crate::services::turn_orchestrator::queued_head::v2_types::effort_restart::PROMPT;
    let _root = TestRuntimeRootGuard::new();
    for ready in [false, true] {
        let channel = 821_720 + u64::from(ready);
        let mut owner = owner(channel);
        admit(&mut owner, 1, "other input refused");
        let key = owner.reserve_unit(attempt("other-refused"), named).unwrap();
        let _ = owner.arm(&key, 0).unwrap();
        let waiting = admit(&mut owner, 2, "still waiting user");
        let request = serde_json::from_value(json!({"operation":"pending-effort",
            "native_session":"native-effort","interrupted_episode":"episode-effort",
            "desired_revision":1,"ready":ready}))
        .unwrap();
        let intent = owner.prepare_effort(Some(request), channel, 5).unwrap();
        let original = serde_json::to_value(intent.continuation.unwrap()).unwrap();
        let (_, proof) = owner_input::capture_scope(
            "claude".into(),
            json!({"host":"none","_attempt":key}),
            channel,
            std::sync::Arc::new(|_| Ok(())),
            std::sync::Arc::new(|_, _| Ok(())),
            std::sync::Arc::new(|_| Ok(())),
            || owner_input::vetoed("readiness unproven"),
        );
        owner.refuse_not_sent(&key, proof.unwrap()).unwrap();
        drop(owner);
        let restored = Owner::adopt(path(channel), "unit".into()).unwrap();
        let snapshot = restored.json().unwrap();
        assert_eq!(
            snapshot["items"],
            serde_json::to_value(vec![waiting]).unwrap()
        );
        assert_eq!(snapshot["effort_restart"]["continuation"], original);
        assert!(!restored.snapshot.effort_restart.unwrap().cancelled);
        assert!(snapshot.to_string().contains(PROMPT));
        assert!(!snapshot.to_string().contains("other input refused"));
        assert_eq!(snapshot["refused_inputs"].as_array().unwrap().len(), 1);
    }
}

fn delivered_after_unkeyed_hold(channel: u64) -> Owner {
    use crate::services::claude_tui::owner_input;
    let _hold = owner_input::force_pre_key_hold_for_test(channel);
    let mut owner = owner(channel);
    admit(&mut owner, 1, "held then delivered");
    let held = owner.reserve_unit(attempt("held"), named).unwrap();
    let _ = owner.arm(&held, 0).unwrap();
    let (_, proof) = owner_input::capture_scope(
        "claude".into(),
        json!({"host":"none","_attempt":held}),
        channel,
        std::sync::Arc::new(|_| Ok(())),
        std::sync::Arc::new(|_, _| Ok(())),
        std::sync::Arc::new(|_| Ok(())),
        || owner_input::vetoed("readiness unproven"),
    );
    owner.hold_not_sent(&held, proof.unwrap(), 0).unwrap();
    let delivered = owner.reserve_unit(attempt("delivered"), named).unwrap();
    let _ = owner.arm(&delivered, 0).unwrap();
    owner.settle(&delivered, true, 0).unwrap();
    assert!(owner.snapshot.items.is_empty());
    assert_eq!(owner.snapshot.unkeyed_attempts.len(), 1);
    owner
}

#[test]
fn expired_unkeyed_evidence_leaves_on_the_next_commit_without_a_tick() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 872_001;
    drop(delivered_after_unkeyed_hold(channel));
    let file = path(channel);
    let mut stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let at = &mut stored["unkeyed_attempts"][0]["at_ms"];
    *at = json!(at.as_u64().unwrap() - 86_400_001);
    std::fs::write(&file, serde_json::to_string_pretty(&stored).unwrap()).unwrap();
    let mut owner = owner(channel);
    assert_eq!(owner.snapshot.unkeyed_attempts.len(), 1);
    admit(&mut owner, 2, "next input");
    assert!(owner.snapshot.unkeyed_attempts.is_empty());
    assert!(owner.json().unwrap().get("unkeyed_attempts").is_none());
}

#[tokio::test]
async fn clear_drops_unkeyed_evidence_of_departed_originals() {
    use super::super::super::{ChannelMailboxRegistry, QueuePersistenceContext};
    let _root = TestRuntimeRootGuard::new();
    let channel = 872_002;
    drop(delivered_after_unkeyed_hold(channel));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(channel));
    handle.v2_adopt(path(channel), "unit".into()).await.unwrap();
    let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, "v2-unit", None);
    let cleared = handle.clear(ctx).await;
    assert!(cleared.discarded_message_ids.is_empty());
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path(channel)).unwrap()).unwrap();
    assert!(stored.get("unkeyed_attempts").is_none());
}
