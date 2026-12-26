use super::*;
use crate::config::TestRuntimeRootGuard;
use serde_json::{Value, json};

fn context() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "v2-compat", None)
}

fn item(channel: u64, id: u64) -> Value {
    json!({"author_id": 7, "message_id": id, "queued_generation": 5,
        "source_message_ids": [id], "channel_id": channel, "text": "original A"})
}

fn fixture(channel: u64, waiting: usize) -> Value {
    json!({"version": 2,
        "items": (0..waiting).map(|i| item(channel, 200+i as u64)).collect::<Vec<_>>(),
        "head_injection": null,
        "retained_inputs": [{"input": {
            "identity": {"primary": 100, "queued_generation": 5,
                "sources": [{"message_id": 100, "queued_generation": 5}]},
            "original": item(channel, 100), "phase": "unknown", "attempt": null,
            "payload": null, "confirmation_deadline_ms": 30_000},
            "reason": {"kind": "unconfirmed"},
            "notice": {"kind": "unconfirmed", "enqueued": false}}],
        "terminal_identities": [{"identity": {"primary": 99, "queued_generation": 5,
            "sources": [{"message_id": 99, "queued_generation": 5}]},
            "settled_at_ms": 1_000}]})
}

fn seed(channel: u64, value: &Value) -> (std::path::PathBuf, Vec<u8>) {
    let ctx = context();
    let path =
        pending_queue_file_path(&ctx.provider, &ctx.token_hash, ChannelId::new(channel)).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = serde_json::to_vec_pretty(value).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

fn run(work: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work);
}

#[test]
fn v2_clear_purge_drain_and_restore_preserve_originals_and_marker() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        for waiting in [0, 30] {
            let channel = ChannelId::new(7_272_220 + waiting as u64);
            let (path, before) = seed(channel.get(), &fixture(channel.get(), waiting));
            let marker = path.with_extension("dispatch");
            std::fs::write(&marker, b"independent marker evidence").unwrap();
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel);
            let restored = handle.hydrate_pending_queue_from_disk(context()).await;
            assert!(restored.persistence_error.is_some());
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(
                handle
                    .take_next_soft(context())
                    .await
                    .intervention
                    .is_none()
            );
            let drained = handle.restart_drain(context()).await;
            assert_eq!(drained.queued_count, 0);
            assert!(drained.persistence_error.is_none());
            let purge = handle.try_purge_queue(context(), false).await.unwrap();
            assert!(purge.queued_head_refused);
            assert_eq!(super::super::pending_queue_persistence::remove_channel_pending_queue_files_all_tokens(&ProviderKind::Claude, channel), 0);
            assert_eq!(
                std::fs::read(&marker).unwrap(),
                b"independent marker evidence"
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
            std::fs::remove_file(&marker).unwrap();

            let clear = handle.clear(context()).await;

            let after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(after["version"], 2);
            // Windows accepts visible publication without a directory flush; sync failures remain errors.
            assert!(clear.persistence.failed.is_empty());
            assert!(!clear.persistence.count_unknown);
            assert_eq!(clear.discarded_message_ids.len(), waiting + 1);
            assert_eq!(after["items"], json!([]));
            assert_eq!(after["retained_inputs"], json!([]));
            assert!(after["head_injection"].is_null());
            assert_eq!(
                after["terminal_identities"],
                fixture(channel.get(), waiting)["terminal_identities"]
            );
            assert!(!marker.exists());
        }
    });
}

