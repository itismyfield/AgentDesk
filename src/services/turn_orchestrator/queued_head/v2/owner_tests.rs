use crate::config::TestRuntimeRootGuard;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::pending_queue_persistence::{
    PendingQueueItem, pending_queue_file_path,
};
use crate::services::turn_orchestrator::queued_head::{self, HeadPhase, v2::Owner, v2_types::*};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, QueuePersistenceContext,
};
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};
use std::path::PathBuf;

fn item(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":7272,
        "source_message_ids":[id,id+10000],"queued_generation":5,"text":"same original\nwith details"})).unwrap()
}

fn attempt(id: u64, owner: &str) -> AttemptIdentity {
    AttemptIdentity {
        nonce: format!("nonce-{id}"),
        provider: "codex".into(),
        target: TargetIdentity {
            host: "tmux".into(),
            owner: owner.into(),
            root: "/test".into(),
            execution_nonce: "execution".into(),
        },
        source: AttemptSource::Existing {
            session_id: "native-session".into(),
            transcript: "/test/rollout".into(),
            file: [1, 2],
            offset: 20,
        },
    }
}

fn payload() -> PreparedPayload {
    PreparedPayload {
        frame: "exact prepared frame".into(),
        digest: "digest".into(),
        attribution: json!({"author":7}),
        followers: Vec::new(),
    }
}

fn path(channel: u64) -> PathBuf {
    pending_queue_file_path(&ProviderKind::Claude, "v2-owner", ChannelId::new(channel)).unwrap()
}

fn owner(channel: u64) -> Owner {
    Owner::adopt(path(channel), format!("scope-{channel}")).unwrap()
}

async fn prepare(handle: &ChannelMailboxHandle, id: u64, target: &str) -> AttemptRef {
    let target = target.to_string();
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            assert!(owner.enqueue(&item(id))?);
            let key = owner.reserve(attempt(id, &target), payload())?;
            assert_eq!(
                key.identity.primary, id,
                "retained original must not become the next executable head"
            );
            Ok(key)
        })
        .await
        .unwrap()
}

async fn snapshot(handle: &ChannelMailboxHandle) -> Value {
    handle
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap()
}

#[test]
fn v2_restart_adopts_reserved_and_unknown_without_reset_or_resend() {
    let _root = TestRuntimeRootGuard::new();
    for (index, phase) in [
        HeadPhase::Reserved,
        HeadPhase::MayHaveSent,
        HeadPhase::Unknown,
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 727230 + index as u64;
        let mut first = owner(channel);
        first.enqueue(&item(100)).unwrap();
        let key = first
            .reserve(attempt(100, "pane-restart"), payload())
            .unwrap();
        if phase != HeadPhase::Reserved {
            drop(first.arm(&key, 1000).unwrap());
            if phase == HeadPhase::Unknown {
                first.settle(&key, false, 1001).unwrap();
            }
        }
        drop(first);
        let mut restored = owner(channel);
        if phase == HeadPhase::Reserved {
            assert!(restored.snapshot.head_injection.is_none());
            assert_eq!(restored.snapshot.items.len(), 1);
        } else {
            let head = restored
                .snapshot
                .head_injection
                .as_ref()
                .expect("restart must keep the uncertain head, never make it eligible again");
            assert_eq!(head.phase, phase, "restart preserves the uncertain phase");
            assert_eq!(
                head.attempt.as_ref(),
                Some(&key.attempt),
                "restart preserves the exact attempt"
            );
            assert_eq!(head.original.message_id, 100, "restart keeps the original");
            assert_eq!(
                restored
                    .snapshot
                    .head_injection
                    .as_ref()
                    .unwrap()
                    .confirmation_deadline_ms,
                Some(31_000),
                "restart preserves effect deadline"
            );
            assert!(
                restored.arm(&key, 30_000).is_err(),
                "restart never retries an uncertain attempt"
            );
            restored.tick(30_000).unwrap();
            assert!(restored.snapshot.retained_inputs.is_empty());
            restored.tick(31_000).unwrap();
            drop(restored);
            let context = QueuePersistenceContext::new(&ProviderKind::Claude, "v2-owner", None);
            let catalog = queued_head::read_catalog(&context.provider, &context.token_hash);
            assert!(
                catalog.snapshots.contains_key(&ChannelId::new(channel)),
                "metadata-only catalog keeps retained channels"
            );
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let registry = ChannelMailboxRegistry::default();
                    let (&catalog_channel, _) = catalog
                        .snapshots
                        .iter()
                        .find(|(key, _)| key.get() == channel)
                        .unwrap();
                    let handle = registry.handle(catalog_channel);
                    handle
                        .v2_adopt(path(catalog_channel.get()), format!("scope-{channel}"))
                        .await
                        .unwrap();
                    let restored = snapshot(&handle).await;
                    assert!(restored["items"].as_array().unwrap().is_empty());
                    assert_eq!(
                        restored["retained_inputs"].as_array().unwrap().len(),
                        1,
                        "catalog metadata-only entry must reach actor adoption"
                    );
                });
        }
    }
}

#[path = "owner_tests/conservation_tests.rs"]
mod conservation_tests;
