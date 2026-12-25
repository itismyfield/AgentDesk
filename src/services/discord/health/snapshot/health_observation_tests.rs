//! The health snapshot against mailbox actors the scheduler has not reached: each such actor
//! lives on a runtime nothing drives until the test lets it, the shape of a busy dcserver.

use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude::ChannelId;
use serde_json::Value;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use super::pg_tests::runtime as main_runtime;
use crate::services::discord::health::{
    HealthRegistry, build_health_snapshot, build_public_health_snapshot,
};
use crate::services::discord::host_teardown_gate::test_support::nameless_turn;
use crate::services::discord::{self, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, Frame, FrameHash, SettlementEvent, Ticket,
};

const BUDGET: Duration = Duration::from_secs(2);

/// A runtime whose tasks run only while something drives it.
pub(crate) fn parked_runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Starts a turn on `channel` whose mailbox actor lives on `parked`.
pub(crate) fn parked_turn(parked: &Runtime, shared: &Arc<SharedData>, channel: ChannelId) {
    parked.block_on(nameless_turn(shared, channel));
}

/// Drives a parked runtime on its own thread from `after` until dropped, then drops it.
pub(crate) struct Driver {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<Runtime>>,
}

impl Driver {
    /// Actors on `parked` answer from `after` until the driver is dropped.
    pub(crate) fn answer_from(parked: Runtime, after: Duration) -> Self {
        let (stop, stopped) = oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(after);
            parked.block_on(async move {
                let _ = stopped.await;
            });
            parked
        });
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

fn channel(base: u64, n: u64) -> ChannelId {
    ChannelId::new(base + n)
}

async fn provider(registry: &HealthRegistry, name: &str) -> Arc<SharedData> {
    let shared = discord::make_shared_data_for_tests();
    registry.register(name.to_string(), shared.clone()).await;
    shared
}

/// The detail snapshot and how long it took; a snapshot still running after 6s fails the test.
async fn detail(registry: &HealthRegistry) -> (Value, Duration) {
    let started = Instant::now();
    let snapshot = tokio::time::timeout(Duration::from_secs(6), build_health_snapshot(registry))
        .await
        .expect("the health snapshot must finish");
    (serde_json::to_value(snapshot).unwrap(), started.elapsed())
}

pub(crate) fn mailbox<'a>(
    json: &'a Value,
    provider: &str,
    channel: ChannelId,
) -> Option<&'a Value> {
    json["mailboxes"]
        .as_array()?
        .iter()
        .find(|entry| entry["provider"] == provider && entry["channel_id"] == channel.get())
}