fn shared_ownership_cases() -> Vec<(Value, Value)> {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../scripts/e2e/tui_relay/tests/fixtures/queue_v2_cleared_unconfirmed_cases.json"
    ))
    .unwrap();
    let list = cases["cases"].as_array().unwrap();
    assert_eq!(list.len(), 26);
    list.iter()
        .map(|case| {
            let mut snapshot = cases["base"].clone();
            for (key, value) in case["retained"].as_object().into_iter().flatten() {
                snapshot["retained_inputs"][0][key] = value.clone();
            }
            for (key, value) in case["set"].as_object().into_iter().flatten() {
                snapshot[key] = value.clone();
            }
            (case.clone(), snapshot)
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn v2_boot_recovery_uses_shared_retained_ownership_cases() {
    use super::super::pending_queue_persistence as persistence;

    let _root = TestRuntimeRootGuard::new();
    let ctx = context();
    let mut expected = Vec::new();
    assert!(
        shared_ownership_cases()[0].1["retained_inputs"][0]["input"]["original"]["channel_id"]
            == 900_000_000_008_476_231_u64,
        "shared case channel is not the synthetic fixture id"
    );
    for (index, (case, snapshot)) in shared_ownership_cases().into_iter().enumerate() {
        let channel = ChannelId::new(7_962_000 + index as u64);
        let (path, bytes) = seed(channel.get(), &snapshot);
        let read = compat::inspect(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let busy = read.v2_holds_input();
        eprintln!(
            "RETAINED_OWNERSHIP case={} rust_busy={busy}",
            case["name"].as_str().unwrap()
        );
        expected.push((channel, busy, case, path, bytes));
    }
    let adopted = persistence::v2_channels(&ctx.provider, &ctx.token_hash);
    let legacy = persistence::load_pending_queues_checked(&ctx.provider, &ctx.token_hash);
    assert!(legacy.queues.is_empty());
    for (channel, busy, case, path, bytes) in expected {
        let expected_busy = case["busy"].as_bool().unwrap();
        assert_eq!(busy, expected_busy, "ownership {}", case["name"]);
        assert_eq!(
            adopted.contains(&channel),
            expected_busy,
            "boot adoption {}",
            case["name"]
        );
        assert_eq!(
            legacy.quarantined.iter().any(|(c, _)| *c == channel),
            expected_busy,
            "legacy quarantine {}",
            case["name"]
        );
        assert_eq!(
            legacy.v2_idle.contains(&channel),
            !expected_busy,
            "idle report {}",
            case["name"]
        );
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

#[cfg(unix)]
#[test]
fn expired_unattempted_legacy_opaque_recovers_only_with_exact_terminal_proof() {
    use super::super::pending_queue_persistence as persistence;
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;

    let _root = TestRuntimeRootGuard::new();
    let ctx = context();
    let channel = ChannelId::new(7_962_794);
    let _policy = force_pre_key_hold_for_test(channel.get());
    let path = pending_queue_file_path(&ctx.provider, &ctx.token_hash, channel).unwrap();
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        handle
            .v2_adopt(path.clone(), "legacy-opaque".into())
            .await
            .unwrap();
        let original = serde_json::from_value(item(channel.get(), 100)).unwrap();
        handle
            .v2_admit_ticket(original, "old-expiry".into())
            .await
            .unwrap();
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no front")?;
                assert!(owner.grant_front(&front)?);
                owner.open_episode(&front, 1_000);
                owner.hold_refused_start(&front)?;
                owner.tick(601_000)?;
                let identity = owner.snapshot.retained_inputs[0].input.identity.clone();
                owner.attemptless_notice_enqueued(identity)
            })
            .await
            .unwrap();
    });

    let mut old: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    old["admission_binds"][0]["at"] = json!({"kind":"opaque"});
    let mut different_original = old.clone();
    different_original["retained_inputs"][0]["input"]["original"]["text"] = json!("different body");
    let mut untold = old.clone();
    untold["retained_inputs"][0]["notice"]["enqueued"] = json!(false);
    let mut attempted = old.clone();
    let golden: Value = serde_json::from_str(WRITER_V2_GOLDEN).unwrap();
    attempted["retained_inputs"][0]["input"]["attempt"] =
        golden["retained_inputs"][0]["input"]["attempt"].clone();
    attempted["retained_inputs"][0]["input"]["phase"] = json!("unknown");
    attempted["retained_inputs"][0]["reason"] = json!({"kind":"unconfirmed"});
    attempted["retained_inputs"][0]["disposition"] = Value::Null;
    attempted["retained_inputs"][0]["notice"]["kind"] = json!("unconfirmed");
    for (case, snapshot, busy) in [
        ("exact completed retention", old, false),
        (
            "opaque with another body under the same identity",
            different_original,
            true,
        ),
        ("notice still owed", untold, true),
        ("attempt result unknown", attempted, true),
    ] {
        let (path, bytes) = seed(channel.get(), &snapshot);
        let boot = persistence::load_pending_queues_checked(&ctx.provider, &ctx.token_hash);
        assert_eq!(
            boot.quarantined.iter().any(|(c, _)| *c == channel),
            busy,
            "{case}"
        );
        assert_eq!(boot.v2_idle.contains(&channel), !busy, "{case}");
        assert_eq!(
            persistence::v2_channels(&ctx.provider, &ctx.token_hash).contains(&channel),
            busy,
            "{case}"
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            bytes,
            "{case}: original and receipt stay on disk"
        );
    }
}

#[cfg(unix)]
const WRITER_V2_GOLDEN: &str = r#"{"version":2,"items":[],"head_injection":null,"retained_inputs":[{"input":{"identity":{"primary":100,"queued_generation":5,"sources":[{"message_id":100,"queued_generation":5}]},"original":{"author_id":7,"author_is_bot":false,"message_id":100,"queued_generation":5,"source_message_ids":[100],"text":"golden original","reply_context":null,"has_reply_boundary":false,"merge_consecutive":false,"channel_id":727290,"channel_name":null,"override_channel_id":null},"phase":"may_have_sent","attempt":{"nonce":"golden-nonce","provider":"codex","target":{"host":"tmux","owner":"golden-pane","root":"/test","execution_nonce":"execution"},"source":{"kind":"existing","session_id":"native","transcript":"/test/rollout","file":[1,2],"offset":20}},"payload":{"frame":"golden frame","digest":"digest","attribution":{}},"confirmation_deadline_ms":30000},"reason":{"kind":"unconfirmed"},"notice":{"kind":"unconfirmed","enqueued":false}}],"terminal_identities":[],"namespace":"golden","admission_sequence":1}"#;

// Keep the fixed writer golden inspectable when optional fields are absent.
#[cfg(unix)]
#[test]
fn v2_writer_golden_remains_inspectable_as_read_only_and_new_fields_default() {
    let _root = TestRuntimeRootGuard::new();
    let expected: Value = serde_json::from_str(WRITER_V2_GOLDEN).unwrap();
    let ctx = context();
    let path =
        pending_queue_file_path(&ctx.provider, &ctx.token_hash, ChannelId::new(727290)).unwrap();
    let mut owner = v2::Owner::adopt(path.clone(), "golden".into()).unwrap();
    let input = &expected["retained_inputs"][0]["input"];
    owner
        .enqueue_fixture(&serde_json::from_value(input["original"].clone()).unwrap())
        .unwrap();
    let key = owner
        .reserve(
            serde_json::from_value(input["attempt"].clone()).unwrap(),
            serde_json::from_value(input["payload"].clone()).unwrap(),
        )
        .unwrap();
    drop(owner.arm(&key, 0).unwrap());
    owner.tick(30_000).unwrap();
    let bytes = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&bytes).unwrap(),
        expected,
        "V2 writer output must match the fixed compatibility golden"
    );
    assert!(matches!(
        compat::inspect(&bytes).unwrap(),
        compat::SnapshotRead::ReadOnlyV2(_)
    ));
    let mut older = expected;
    older.as_object_mut().unwrap().remove("namespace");
    older.as_object_mut().unwrap().remove("admission_sequence");
    assert!(
        matches!(
            compat::inspect(&older.to_string()).unwrap(),
            compat::SnapshotRead::ReadOnlyV2(_)
        ),
        "new V2 fields require serde defaults"
    );
}

