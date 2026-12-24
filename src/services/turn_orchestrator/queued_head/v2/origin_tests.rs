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
async fn an_origin_cancel_removes_and_owes_only_its_own_waiting_input() {
    use crate::services::turn_orchestrator::QueuedCancelTarget;
    let _root = TestRuntimeRootGuard::new();
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_340_302);
    let (handle, path) = owner(&registry, channel).await;
    admit(&handle, channel, 21, Some("o-21")).await;
    admit(&handle, channel, 22, Some("o-22")).await;
    let cancel = |origin: &str| {
        let target = QueuedCancelTarget::Origin(origin.to_string());
        handle.cancel_queued_primary_message(target, ctx())
    };
    let missed = cancel("o-absent").await;
    assert!(missed.removed.is_none() && missed.persistence_error.is_none());
    let removed = cancel("o-22").await.removed.unwrap();
    assert_eq!(removed.message_id, MessageId::new(22));
    let owes = [(22, "\"o-22\"".into(), "\"cancelled\"".into())];
    assert_eq!(owed(&on_disk(&path)), owes);
    assert_eq!(waiting(channel, "o-21"), Some(Waiting::Accepted));
    assert!(cancel("o-22").await.removed.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn an_origin_cancel_in_a_refused_unit_takes_only_the_member_it_names() {
    use crate::services::turn_orchestrator::QueuedCancelTarget;
    let _root = TestRuntimeRootGuard::new();
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_340_303);
    let (handle, path) = owner(&registry, channel).await;
    admit(&handle, channel, 31, None).await;
    admit(&handle, channel, 32, Some("o-32")).await;
    let followers = vec![original(channel, 32)];
    refuse_head(&handle, channel, "nonce-31", "pane_busy", followers).await;
    let disk = on_disk(&path);
    assert_eq!(disk["retained_inputs"].as_array().unwrap().len(), 1);

    let target = QueuedCancelTarget::Origin("o-32".into());
    let cancelled = handle.cancel_queued_primary_message(target, ctx()).await;
    assert_eq!(cancelled.removed.unwrap().message_id, MessageId::new(32));
    let disk = on_disk(&path);
    assert_eq!(
        owed(&disk),
        [(32, "\"o-32\"".into(), "\"cancelled\"".into())]
    );
    let left: Vec<_> = (disk["items"].as_array().unwrap().iter())
        .map(|item| item["message_id"].as_u64())
        .collect();
    assert_eq!(left, [Some(31)]);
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

#[tokio::test]
async fn a_sent_input_reads_running_until_its_attempt_settles() {
    let _root = TestRuntimeRootGuard::new();
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_340_341);
    let (handle, _) = owner(&registry, channel).await;
    admit(&handle, channel, 41, Some("o-41")).await;
    admit(&handle, channel, 42, Some("o-42")).await;
    let reserved = handle.v2_request(|slot| {
        let payload = PreparedPayload {
            frame: "frame".into(),
            digest: "digest".into(),
            attribution: json!({}),
            followers: Vec::new(),
        };
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.reserve(attempt("nonce-41"), payload)
    });
    let key = reserved.await.unwrap();
    assert_eq!(waiting(channel, "o-41"), Some(Waiting::Accepted));

    let running = Some(Waiting::Running { message_id: 41 });
    let sent = key.clone();
    let armed = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.arm(&sent, 0).map(drop)
    });
    armed.await.unwrap();
    assert_eq!(waiting(channel, "o-41"), running);

    let held = key.clone();
    let retained = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.retain_native_custody(&held, std::slice::from_ref(&held.identity))
    });
    retained.await.unwrap();
    assert_eq!(waiting(channel, "o-41"), running);

    let settled = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.settle_native(&key, std::slice::from_ref(&key.identity), 0)
    });
    settled.await.unwrap();
    assert_eq!(waiting(channel, "o-41"), None);
    assert_eq!(waiting(channel, "o-42"), Some(Waiting::Accepted));
}