/// `(provider, channel, read)` of every mailbox read the snapshot reports unanswered.
pub(crate) fn read_failures(json: &Value) -> Vec<(String, u64, String)> {
    json["mailbox_observation_failures"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|failure| {
            assert_eq!(failure["observation_failure"], "unreachable");
            (
                failure["provider"].as_str().unwrap().to_string(),
                failure["channel_id"].as_u64().unwrap(),
                failure["read"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn failed(provider: &str, channel: ChannelId, read: &str) -> (String, u64, String) {
    (provider.to_string(), channel.get(), read.to_string())
}

pub(crate) fn reasons(json: &Value) -> Vec<String> {
    json["degraded_reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|reason| reason.as_str().map(str::to_string))
        .collect()
}

fn provider_entry<'a>(json: &'a Value, name: &str) -> &'a Value {
    json["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap()
}

#[test]
fn health_mailbox_omits_retired_stall_shadow_verdict() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    main_runtime().block_on(async {
        let registry = HealthRegistry::new();
        let shared = provider(&registry, "claude").await;
        let channel = channel(6_871_350_000, 1);
        nameless_turn(&shared, channel).await;

        let (json, _) = detail(&registry).await;
        let entry = mailbox(&json, "claude", channel).expect("active mailbox in health detail");
        assert_eq!(entry["agent_turn_status"], "active");
        assert_eq!(entry["relay_stall_state"], "orphan_pending_token");
        assert!(entry.get("stall_shadow_verdict").is_none());
    });
}

#[test]
fn health_detail_names_the_reserved_front_and_not_the_input_before_it() {
    use poise::serenity_prelude::MessageId;
    use serde_json::json;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let registry = HealthRegistry::new();
    main_runtime().block_on(async {
        let shared = provider(&registry, "claude").await;
        let (channel, stalled) = (channel(6_871_360_000, 1), channel(6_871_360_000, 2));
        let claude = ProviderKind::Claude;
        let persistence = discord::queue_dispatch::persistence_context(&shared, &claude, channel);
        let handle = shared.mailboxes.handle(channel);
        handle
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let queued = handle.v2_request(move |slot| {
            for id in [11, 12] {
                let item = json!({"author_id":7,"message_id":id,"channel_id":channel.get(),
                    "queued_generation":5,"text":"waiting"});
                let item = serde_json::from_value(item).unwrap();
                assert!(slot.as_mut().unwrap().enqueue(&item)?);
            }
            Ok(())
        });
        queued.await.unwrap();
        let front = |json: &Value| {
            let entry = mailbox(json, "claude", channel).unwrap();
            (entry["front_wait"].clone(), entry["queue_depth"].clone())
        };
        let (before, _) = detail(&registry).await;
        let first = json!({"message_id":11,"queued_generation":5,"state":null});
        assert_eq!(front(&before), (first, json!(2)));

        let cancelled = handle.cancel_queued_primary_message(MessageId::new(11), persistence);
        assert!(cancelled.await.removed.is_some());
        let reserved = handle.v2_request(|slot| {
            let attempt = json!({"nonce":"stuck","provider":"claude",
                "target":{"host":"herdr","owner":"front-wait","root":"/test","execution_nonce":"e"},
                "source":{"kind":"pre_source"}});
            let payload = json!({"frame":"waiting","digest":"","attribution":{},"followers":[]});
            let attempt = serde_json::from_value(attempt).unwrap();
            let payload = serde_json::from_value(payload).unwrap();
            slot.as_mut().unwrap().reserve(attempt, payload).map(drop)
        });
        reserved.await.unwrap();
        shared.mailboxes.insert_silent_for_test(stalled);
        let (stuck, _) = detail(&registry).await;
        let second = json!({"message_id":12,"queued_generation":5,"state":"HeadInjection"});
        assert_eq!(front(&stuck), (second, json!(1)));
        let unanswered = vec![failed("claude", stalled, "snapshot")];
        assert_eq!(read_failures(&stuck), unanswered);
    });
}

#[test]
fn health_detail_reports_persisted_queue_holds_input() {
    use crate::services::turn_orchestrator::pending_queue_file_path;
    use serde_json::json;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../../../scripts/e2e/tui_relay/tests/fixtures/queue_v2_cleared_unconfirmed_cases.json"
    ))
    .unwrap();
    let base = fixtures["base"].clone();
    let mut waiting = base.clone();
    waiting["items"] = fixtures["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "waiting_item")
        .unwrap()["set"]["items"]
        .clone();
    let mut cleared_bind = base.clone();
    cleared_bind["admission_binds"] = json!([
        {"receipt": "tk:discord-r0", "at": {"kind": "settled", "attempt": "a0", "source": null, "settled_at_ms": 1}},
        {"receipt": "tk:discord-cleared", "at": {"kind": "queued", "index": 0, "item": "987bcf2c"}}
    ]);
    cleared_bind["retained_inputs"] = json!([]);
    let legacy_item = json!([{"author_id": 7, "message_id": 1, "queued_generation": 5,
        "source_message_ids": [1], "channel_id": 1, "text": "legacy"}]);
    let cases = [
        (true, Some(waiting.to_string()), Value::Bool(true)),
        (true, Some(base.to_string()), Value::Bool(false)),
        (true, None, Value::Bool(false)),
        (true, Some("{".to_string()), Value::Null),
        (true, Some(legacy_item.to_string()), Value::Bool(true)),
        (false, Some(waiting.to_string()), Value::Bool(true)),
        (false, Some(base.to_string()), Value::Bool(false)),
        (false, Some(cleared_bind.to_string()), Value::Bool(false)),
        (false, Some("[]".to_string()), Value::Bool(false)),
        (false, Some(legacy_item.to_string()), Value::Bool(true)),
        (false, Some("{".to_string()), Value::Null),
    ];

    let registry = HealthRegistry::new();
    main_runtime().block_on(async {
        let shared = provider(&registry, "claude").await;
        for (index, (with_mailbox, content, _)) in cases.iter().enumerate() {
            let channel = channel(6_871_300_000, index as u64);
            if *with_mailbox {
                shared.mailboxes.handle(channel);
            }
            if let Some(content) = content {
                let path =
                    pending_queue_file_path(&shared.provider, &shared.token_hash, channel).unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content).unwrap();
            }
        }
        let (json, _) = detail(&registry).await;
        let persisted = &json["persisted_queues"]["claude"];
        for (index, (with_mailbox, content, expected)) in cases.iter().enumerate() {
            let channel = channel(6_871_300_000, index as u64);
            let key = channel.get().to_string();
            let reported = persisted.get(&key).cloned().unwrap_or(Value::Bool(false));
            assert_eq!(&reported, expected, "persisted case {index}");
            assert_eq!(
                persisted.get(&key).is_some(),
                content.is_some(),
                "listed case {index}"
            );
            let entry = mailbox(&json, "claude", channel);
            assert_eq!(entry.is_some(), *with_mailbox, "mailbox case {index}");
            if let Some(entry) = entry {
                assert_eq!(
                    entry.get("queue_holds_input"),
                    Some(expected),
                    "mailbox case {index}"
                );
            }
        }
    });
}

/// Two stalled actors and three answering ones over two providers: the answering ones keep their
/// entries, the stalled ones are named and never read as idle, and the build ends in time.
#[test]
fn health_snapshot_parallel_actors_keep_other_channels() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let main = main_runtime();
    let parked = parked_runtime();
    let registry = HealthRegistry::new();
    let mut codex = discord::make_shared_data_for_tests();
    Arc::get_mut(&mut codex).unwrap().provider = ProviderKind::Codex;
    let stored = discord::runtime_bootstrap::test_fixture::StoredRuntime::at(root.path());
    stored.attach(&codex);
    let claude = main.block_on(async {
        let running = channel(6_871_310_000, 6);
        let (_, plan) = planned_attempt(&ProviderKind::Codex, &codex, running);
        store_event(&codex, running, plan).await;
        registry.register("codex".into(), codex.clone()).await;
        provider(&registry, "claude").await
    });
    let stalled = [channel(6_871_310_000, 1), channel(6_871_310_000, 2)];
    for stalled in stalled {
        parked_turn(&parked, &claude, stalled);
    }
    let answering = [
        (&claude, "claude", channel(6_871_310_000, 3)),
        (&claude, "claude", channel(6_871_310_000, 4)),
        (&codex, "codex", channel(6_871_310_000, 5)),
    ];
    main.block_on(async {
        for (shared, _, channel) in answering {
            nameless_turn(shared, channel).await;
        }
        let (json, elapsed) = detail(&registry).await;
        assert!(elapsed < BUDGET, "detail snapshot took {elapsed:?}");
        for (_, provider, channel) in answering {
            let entry =
                mailbox(&json, provider, channel).expect("an answering actor keeps its entry");
            assert_eq!(entry["has_cancel_token"], true);
        }
        for stalled in stalled {
            assert!(
                mailbox(&json, "claude", stalled).is_none(),
                "a stalled actor must not become an idle entry"
            );
        }
        let expected: Vec<_> = stalled
            .iter()
            .map(|stalled| failed("claude", *stalled, "snapshot"))
            .collect();
        assert_eq!(read_failures(&json), expected);
        let claude = provider_entry(&json, "claude");
        assert_eq!(claude["runtime_state_complete"], false);
        assert_eq!(
            claude["active_turns"], 2,
            "only answered actors are counted"
        );
        let codex = provider_entry(&json, "codex");
        assert_eq!(codex["runtime_state_complete"], true);
        assert_eq!(codex["active_turns"], 2, "the stored turn is counted too");
        assert!(reasons(&json).contains(&"mailbox_snapshot_unavailable".to_string()));
        assert_ne!(json["status"], "healthy");
        assert_eq!(json["fully_recovered"], false);

        let started = Instant::now();
        let public = build_public_health_snapshot(&registry).await;
        assert!(
            started.elapsed() < BUDGET,
            "public snapshot took {:?}",
            started.elapsed()
        );
        let public = serde_json::to_value(public).unwrap();
        assert!(reasons(&public).contains(&"mailbox_snapshot_unavailable".to_string()));
    });
}

/// After a barrier's release every read of the same actors answers, here and in a new registry,
/// and each `(channel, has turn)` the test made keeps its row and its turn's token.
async fn assert_answers_after_release(
    registry: &HealthRegistry,
    shared: &Arc<SharedData>,
    expected: &[(ChannelId, bool)],
) {
    let fresh = HealthRegistry::new();
    fresh.register("claude".to_string(), shared.clone()).await;
    for (which, registry) in [("the same registry", registry), ("a new registry", &fresh)] {
        let (json, _) = detail(registry).await;
        assert_eq!(read_failures(&json), Vec::new(), "{which}");
        for (channel, turn) in expected {
            let entry = mailbox(&json, "claude", *channel)
                .unwrap_or_else(|| panic!("{which} lost {channel}'s row: {json}"));
            assert_eq!(entry["has_cancel_token"], *turn, "{which}, {channel}");
        }
    }
}

#[test]
fn health_snapshot_by_late_start_keeps_the_request_deadline() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let main = main_runtime();
    let registry = HealthRegistry::new();
    let claude = main.block_on(provider(&registry, "claude"));
    let mut answering = Vec::new();
    for (n, late) in [(1, 800), (3, 1_150)] {
        let (silent, normal) = (channel(6_871_390_000, n), channel(6_871_390_000, n + 1));
        let parked = parked_runtime();
        parked_turn(&parked, &claude, silent);
        main.block_on(async {
            nameless_turn(&claude, normal).await;
            let started = Instant::now();
            let deadline = tokio::time::Instant::now() + Duration::from_millis(1_500);
            tokio::time::sleep(Duration::from_millis(late)).await;
            let build = registry.health_snapshot_by(true, deadline);
            let snapshot = tokio::time::timeout(Duration::from_secs(6), build)
                .await
                .expect("the health snapshot must finish");
            let elapsed = started.elapsed();
            assert!(elapsed < BUDGET, "request took {elapsed:?} (late {late}ms)");
            let json = serde_json::to_value(snapshot).unwrap();
            assert_eq!(
                read_failures(&json),
                vec![failed("claude", silent, "snapshot")]
            );
            assert!(mailbox(&json, "claude", silent).is_none());
            let entry =
                mailbox(&json, "claude", normal).expect("the answering actor keeps its row");
            assert_eq!(entry["has_cancel_token"], true);
        });
        answering.push(Driver::answer_from(parked, Duration::ZERO));
        main.block_on(async {
            assert_answers_after_release(&registry, &claude, &[(silent, true), (normal, true)])
                .await;
        });
    }
}

