// Windows has no directory fsync, so the queued V2 owner these tests adopt refuses every commit.
#![cfg(unix)]

use crate::config::TestRuntimeRootGuard;
use crate::services::discord::runtime_store::discord_pending_queue_root;
use crate::services::turn_orchestrator::queued_head::v2::origin::*;
use crate::services::turn_orchestrator::queued_head::v2_types::{
    AttemptIdentity, AttemptSource, PreparedPayload, TargetIdentity,
};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};
use poise::serenity_prelude::{ChannelId, MessageId};
use serde_json::{Value, json};
use std::path::PathBuf;

fn original(channel: u64, id: u64) -> crate::services::turn_orchestrator::PendingQueueItem {
    serde_json::from_value(
        json!({"author_id":1,"message_id":id,"source_message_ids":[id],
        "channel_id":channel,"queued_generation":5,"text":format!("input {id}")}),
    )
    .unwrap()
}

/// The provenance a headless start keeps, naming `origin` when it has one.
fn provenance(origin: Option<&str>) -> Value {
    let metadata = origin.map(|o| json!({"human_input": {"origin_id": o}}));
    json!({"origin":"headless","metadata":metadata})
}

async fn owner(registry: &ChannelMailboxRegistry, channel: u64) -> (ChannelMailboxHandle, PathBuf) {
    let dir = discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join("owed");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{channel}.json"));
    let handle = registry.handle(ChannelId::new(channel));
    handle.v2_adopt(path.clone(), "owed".into()).await.unwrap();
    (handle, path)
}

async fn admit(handle: &ChannelMailboxHandle, channel: u64, id: u64, origin: Option<&str>) {
    let ticket = format!("ticket-{id}");
    let admitted =
        handle.v2_admit_ticket_with_context(original(channel, id), ticket, provenance(origin));
    admitted.await.unwrap();
}

fn on_disk(path: &PathBuf) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn owed(snapshot: &Value) -> Vec<(u64, String, String)> {
    let list = snapshot["owed_drop_receipts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    (list.iter())
        .map(|o| {
            (
                o["message_id"].as_u64().unwrap(),
                o["origins"][0].to_string(),
                o["outcome"].to_string(),
            )
        })
        .collect()
}

fn waiting(channel: u64, origin: &str) -> Option<Waiting> {
    waiting_origin("claude", channel, origin).unwrap()
}

/// A cancel or clear owes each removed origin in its removing commit, never an origin-less input;
/// only an exact ack clears it, and an empty set keeps the file in the shape an older build reads.
#[tokio::test]
async fn removed_origins_are_owed_by_the_removing_commit_until_acked() {
    let _root = TestRuntimeRootGuard::new();
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_340_301);
    let (handle, path) = owner(&registry, channel).await;
    admit(&handle, channel, 11, Some("o-11")).await;
    admit(&handle, channel, 12, Some("o-12")).await;
    admit(&handle, channel, 13, None).await;
    assert_eq!(waiting(channel, "o-11"), Some(Waiting::Accepted));
    assert_eq!(waiting(channel, "o-unknown"), None);

    let cancel = handle.cancel_queued_primary_message(MessageId::new(11), ctx());
    assert!(cancel.await.removed.is_some());
    let disk = on_disk(&path);
    assert_eq!(
        owed(&disk),
        [(11, "\"o-11\"".into(), "\"cancelled\"".into())]
    );
    let Some(Waiting::Owed(first)) = waiting(channel, "o-11") else {
        panic!("a cancelled origin is owed in the file");
    };
    assert_eq!(waiting(channel, "o-12"), Some(Waiting::Accepted));

    let cleared = handle.clear(ctx()).await;
    assert_eq!(cleared.discarded_message_ids.len(), 2);
    let disk = on_disk(&path);
    let ids: Vec<u64> = owed(&disk).iter().map(|o| o.0).collect();
    assert_eq!(ids, [11, 12], "the origin-less input owes nothing");
    assert!(disk["items"].as_array().unwrap().is_empty());

    let ack =
        handle.v2_request(move |slot| slot.as_mut().ok_or("no owner")?.ack_owed_drops(&[first]));
    ack.await.unwrap();
    assert_eq!(waiting(channel, "o-11"), None);
    assert!(matches!(waiting(channel, "o-12"), Some(Waiting::Owed(_))));
    let rest = handle.v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops()));
    let rest = rest.await.unwrap();
    let ack = handle.v2_request(move |slot| slot.as_mut().ok_or("no owner")?.ack_owed_drops(&rest));
    ack.await.unwrap();
    assert!(on_disk(&path).get("owed_drop_receipts").is_none());
}