/// Reserves the head under `nonce` and returns the owner's refusal of it as proven unsent.
async fn refuse_head(
    handle: &ChannelMailboxHandle,
    channel: u64,
    nonce: &str,
    veto: &str,
    followers: Vec<crate::services::turn_orchestrator::PendingQueueItem>,
) -> Value {
    let attempt = attempt(nonce);
    let key = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let payload = PreparedPayload {
            frame: "frame".into(),
            digest: "digest".into(),
            attribution: json!({}),
            followers,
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
        let key = refuse_head(
            &handle,
            channel,
            &format!("nonce-{message}"),
            veto,
            Vec::new(),
        )
        .await;
        if veto == "pane_busy" {
            tell(key.clone()).await.unwrap();
        }
        settle().await;
        assert!(owed(&on_disk(&path)).is_empty(), "{veto}");
        let first: chrono::DateTime<chrono::Utc> = confirmed(message).await;
        let kept: Option<String> =
            sqlx::query_scalar("SELECT retained_reason FROM turns WHERE turn_id = $1")
                .bind(format!("discord:{channel}:{message}"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kept, Some(format!("known_not_sent: vetoed: {veto}")));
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

#[tokio::test]
async fn an_original_answered_before_is_told_once_and_a_clear_ends_it_after_a_restart() {
    let _root = TestRuntimeRootGuard::new();
    for (channel, sources, uploads) in [
        (7_340_331, json!([31]), json!([])),
        (7_340_332, json!([31, 32]), json!(["upload"])),
    ] {
        let (handle, _) = owner(&ChannelMailboxRegistry::default(), channel).await;
        let mut item = serde_json::to_value(original(channel, 31)).unwrap();
        item["source_message_ids"] = sources;
        item["pending_uploads"] = uploads;
        let item = serde_json::from_value(item).unwrap();
        let ticket = "ticket-31".to_owned();
        let admitted = handle.v2_admit_ticket_with_context(item, ticket, provenance(Some("o-31")));
        admitted.await.unwrap();
        let told = handle.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let attempt = AttemptIdentity {
                nonce: "answered".into(),
                provider: "claude".into(),
                target: TargetIdentity {
                    host: "herdr".into(),
                    owner: "answered".into(),
                    root: "/test".into(),
                    execution_nonce: "run".into(),
                },
                source: AttemptSource::PreSource {
                    expected_session_id: None,
                    expected_transcript: None,
                    binding_watermark: None,
                },
            };
            let payload = PreparedPayload {
                frame: "frame".into(),
                digest: "digest".into(),
                attribution: json!({}),
                followers: Vec::new(),
            };
            let key = owner.reserve(attempt, payload)?;
            let now = chrono::Utc::now().timestamp_millis() as u64;
            owner.retain_settled(&key, &[(31, "BelowFloor".into())], now)?;
            let kept = owner.json()?["retained_inputs"].clone();
            assert_eq!(kept.as_array().map(Vec::len), Some(1), "{kept}");
            assert_eq!(kept[0]["notice"]["enqueued"], false);
            assert!(owner.front().is_none());
            owner.attemptless_notice_enqueued(key.identity)
        });
        told.await.unwrap();
        drop(handle);

        let (handle, path) = owner(&ChannelMailboxRegistry::default(), channel).await;
        assert_eq!(
            on_disk(&path)["retained_inputs"][0]["notice"]["enqueued"],
            true
        );
        assert!(!matches!(waiting(channel, "o-31"), Some(Waiting::Accepted)));
        let cleared = handle.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            assert!(owner.front().is_none());
            let channel = ChannelId::new(channel);
            let (fence, settled) = owner.capture_native_clear(&ctx(), channel, |_| false)?;
            let request = uuid::Uuid::new_v4();
            owner.remove_native_clear(&ctx(), channel, request, &fence, &settled)
        });
        cleared.await.unwrap();
        let disk = on_disk(&path);
        let kept = disk["retained_inputs"].as_array();
        assert!(kept.is_none_or(Vec::is_empty), "{disk}");
        assert!(!matches!(waiting(channel, "o-31"), Some(Waiting::Accepted)));
    }
}