/// Stalled or missing tracked actors keep their park sources, and the read changes no actor, park
/// source or file.
#[test]
fn health_snapshot_timeout_preserves_park_and_episode() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    let main = main_runtime();
    let registry = HealthRegistry::new();
    let claude = main.block_on(provider(&registry, "claude"));
    let base = 6_871_340_000;
    let (parked_channel, idle_channel) = (channel(base, 1), channel(base, 5));
    let source = base + 90;
    let parked = parked_runtime();
    let queued = parked.block_on(async {
        nameless_turn(&claude, parked_channel).await;
        let intervention = ChannelMailboxRegistry::queued_for_test(source);
        let enqueued = discord::mailbox_enqueue_intervention(
            &claude,
            &ProviderKind::Claude,
            parked_channel,
            intervention,
        )
        .await;
        assert!(enqueued.enqueued);
        claude
            .mailbox_peek(parked_channel)
            .unwrap()
            .try_snapshot()
            .await
            .unwrap()
    });
    let files_before = super::super::super::test_support::tree_fingerprint(&root);
    let json = main.block_on(async {
        claude.mailboxes.handle(idle_channel);
        let (json, elapsed) = detail(&registry).await;
        assert!(elapsed < BUDGET, "detail snapshot took {elapsed:?}");
        json
    });

    assert_eq!(
        read_failures(&json),
        vec![failed("claude", parked_channel, "snapshot")]
    );
    assert_eq!(
        super::super::super::test_support::tree_fingerprint(&root),
        files_before
    );
    let after = parked.block_on(async {
        claude
            .mailbox_peek(parked_channel)
            .unwrap()
            .try_snapshot()
            .await
            .unwrap()
    });
    assert_eq!(after.active_user_message_id, queued.active_user_message_id);
    assert!(
        after.cancel_token.is_some(),
        "health must not cancel the stalled turn"
    );
    assert_eq!(
        after.intervention_queue.len(),
        1,
        "health must not drain the stalled queue"
    );
}