#[test]
fn ownerless_v2_queue_keeps_a_new_input_and_its_retained_record() {
    use super::super::pending_queue_persistence as persistence;

    let _root = TestRuntimeRootGuard::new();
    let agy = QueuePersistenceContext::new(&ProviderKind::Antigravity, "v2-compat", None);
    let channel = ChannelId::new(7_299_010);
    let path = pending_queue_file_path(&agy.provider, &agy.token_hash, channel).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seeded = fixture(channel.get(), 0);
    std::fs::write(&path, serde_json::to_vec_pretty(&seeded).unwrap()).unwrap();
    run(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        handle.v2_ensure_drained(&agy, channel).await.unwrap();
        let input = serde_json::from_value(item(channel.get(), 301)).unwrap();
        let queued = handle.v2_admit_ticket(input, "agy-301".into()).await;
        assert_eq!(queued.unwrap(), v2::source_admission::Admitted::Queued);
        let after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["version"], 2);
        assert_eq!(after["items"][0]["message_id"], 301);
        assert_eq!(after["retained_inputs"].as_array().unwrap().len(), 1);
        assert_eq!(
            after["retained_inputs"][0]["input"]["original"]["message_id"],
            100
        );
        assert_eq!(after["terminal_identities"], seeded["terminal_identities"]);
        let held = super::super::v2_held_sources(&agy.provider, &agy.token_hash, channel);
        assert!(held.owed.contains(&100) && held.owed.contains(&301));

        let (queues, owners) = persistence::boot_queue_channels(&agy.provider, &agy.token_hash);
        if cfg!(unix) {
            assert!(queues.is_empty());
            assert_eq!(owners, [channel]);
        } else {
            assert_eq!(queues, [channel]);
            assert!(owners.is_empty());
        }
        let restarted = ChannelMailboxRegistry::default().handle(channel);
        restarted.v2_ensure_drained(&agy, channel).await.unwrap();
        let taken = restarted.v2_request(|slot| Ok(slot.as_ref().unwrap().front()));
        let taken = taken.await.unwrap().map(|(_, input)| input.message_id);
        assert_eq!(taken, Some(301));
        assert!(restarted.take_next_soft(agy).await.intervention.is_none());
    });
}