#[tokio::test]
async fn cancel_queued_by_origin_owes_only_the_matching_delegation() {
    let _root = TestRuntimeRootGuard::new();
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_340_308);
    let (handle, path) = owner(&registry, channel).await;
    let minted = "dlg:minted-worker";
    let public = "caller-origin";
    let reference = format!("dlg:ref:{}", "a".repeat(64));
    admit(&handle, channel, 41, Some(minted)).await;
    admit(&handle, channel, 42, Some(public)).await;
    assert!(
        handle
            .cancel_queued_by_origin(public.into(), Some(reference.clone()), None)
            .await
            .unwrap()
            .removed
            .is_none()
    );
    let context = json!({"origin":"headless","metadata":{
        "human_input":{"origin_id":public},"delegation_receipt_ref":reference
    }});
    handle
        .v2_admit_ticket_with_context(original(channel, 43), "bound-43".into(), context)
        .await
        .unwrap();
    let cancelled = handle
        .cancel_queued_by_origin(public.into(), Some(reference.clone()), None)
        .await
        .unwrap()
        .removed
        .unwrap();
    assert_eq!(cancelled.message_id.get(), 43);
    assert!(
        matches!(waiting(channel, &reference), Some(Waiting::Owed(ref item))
        if item.message_id == 43 && item.outcome == crate::db::turns::TerminalOutcome::Cancelled)
    );
    assert_eq!(waiting(channel, minted), Some(Waiting::Accepted));
    let cancelled = handle
        .cancel_queued_by_origin(minted.into(), None, None)
        .await
        .unwrap()
        .removed
        .unwrap();
    assert_eq!(cancelled.message_id.get(), 41);
    assert!(
        handle
            .cancel_queued_by_origin(minted.into(), None, None)
            .await
            .unwrap()
            .removed
            .is_none()
    );
    let disk = on_disk(&path);
    let remaining = disk["items"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["message_id"], 42);
    assert_eq!(owed(&disk).len(), 2);
}

#[tokio::test]
async fn recorded_acp_legacy_queue_removes_and_owes_only_verified_origins() {
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{
        QueuePersistenceContext, SourceMessageQueuedGeneration, pending_queue_item_to_intervention,
    };
    let _root = TestRuntimeRootGuard::new();
    let channel = ChannelId::new(7_340_310);
    let persistence =
        QueuePersistenceContext::new(&ProviderKind::Antigravity, "agy-origin-cancel", None);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(channel);
    let active = std::sync::Arc::new(CancelToken::new());
    assert!(
        mailbox
            .try_start_turn(
                active.clone(),
                poise::serenity_prelude::UserId::new(1),
                MessageId::new(90)
            )
            .await
    );
    let minted = "dlg:17:0123456789abcdef:agy-worker";
    let reference = format!("dlg:ref:{}", "b".repeat(64));
    let proof = |origin| waiting_origin("antigravity", channel.get(), origin).unwrap();
    for (id, origin) in [
        (51, minted),
        (52, "caller-public"),
        (53, reference.as_str()),
    ] {
        let item = original(channel.get(), id);
        let mut item = pending_queue_item_to_intervention(
            item,
            std::time::SystemTime::now(),
            std::time::Instant::now(),
        );
        let mut source = SourceMessageQueuedGeneration::user_instruction(MessageId::new(id), 5);
        source.origin_id = Some(origin.into());
        source.origin = Some("http_start".into());
        item.source_message_queued_generations = vec![source];
        assert!(mailbox.enqueue(item, persistence.clone()).await.enqueued);
    }
    for (origin, reference, id) in [
        (minted, None, 51),
        ("caller-public", Some(reference.clone()), 53),
    ] {
        let exact = reference.as_deref().unwrap_or(origin);
        assert_eq!(proof(exact), Some(Waiting::Accepted));
        let result = mailbox
            .cancel_queued_by_origin(origin.into(), reference.clone(), Some(persistence.clone()))
            .await
            .unwrap();
        assert_eq!(result.removed.unwrap().message_id.get(), id);
        assert!(
            matches!(proof(exact), Some(Waiting::Owed(ref owed)) if owed.message_id == id && owed.outcome == crate::db::turns::TerminalOutcome::Cancelled)
        );
        assert!(
            mailbox
                .cancel_queued_by_origin(origin.into(), reference, Some(persistence.clone()))
                .await
                .unwrap()
                .removed
                .is_none()
        );
    }
    assert!(!active.cancelled.load(std::sync::atomic::Ordering::Acquire));
    let remaining = mailbox.snapshot().await.intervention_queue;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].message_id.get(), 52);
    assert_eq!(proof("caller-public"), Some(Waiting::Accepted));

    let restored = ChannelMailboxRegistry::default().handle(channel);
    assert!(
        restored
            .hydrate_pending_queue_from_disk(persistence)
            .await
            .persistence_error
            .is_none()
    );
    let owed = restored.legacy_owed_drops(Vec::new()).await.unwrap();
    assert_eq!(owed.len(), 2);
    assert!(restored.legacy_owed_drops(owed).await.unwrap().is_empty());
    assert_eq!(proof(minted), None);
    assert_eq!(proof(&reference), None);
    assert_eq!(proof("caller-public"), Some(Waiting::Accepted));
}