#[cfg(unix)]
#[test]
fn health_snapshot_recorded_acp_turn_is_not_an_orphan_token() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let main = main_runtime();
    let registry = HealthRegistry::new();
    let agy = main.block_on(provider(&registry, "antigravity"));
    let (recorded, control) = (channel(8_339_000_000, 3), channel(8_339_000_000, 4));
    let dir = root
        .path()
        .join("o_store")
        .join(recorded.to_string())
        .join("agy-delivery");
    std::fs::create_dir_all(&dir).unwrap();
    let nonce = "10000000-0000-4000-8000-000000000001";
    let record = serde_json::json!({
        "version": 5, "key": {"destination": recorded.get(), "id": 11, "nonce": nonce},
        "revision": 1, "fingerprint": vec![0_u8; 32], "last_seq": 0, "receipts": [],
        "footer": null, "attempt": null, "ended": null,
        "live": {"execution_nonce": nonce, "origin": null, "cards": []},
    });
    std::fs::write(dir.join("11.json"), record.to_string()).unwrap();
    let json = main.block_on(async {
        for channel in [recorded, control] {
            nameless_turn(&agy, channel).await;
        }
        detail(&registry).await.0
    });
    let state =
        |channel| mailbox(&json, "antigravity", channel).unwrap()["relay_stall_state"].clone();
    assert_eq!(state(control), "orphan_pending_token");
    assert_eq!(state(recorded), "active_foreground_stream");
}