fn seed_ownerless(
    channel: ChannelId,
    value: &Value,
) -> (QueuePersistenceContext, std::path::PathBuf, Vec<u8>) {
    let agy = QueuePersistenceContext::new(&ProviderKind::Antigravity, "v2-compat", None);
    let path = pending_queue_file_path(&agy.provider, &agy.token_hash, channel).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = serde_json::to_vec_pretty(value).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    (agy, path, bytes)
}

#[test]
fn ownerless_v2_queue_refuses_a_purge_and_keeps_its_file() {
    let _root = TestRuntimeRootGuard::new();
    let channel = ChannelId::new(7_299_020);
    let (agy, path, before) = seed_ownerless(channel, &fixture(channel.get(), 1));
    run(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let purge = handle.try_purge_queue(agy, false).await.unwrap();
        assert!(purge.queued_head_refused);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    });
}

#[test]
fn ownerless_v2_queue_clear_discards_retained_then_accepts_new_input() {
    let _root = TestRuntimeRootGuard::new();
    let channel = ChannelId::new(7_299_040);
    let (agy, path, _) = seed_ownerless(channel, &fixture(channel.get(), 0));
    run(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let cleared = handle.clear(agy.clone()).await;
        assert!(
            cleared.persistence.failed.is_empty(),
            "{:?}",
            cleared.persistence.failed
        );
        assert_eq!(cleared.discarded_message_ids, [MessageId::new(100)]);
        if path.exists() {
            let empty: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(empty["items"], json!([]));
            assert!(
                empty["retained_inputs"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
            );
        }
        let input = serde_json::from_value(item(channel.get(), 301)).unwrap();
        let queued = handle.v2_admit_ticket(input, "agy-301".into()).await;
        assert_eq!(queued.unwrap(), v2::source_admission::Admitted::Queued);
        assert!(matches!(
            handle.agy_queue_evidence(agy.clone()).await,
            Ok(crate::services::tui_o::store::agy_delivery::QueueEvidence::DurableHandoff)
        ));
        let restarted = ChannelMailboxRegistry::default().handle(channel);
        restarted.v2_ensure_drained(&agy, channel).await.unwrap();
        let front = restarted.v2_request(|slot| Ok(slot.as_ref().unwrap().front()));
        let front = front.await.unwrap().map(|(_, input)| input.message_id);
        assert_eq!(front, Some(301));
    });
}

#[test]
fn ownerless_v2_queue_clear_rejects_future_version_without_discarding() {
    let _root = TestRuntimeRootGuard::new();
    let channel = ChannelId::new(7_299_050);
    let mut future = fixture(channel.get(), 0);
    future["version"] = json!(99);
    let (agy, path, before) = seed_ownerless(channel, &future);
    run(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let cleared = handle.clear(agy).await;
        assert_eq!(cleared.persistence.failed, ["queue_read_only"]);
        assert_eq!(std::fs::read(path).unwrap(), before);
    });
}