fn attempt(nonce: &str) -> AttemptIdentity {
    AttemptIdentity {
        nonce: nonce.into(),
        provider: "claude".into(),
        target: TargetIdentity {
            host: "tmux".into(),
            owner: "owed-pane".into(),
            root: "/test".into(),
            execution_nonce: "execution".into(),
        },
        source: AttemptSource::Existing {
            session_id: "native".into(),
            transcript: "/test/rollout".into(),
            file: [1, 2],
            offset: 0,
        },
    }
}

/// Reserves the head under `nonce` and returns the owner's refusal of it as proven unsent.
async fn refuse_head(
    handle: &ChannelMailboxHandle,
    channel: u64,
    nonce: &str,
    veto: &str,
) -> Value {
    let attempt = attempt(nonce);
    let key = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let payload = PreparedPayload {
            frame: "frame".into(),
            digest: "digest".into(),
            attribution: json!({}),
            followers: Vec::new(),
        };
        let key = owner.reserve(attempt, payload)?;
        drop(owner.arm(&key, 0)?);
        serde_json::to_value(&key).map_err(|e| e.to_string())
    });
    let key = key.await.unwrap();
    let veto = veto.to_string();
    let target = json!({"host":"none","_attempt":key.clone()});
    let (_, proof) = crate::services::claude_tui::owner_input::capture_scope(
        "claude".into(),
        target,
        channel,
        std::sync::Arc::new(|_| Ok(())),
        std::sync::Arc::new(|_, _| Ok(())),
        std::sync::Arc::new(|_| Ok(())),
        || crate::services::claude_tui::owner_input::vetoed(&veto),
    );
    let proof = proof.expect("a veto before any key proves not-sent");
    let retain_key = key.clone();
    let retained = handle.v2_request(move |slot| {
        let key = serde_json::from_value(retain_key).map_err(|e| e.to_string())?;
        slot.as_mut()
            .ok_or("no owner")?
            .retain_not_sent(&key, proof)
    });
    retained.await.unwrap();
    key
}

fn ctx() -> crate::services::turn_orchestrator::QueuePersistenceContext {
    let provider = crate::services::provider::ProviderKind::Claude;
    crate::services::turn_orchestrator::QueuePersistenceContext::new(&provider, "owed", None)
}

/// Telling a refused input owes at most once: a permanent refusal was owed when retained, and a
/// repeated notice owes nothing after the receipt is settled, so its time stays the first one.
#[tokio::test(flavor = "current_thread")]
async fn a_repeated_notice_never_owes_a_settled_refusal_again_pg() {
    let _root = TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_340_307);
    let (handle, path) = owner(&registry, channel).await;
    let id = ChannelId::new(channel);
    let settle = || crate::services::queue::settle_v2_drops(Some(&pool), &handle, "claude", id);
    let confirmed = |message: u64| {
        let sql = "SELECT terminal_confirmed_at FROM turns WHERE turn_id = $1";
        let read = sqlx::query_scalar(sql).bind(format!("discord:{channel}:{message}"));
        async { read.fetch_one(&pool).await.unwrap() }
    };
    let tell = |key: Value| {
        handle.v2_request(move |slot| {
            let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
            slot.as_mut().ok_or("no owner")?.notice_enqueued(&key)
        })
    };
    for (message, veto) in [(71, "InvalidInput"), (72, "pane_busy")] {
        admit(&handle, channel, message, Some(&format!("o-{message}"))).await;
        let key = refuse_head(&handle, channel, &format!("nonce-{message}"), veto).await;
        if veto == "pane_busy" {
            tell(key.clone()).await.unwrap();
        }
        settle().await;
        assert!(owed(&on_disk(&path)).is_empty(), "{veto}");
        let first: chrono::DateTime<chrono::Utc> = confirmed(message).await;
        for _ in 0..2 {
            tell(key.clone()).await.unwrap();
            assert_eq!(owed(&on_disk(&path)), [], "{veto}");
        }
        settle().await;
        assert_eq!(confirmed(message).await, first, "{veto}");
    }
    pool.close().await;
    db.drop().await;
}