#[test]
fn health_reports_a_queue_of_only_capped_inputs_as_parked_not_blocked() {
    use crate::services::discord::busy_followup_retry_store as retry;
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};
    use poise::serenity_prelude::{MessageId, UserId};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let main = main_runtime();
    let registry = HealthRegistry::new();
    let agy = main.block_on(provider(&registry, "antigravity"));
    let (parked, waiting) = (channel(10_196_000_000, 1), channel(10_196_000_000, 2));
    let provider = ProviderKind::Antigravity;
    let json = main.block_on(async {
        for target in [parked, waiting] {
            let message = MessageId::new(target.get() + 10);
            let item = Intervention {
                author_id: UserId::new(7),
                author_is_bot: false,
                message_id: message,
                queued_generation: agy.restart.current_generation,
                source_message_ids: vec![message],
                source_message_queued_generations: Vec::new(),
                source_text_segments: Vec::new(),
                text: "queued".into(),
                mode: InterventionMode::Soft,
                created_at: Instant::now(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: false,
                pending_uploads: Vec::new(),
            };
            let queued = discord::mailbox_enqueue_intervention(&agy, &provider, target, item).await;
            assert!(queued.enqueued);
        }
        for _ in 0..retry::MAX_BUSY_RETRY_COUNT {
            retry::record_busy_retry(&provider, parked.get(), parked.get() + 10, 0).unwrap();
        }
        detail(&registry).await.0
    });
    let state =
        |channel| mailbox(&json, "antigravity", channel).unwrap()["relay_stall_state"].clone();
    assert_eq!(state(parked), "queue_parked");
    assert_eq!(state(waiting), "queue_blocked");
}

fn planned_attempt(
    provider: &ProviderKind,
    shared: &SharedData,
    channel: ChannelId,
) -> (AttemptId, SettlementEvent) {
    let attempt = AttemptId {
        namespace: format!("{}/{}", provider.as_str(), shared.token_hash),
        key: channel.to_string(),
    };
    let plan = SettlementEvent::Plan {
        attempt: attempt.clone(),
        ticket: Ticket {
            input: channel.get(),
            generation: 1,
        },
        frame: Frame {
            hash: FrameHash::Sha256([1; 32]),
            offset: 0,
        },
        attribution: None,
    };
    (attempt, plan)
}

async fn store_event(shared: &SharedData, channel: ChannelId, event: SettlementEvent) {
    let owners = shared.restart.native_channel_owners.get().unwrap();
    let owner = owners.channel(channel.get()).await.unwrap();
    let mut store = owner.lock().await;
    let epoch = store.settlement().epoch();
    store.apply(epoch, event).unwrap();
    store.wait_commit().unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_restarted_runtime_counts_its_stored_turn_until_it_settles() {
    use crate::services::discord::commands::{build_health_report, build_status_report};
    use crate::services::discord::health::channel_has_active_turn;
    use crate::services::discord::runtime_bootstrap::test_fixture::StoredRuntime;
    use crate::services::turn_orchestrator::native_settlement::Command;

    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let root = crate::config::TestRuntimeRootGuard::new();
        let stored = StoredRuntime::at(root.path());
        let mut shared = discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        stored.attach(&shared);
        let running = channel(6_871_320_000, 1);
        let (attempt, plan) = planned_attempt(&provider, &shared, running);
        let settle = SettlementEvent::Attempt {
            attempt,
            command: Command::MarkNotSent,
        };
        for (event, turns) in [(plan, 1), (settle, 0)] {
            store_event(&shared, running, event).await;
            shared = stored.restart(shared);
            let registry = HealthRegistry::new();
            registry
                .register(provider.as_str().to_string(), shared.clone())
                .await;
            let (json, _) = detail(&registry).await;
            assert_eq!(
                provider_entry(&json, provider.as_str())["active_turns"],
                turns
            );
            assert_eq!(
                channel_has_active_turn(&registry, provider.as_str(), running).await,
                turns == 1
            );
            if turns == 1 {
                let file = root
                    .path()
                    .join("runtime/native-settlement")
                    .join(format!("{}~{}", provider.as_str(), shared.token_hash))
                    .join(format!("{running}.json"));
                let hidden = file.with_extension("hidden");
                std::fs::rename(&file, &hidden).unwrap();
                let (json, _) = detail(&registry).await;
                let guarded = channel_has_active_turn(&registry, provider.as_str(), running).await;
                let health = build_health_report(&shared, &provider, running).await;
                let status = build_status_report(&shared, &provider, running).await;
                std::fs::rename(&hidden, &file).unwrap();
                for report in [health, status] {
                    assert!(report.contains("- state: `unknown`"), "{report}");
                }
                let complete =
                    provider_entry(&json, provider.as_str())["runtime_state_complete"].as_bool();
                assert_eq!((complete, guarded), (Some(false), true));
            }
        }
    }
}

#[tokio::test]
async fn a_global_stop_reaches_a_restarted_native_turn_beside_an_unreadable_channel_pg() {
    use crate::services::discord::runtime_bootstrap::test_fixture::StoredRuntime;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use axum::{Json, Router, extract::Path, routing::post};

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let stored = StoredRuntime::at(root.path());
    let previous = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    stored.attach(&previous);
    let running = channel(6_871_320_000, 2);
    let (_, plan) = planned_attempt(&previous.provider, &previous, running);
    store_event(&previous, running, plan).await;
    let unreadable = channel(6_871_320_000, 3);
    let (_, plan) = planned_attempt(&previous.provider, &previous, unreadable);
    store_event(&previous, unreadable, plan).await;
    crate::db::global_stop::stop(&pool, None).await.unwrap();
    let restarted = stored.restart(previous);
    let namespace = format!("{}~{}", restarted.provider.as_str(), restarted.token_hash);
    let lost = root
        .path()
        .join("runtime/native-settlement")
        .join(namespace)
        .join(format!("{unreadable}.json"));
    std::fs::rename(&lost, lost.with_extension("hidden")).unwrap();
    assert!(restarted.mailbox_peek(running).is_none());
    restarted
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Release);

    let (cancel, mut received) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/api/turns/{channel}/cancel",
        post(move |Path(id): Path<u64>| async move {
            cancel.send(id).unwrap();
            Json(serde_json::json!({"ok":true}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let follow = discord::global_stop::follow(&restarted);
    let watcher = tokio::spawn(discord::internal_api::with_scoped_for_tests(
        port, None, follow,
    ));
    assert_eq!(
        await_within(received.recv(), WAIT_CAP).await,
        Some(running.get())
    );
    watcher.abort();
    server.abort();
    pool.close().await;
    db.drop().await;
}
