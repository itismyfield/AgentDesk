use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::chat;
use crate::services::chat::SharedData;
use crate::services::chat::finish::TurnKey;
use crate::services::chat::finish::active_supply::port;
use crate::services::chat::finish::test_support::native_turn::{self, *};
use crate::services::chat::outbound::bot_http::test_outbound;
use crate::services::chat::queue::input_owner::admission;
use crate::services::chat::runtime_store::durable_publish::flush_probe::{Gate, Plan, Step, Watch};
use crate::services::chat::turn_completion_events::subscribe_turn_completion_events;
use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, claude, uuid};
use crate::services::session_host::HostKind;
use crate::services::session_host::registry::session_core_rig_tests::FakeCore;
use crate::services::session_host::session_fixture_tests::{KEY, NODE, PANE, SessionFixture};
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::writer::host;
use crate::services::tui_o::writer::input_facts::native::{Barrier, registrations_fingerprint};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events;
use crate::services::turn_orchestrator::native_settlement as settlement;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Disposition as ResultKind,
};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
use poise::serenity_prelude::Http;
use serde_json::{Value, json};
use std::fs;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;

#[path = "native_root_clear_tests.rs"]
mod clear;

fn with_root_routes(mut shared: Arc<SharedData>) -> Arc<SharedData> {
    Arc::get_mut(&mut shared).unwrap().owner_wake = SharedData::wake_owner_drive;
    shared
}

fn with_root_ports(shared: Arc<SharedData>) -> Arc<SharedData> {
    let mut shared = with_root_routes(shared);
    let slot = &mut Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .native_channel_owners;
    let owners = slot.take().unwrap();
    assert!(slot.set(owners.enable_clear()).is_ok());
    shared
}

fn b2b_shared(pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    with_root_routes(native_turn::b2b_shared(pool))
}

fn r3_boot(
    runtime: &Path,
    singleton: &OwnedRuntimeRoot,
    pool: &sqlx::PgPool,
    generation: u64,
) -> Arc<SharedData> {
    with_root_ports(native_turn::r3_boot(runtime, singleton, pool, generation))
}

struct ReleasePublish(Arc<Gate>);

impl Drop for ReleasePublish {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn latch(path: &Path) -> (Arc<Gate>, Watch, ReleasePublish) {
    let gate = Arc::new(Gate::default());
    let watch = Watch::new(
        path,
        Plan {
            block: Some(gate.clone()),
            ..Plan::default()
        },
    );
    (gate.clone(), watch, ReleasePublish(gate))
}

async fn entered(gate: &Arc<Gate>) -> bool {
    let gate = gate.clone();
    await_within(
        tokio::task::spawn_blocking(move || gate.wait_entered(WAIT_CAP)),
        WAIT_CAP,
    )
    .await
    .unwrap()
}

async fn deliver_once(capture: &mut SupplyCapture, shared: &Arc<SharedData>) {
    capture.poll(shared).await;
    publish(capture).await.unwrap();
    let posts = capture.posts.to(capture.writer.channel());
    assert!(
        matches!(posts.as_slice(), [reply] if reply.contains("fixture reply")),
        "{posts:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel() {
    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("claude");
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = |n: u64| 9_050_100 + n;
    let previous = r3_boot(&root, &singleton, &pool, 1);
    let (a, id, key, turn) = bound_fixture(&previous, &dir, channel(0)).await;
    r3_keyed(&previous, channel(0), &id, &key).await;
    stop_shared(previous).await;
    let shared = r3_boot(&root, &singleton, &pool, 2);
    r3_channel(&shared, channel(0)).await;
    let mut wakes = subscribe_turn_completion_events(&shared);
    let path = dir.join(format!(
        "native-settlement/claude~{}/{}.json",
        shared.token_hash,
        channel(0)
    ));
    let (gate, watch, release) = latch(&path);
    let mut recovered = SupplyCapture::new(&a, &dir.join("r1-a"), true);
    let port = port(channel(0), shared.clone(), recovered.bindings.clone());
    let latched = {
        let shared = shared.clone();
        tokio::spawn(async move { deliver_once(&mut recovered, &shared).await })
    };
    assert!(entered(&gate).await);
    let mut follow = port.inner.retry();
    let peer = |n| {
        let (shared, dir, pool) = (shared.clone(), dir.join(format!("pane-{n}")), pool.clone());
        tokio::spawn(async move {
            std::fs::create_dir_all(&dir).unwrap();
            let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel(n)).await;
            r3_keyed(&shared, channel(n), &id, &key).await;
            let mut capture = SupplyCapture::new(&fixture, &dir.join(format!("r1-{n}")), true);
            deliver_once(&mut capture, &shared).await;
            assert!(completed(&pool, &turn).await);
            capture
        })
    };
    let clear = async {
        r3_channel(&shared, channel(3)).await;
        crate::services::chat::host_defer_gate::tests::map_channel(
            &shared,
            ChannelId::new(channel(3)),
            "r1-clear",
        )
        .await;
        let report = crate::services::chat::actions::clear_channel_session_state(
            crate::services::chat::outbound::channel::turn_io(&Arc::new(Http::new(""))),
            &shared,
            &ProviderKind::Claude,
            ChannelId::new(channel(3)),
            "/clear",
        )
        .await
        .unwrap();
        assert!(report.confirmed());
        assert_eq!(report.discarded_count(), Some(0));
    };
    let (b, c, ()) = tokio::select! {
        biased;
        () = &mut follow => panic!("A overtook its unconfirmed receipt"),
        result = await_within(async { tokio::join!(peer(1), peer(2), clear) }, WAIT_CAP) => result,
    };
    let mut b = b.unwrap();
    c.unwrap();
    let mut eligible = || {
        use tokio::sync::broadcast::error::TryRecvError;
        let mut channels = Vec::new();
        loop {
            match wakes.try_recv() {
                Ok(event)
                    if event.queue_is_eligible()
                        && (channel(0)..=channel(2)).contains(&event.channel_id.get()) =>
                {
                    channels.push(event.channel_id.get())
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(error) => panic!("completion lost: {error}"),
            }
        }
        channels.sort_unstable();
        channels
    };
    assert!(watch.flushed(Step::ParentSync).is_empty());
    assert!(!completed(&pool, &turn).await);
    assert_eq!(eligible(), [channel(1), channel(2)]);
    drop(release);
    await_within(follow, WAIT_CAP).await;
    await_within(latched, WAIT_CAP).await.unwrap();
    assert!(completed(&pool, &turn).await);
    assert_eq!(eligible(), [channel(0)]);
    deliver_once(&mut b, &shared).await;
    assert!(eligible().is_empty());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn restart_keyed_keeps_hourglass_and_notifies_once_without_resend_pg() {
    use crate::domain::ids::MessageId;
    use crate::services::chat::{
        host_teardown_gate::test_support::ResumeOwnerWakeProbe,
        input::start::test_support::owner_input::recover as owner_recover,
        marks::{TurnViewTarget, recovered_reaction_cleanup},
        queue::input_owner::early_pending,
    };
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptPhase, Command, Disposition, EffectCapture, EffectReason, Outcome,
    };

    async fn assert_no_catch_up_remove(shared: &Arc<SharedData>, target: TurnViewTarget) {
        let cleanup = recovered_reaction_cleanup(shared, target, &["⏳".into()]).unwrap();
        Box::pin(cleanup).await;
        assert!(
            !shared
                .turn_view_reconciler
                .ops()
                .iter()
                .any(|op| { op.target == target && op.emoji == '⏳' && !op.add })
        );
    }

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = ChannelId::new(
        ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) + 8_487,
    );
    let shared = r3_boot(&root, &singleton, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let mut prior = Vec::new();
    for (channel, receipt_at) in [
        (channel, 4),
        (ChannelId::new(channel.get() + 10), 1),
        (ChannelId::new(channel.get() + 20), 2),
        (ChannelId::new(channel.get() + 30), 3),
        (ChannelId::new(channel.get() + 40), 5),
    ] {
        let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel.get()).await;
        let target = TurnViewTarget::intake_user_message(channel, MessageId::new(turn.user_msg_id));
        assert!(
            shared
                .turn_view_reconciler
                .note_early_for_tests(&shared, target)
                .await
        );
        r3_keyed(&shared, channel.get(), &id, &key).await;
        let path = fixture.ticket.source.as_ref().unwrap().transcript.clone();
        let bytes = std::fs::read(&path).unwrap();
        let end = bytes.iter().position(|byte| *byte == b'\n').unwrap() + 1;
        if receipt_at == 1 {
            let owner = r3_channel(&shared, channel.get()).await;
            exact_member(&owner, &id, &fixture, end as u64, bytes.len() as u64).await;
        } else {
            std::fs::write(&path, []).unwrap();
        }
        assert_eq!(
            crate::services::chat::queue::input_owner::notice::drain_synchronously_for_tests(
                &pool,
                &shared.mailbox(channel),
                "claude",
                channel.get(),
            )
            .await,
            Ok(0)
        );
        if receipt_at == 5 {
            sqlx::query("DELETE FROM sessions WHERE channel_id = $1")
                .bind(channel.get().to_string())
                .execute(&pool)
                .await
                .unwrap();
        }
        prior.push((channel, target, receipt_at, fixture, id, key, bytes, end));
    }
    let posts = async || {
        sqlx::query_as::<_, (String, String)>(
            "SELECT target, content FROM message_outbox WHERE source='retained_input_notice' ORDER BY id",
        ).fetch_all(&pool).await.unwrap()
    };
    assert!(posts().await.is_empty());
    stop_shared(shared).await;

    let shared = with_root_ports(r3_shared(&root, &singleton, None, 2));
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    for (channel, target, receipt_at, fixture, id, _, bytes, end) in &prior {
        let mailbox = shared.mailbox(*channel);
        let (_wake, _) = ResumeOwnerWakeProbe::install(&shared, *channel, &mailbox);
        Box::pin(owner_recover(&shared, *channel)).await;
        if *receipt_at == 4 {
            assert_no_catch_up_remove(&shared, *target).await;
        }
        Box::pin(early_pending::sweep_boot(&shared, *channel)).await;
        if *receipt_at == 4 {
            assert_no_catch_up_remove(&shared, *target).await;
        }
        if *receipt_at > 1 {
            assert!(
                shared
                    .turn_view_reconciler
                    .early_persisted_for_tests(&shared, *target)
            );
            assert!(
                !shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| op.target == *target && op.emoji == '⏳' && !op.add)
            );
            let owner = r3_channel(&shared, channel.get()).await;
            assert!(matches!(
                owner.lock().await.settlement().attempt(id).unwrap().phase,
                AttemptPhase::Keyed { .. }
            ));
            if *receipt_at == 2 {
                let path = &fixture.ticket.source.as_ref().unwrap().transcript;
                std::fs::write(path, bytes).unwrap();
                exact_member(&owner, id, fixture, *end as u64, bytes.len() as u64).await;
            } else if *receipt_at == 3 {
                owner
                    .lock()
                    .await
                    .publish_effect(
                        id.clone(),
                        Command::CommitOutcome(Outcome {
                            disposition: Disposition::Transferred,
                            range: None,
                        }),
                        EffectCapture {
                            row: None,
                            proof: None,
                            joined: Vec::new(),
                            origins: Vec::new(),
                            confirmed_at: chrono::Utc::now(),
                            reason: EffectReason::Outcome,
                        },
                    )
                    .await
                    .unwrap();
            }
        }
    }
    assert!(posts().await.is_empty());
    stop_shared(shared).await;

    for generation in [3, 4] {
        let shared = r3_boot(&root, &singleton, &pool, generation);
        shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
        for (channel, target, receipt_at, fixture, id, key, bytes, end) in &prior {
            let mailbox = shared.mailbox(*channel);
            let (_wake, _) = ResumeOwnerWakeProbe::install(&shared, *channel, &mailbox);
            let retry = generation == 3 && *receipt_at == 4;
            if retry {
                sqlx::query("ALTER TABLE message_outbox RENAME TO message_outbox_unavailable")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            assert!(Box::pin(owner_recover(&shared, *channel)).await);
            if retry {
                assert!(
                    shared
                        .turn_view_reconciler
                        .early_persisted_for_tests(&shared, *target)
                );
                sqlx::query("ALTER TABLE message_outbox_unavailable RENAME TO message_outbox")
                    .execute(&pool)
                    .await
                    .unwrap();
                let owner = r3_channel(&shared, channel.get()).await;
                tokio::time::timeout(
                    std::time::Duration::from_secs(20),
                    owner.wait_for_restart_notice_retry_for_tests(),
                )
                .await
                .expect("idle restart notice debt did not clear after outbox recovery");
            }
            let state = mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            assert!(state["items"].as_array().unwrap().is_empty(), "{state}");
            assert!(state["head_injection"].is_null(), "{state}");
            if *receipt_at == 4 {
                let removed = (shared.turn_view_reconciler.ops().iter())
                    .filter(|op| op.target == *target && op.emoji == '⏳' && !op.add)
                    .count();
                assert_eq!(removed, usize::from(generation == 3));
                assert!(
                    !shared
                        .turn_view_reconciler
                        .early_persisted_for_tests(&shared, *target)
                );
                let kept = &state["retained_inputs"][0];
                assert_eq!(kept["disposition"], "native_held", "{state}");
                assert_eq!(kept["notice"]["enqueued"], true, "{state}");
                assert_eq!(
                    kept["input"]["attempt"]["nonce"], key.attempt.nonce,
                    "{state}"
                );
                if generation == 4 {
                    let path = &fixture.ticket.source.as_ref().unwrap().transcript;
                    std::fs::write(path, bytes).unwrap();
                    let owner = r3_channel(&shared, channel.get()).await;
                    exact_member(&owner, id, fixture, *end as u64, bytes.len() as u64).await;
                    let members = vec![key.identity.clone()];
                    let key = key.clone();
                    mailbox
                        .v2_request(move |slot| {
                            slot.as_mut().unwrap().settle_native(&key, &members, 20_000)
                        })
                        .await
                        .unwrap();
                    let state = mailbox
                        .v2_request(|slot| slot.as_ref().unwrap().json())
                        .await
                        .unwrap();
                    assert!(
                        state["retained_inputs"].as_array().unwrap().is_empty(),
                        "{state}"
                    );
                }
            }
        }
        let rows = posts().await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, format!("channel:{channel}"));
        assert!(
            rows[0]
                .1
                .contains("보낸 글이 전달됐는지 확인하지 못했어요. 원문은 보관했어요")
                && rows[0].1.contains("자동으로 다시 보내지 않아요"),
            "{rows:?}"
        );
        stop_shared(shared).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn upgrade_reuses_unacked_native_notice_pg() {
    use crate::services::chat::{
        host_teardown_gate::test_support::ResumeOwnerWakeProbe,
        input::start::test_support::owner_input::recover as owner_recover,
        queue::retained_notice::enqueue, queue_dispatch::persistence_context,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = ChannelId::new(
        ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) + 8_488,
    );
    let shared = r3_boot(&root, &singleton, &pool, 1);
    let (fixture, id, key, _) = bound_fixture(&shared, &dir, channel.get()).await;
    r3_keyed(&shared, channel.get(), &id, &key).await;
    std::fs::write(&fixture.ticket.source.as_ref().unwrap().transcript, []).unwrap();
    let (file, namespace) = crate::services::turn_orchestrator::v2_queue(
        &persistence_context(&shared, &shared.provider, channel),
        channel,
    )
    .unwrap();
    stop_shared(shared).await;

    let mut old: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    old["retained_inputs"][0]["notice"] = json!({"kind": "restart_keyed", "enqueued": false});
    std::fs::write(&file, old.to_string()).unwrap();
    let entry = &old["retained_inputs"][0];
    let posted = enqueue(&pool, "claude", channel.get(), &namespace, entry, None)
        .await
        .unwrap();

    let shared = r3_boot(&root, &singleton, &pool, 2);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let mailbox = shared.mailbox(channel);
    let (wake, _) = ResumeOwnerWakeProbe::install(&shared, channel, &mailbox);
    assert!(Box::pin(owner_recover(&shared, channel)).await);
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM message_outbox WHERE source='retained_input_notice' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [posted],
        "the upgraded release posted a second notice"
    );
    let state = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    let kept = &state["retained_inputs"][0];
    assert_eq!(kept["notice"]["enqueued"], true, "{state}");
    drop((wake, mailbox));
    stop_shared(shared).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn told_started_turn_recovers_transient_delete_pg() {
    use crate::domain::ids::MessageId;
    use crate::services::chat::{
        host_teardown_gate::test_support::ResumeOwnerWakeProbe,
        input::start::test_support::owner_input::recover as owner_recover,
        marks::{
            TurnViewDelivery, TurnViewReconciler, note_intake_turn_started_current_with_attempt,
        },
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = ChannelId::new(
        ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) + 8_489,
    );
    let shared = r3_boot(&root, &singleton, &pool, 1);
    let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel.get()).await;
    let message = MessageId::new(turn.user_msg_id);
    assert!(
        note_intake_turn_started_current_with_attempt(&shared, channel, message, "fixture")
            .await
            .delivered()
    );
    r3_keyed(&shared, channel.get(), &id, &key).await;
    std::fs::write(&fixture.ticket.source.as_ref().unwrap().transcript, []).unwrap();
    stop_shared(shared).await;

    let view = crate::services::chat::runtime_store::discord_turn_view_reconciler_root()
        .unwrap()
        .join("intake_user_message")
        .join(format!("{channel}-{message}.json"));
    assert!(view.is_file(), "the started turn kept no hourglass record");
    let mut shared = r3_boot(&root, &singleton, &pool, 2);
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Failed,
            TurnViewDelivery::Delivered,
        ]);
    let mailbox = shared.mailbox(channel);
    let (wake, _) = ResumeOwnerWakeProbe::install(&shared, channel, &mailbox);
    assert!(Box::pin(owner_recover(&shared, channel)).await);
    let posted: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE source='retained_input_notice'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(posted, 1);
    assert!(
        !view.exists(),
        "one failed DELETE left the hourglass behind"
    );
    drop((wake, mailbox));
    stop_shared(shared).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_fix1_boot_dynamic_channel_transcript_pg() {
    use crate::logging::pg_census::test_access::{acquire_census, census_pool};

    let fixture = CompletionFixture::new().await;
    let measured = census_pool(&fixture.db.database_url, 4).await;
    let open = |generation| {
        r3_boot(
            fixture.root.parent().unwrap(),
            &fixture.singleton,
            &measured,
            generation,
        )
    };
    let (dispatch, acquires) = acquire_census();
    let pool = &fixture.pool;
    sqlx::query("INSERT INTO agents (id, name) VALUES ('live-agent', 'Live agent')")
        .execute(pool)
        .await
        .unwrap();
    for (index, (case, primary, channel_offset, records)) in [
        ("primary", "primary", 0, true),
        ("alias", "new-primary", 0, true),
        ("foreign", "foreign", 500, false),
        ("unregistered-key", "different-primary", 0, false),
    ]
    .into_iter()
    .enumerate()
    {
        let shared = open(1);
        let key = format!("fixture-host:{case}");
        let (f, attempt, owner, run) = fixture
            .primary(&shared, 81480530 + index as u64, |run| {
                run.session_key = Some(key.clone())
            })
            .await;
        let channel = ChannelId::new(run.channel_id);
        assert!(
            !shared.core.lock().await.sessions.contains_key(&channel),
            "{case}"
        );
        assert!(
            crate::services::chat::adk_session::registered_channel_fallback_name(
                channel,
                &ProviderKind::Claude,
            )
            .is_none(),
            "{case}"
        );
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, agent_id, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'live-agent', 'claude', 'idle', 'discord_channel', $2, $3) RETURNING id",
        )
        .bind(format!("fixture-host:{primary}")).bind(&shared.token_hash)
        .bind((run.channel_id + channel_offset).to_string()).fetch_one(pool).await.unwrap();
        if case == "alias" {
            sqlx::query(
                "INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)",
            )
            .bind(&key)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        let turn_id = turn(&run);
        {
            let registry = crate::services::chat::outbound::registry::new_registry();
            registry.register("claude".into(), shared.clone()).await;
            let live = registry.live_turns(&ProviderKind::Claude, run.channel_id, None);
            let (live, unreadable) = live.await;
            let shown: Vec<_> = (live.iter())
                .map(|live| (live.turn.turn_id.as_str(), live.turn.agent_id.as_deref()))
                .collect();
            let owned = records.then_some((turn_id.as_str(), Some("live-agent")));
            assert_eq!(shown, Vec::from_iter(owned), "{case}: {unreadable:?}");
        }
        fixture
            .commit(&owner, &attempt, &f, Some("restored answer"))
            .await;
        drop(owner);
        drop(shared);
        let shared = open(2);
        let owner = r3_channel(&shared, run.channel_id).await;
        let driving = shared.native_effects();
        assert!(
            tracing::instrument::WithSubscriber::with_subscriber(
                driving.drive(&owner, &attempt),
                dispatch.clone()
            )
            .await
            .unwrap()
        );
        let stored = transcript(pool, &turn_id).await;
        if records {
            assert!(
                stored.is_some_and(|(body, context)| body.contains("restored answer") && context),
                "dynamic channel loses its transcript at boot: {case}"
            );
            let owner: Option<String> =
                sqlx::query_scalar("SELECT agent_id FROM transcript_records WHERE turn_id = $1")
                    .bind(&turn_id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(owner.as_deref(), Some("live-agent"), "{case}");
        } else {
            assert_eq!(stored, None, "{case}");
        }
        stop_shared(shared).await;
    }
    measured.close().await;
    fixture.close().await;
    let paths = [
        "native_completion.scope",
        "native_completion.transcript",
        "native_completion.selector",
        "native_completion.receipt",
    ];
    assert_eq!(
        paths.map(|path| acquires(path) > 0),
        [true; 4],
        "native completion census attribution {paths:?}, unscoped={}",
        acquires("unscoped")
    );
}

const CHANNEL: u64 = 9_054_401;
const LABEL: &str = "receipt-kickoff";
const ORIGINAL: &str = "C 원문 그대로 전달";
const STOP_NOTE: &str = "앞의 일은 사용자가 멈췄습니다.";

struct HostedExecutionGuard(String, String);

impl Drop for HostedExecutionGuard {
    fn drop(&mut self) {
        let Self(logical, nonce) = self;
        crate::services::tui_prompt_dedupe::release_hosted_execution(logical, nonce);
    }
}

#[test]
fn an_old_receipt_beside_a_not_sent_sibling_does_not_hold_the_next_turn_open_pg() {
    run_receipt_kickoff(false);
}

#[test]
fn a_refused_turn_runs_the_input_waiting_behind_it_pg() {
    run_receipt_kickoff(true);
}

fn run_receipt_kickoff(refused: bool) {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::hosted_admission;
    use crate::services::tui_o::{
        channel_policy::{Adoption, BootChannels},
        cutover::test_override,
    };

    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _home = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", runtime.path());
    let _ingress = Ingress::new();
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let bin = runtime.path().join("claude");
    std::fs::write(&bin, "#!/bin/sh\necho '2.1.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &bin);
    let config: crate::config::Config = serde_json::from_value(json!({
        "server":{},"providers":{"claude":{"runtime":"tui"}},
        "agents":[{"id":"receipt","name":"Receipt","provider":"claude",
            "channels":{"claude":{"id":CHANNEL.to_string(),"name":LABEL,"runtime":"tui"}}}],
        "cluster":{"instance_id":NODE},
        "session_hosts":{"herdr_core":{"endpoints":{(KEY):{ "execution_node":NODE,"socket_path":rig.socket()}},"channels":{(CHANNEL.to_string()):KEY}}},
        "tui_o":{"writer":{"channels":[CHANNEL]},"turn":{"all_owned":false}}
    })).unwrap();
    let path = runtime.path().join("receipt-fixture.yml");
    std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
    let _configured = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &path);
    let _routing = Guard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        std::ffi::OsStr::new("disabled"),
    );
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    crate::config_live_reload::install(config.clone());
    let boot = BootChannels::validate(&config)
        .unwrap()
        .adopted(Adoption::Pending);
    let dir = binding_events::test_root();
    let stop = runtime.path().join("admission-stop");
    let setup = move || {
        binding_events::set_test_root(dir.as_deref());
        (
            test_override::force_boot(boot.clone()).with_screen(),
            hosted_admission::force_for_test(hosted_admission::Admission::new(
                true,
                Some(stop.clone()),
            )),
            crate::config::session_hosts::force_config_for_test(&config),
        )
    };
    let _guards = setup();
    thread_local! {
        static WORKER: std::cell::RefCell<Option<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(None) };
    }
    let install = rig.thread_installer();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            install();
            WORKER.with(|slot| *slot.borrow_mut() = Some(Box::new(setup())));
        })
        .on_thread_stop(|| WORKER.with(|slot| *slot.borrow_mut() = None))
        .build()
        .unwrap()
        .block_on(receipt_kickoff(runtime.path(), &rig, refused));
}

async fn receipt_pane(
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    rig: &SessionFixture,
    dir: &Path,
) -> (
    host::ManagedWriterHandle,
    oneshot::Receiver<()>,
    Value,
    HostedExecutionGuard,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedState, test_support,
    };
    use crate::services::tui_o::{
        cutover, ownership::OwnershipGate, shadow::binding_reader::source_id_for,
    };
    let channel = ChannelId::new(CHANNEL);
    let session = uuid();
    let logical = ProviderKind::Claude.build_tmux_session_name(LABEL);
    let launch =
        PreparedIncarnation::prepare("claude", &logical, Some(CHANNEL), Some(&session), false)
            .unwrap();
    let nonce = &launch.context.execution_nonce;
    let registration = HostedExecutionGuard(logical.clone(), nonce.clone());
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        dir,
        &session,
        Some(dir),
    )
    .unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    let source = source_id_for(&session, &path).unwrap();
    let io = host::test_io::TestHost::new([(CHANNEL, source.clone())]);
    io.sessions.lock().unwrap().insert(CHANNEL, logical.clone());
    let gate = Arc::new(OwnershipGate::default());
    let mut hosts = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || host::HostParts {
            io: io.clone(),
            runtime_root: crate::config::runtime_root(),
            gate: gate.clone(),
            readiness: host::process_readiness(),
        },
    );
    gate.acquired();
    let writer = hosts.pop().unwrap();
    poll_within(
        async || {
            host::channel_accepts(CHANNEL)
                .then_some(())
                .ok_or_else(|| format!("{:?}", io.alarms.0.lock().unwrap()))
        },
        WAIT_CAP,
        "the writer accepts the next input",
    )
    .await
    .unwrap();
    chat::host_defer_gate::tests::map_channel(shared, channel, LABEL).await;
    {
        let mut core = shared.core.lock().await;
        let s = core.sessions.get_mut(&channel).unwrap();
        s.current_path = Some(dir.display().to_string());
        s.session_id = Some(session.clone());
    }
    let key =
        chat::adk_session::build_adk_session_key(shared, channel, &ProviderKind::Claude, None)
            .await
            .unwrap();
    let mut owner = test_support::owner(&CHANNEL.to_string());
    owner.logical_key = logical.clone();
    owner.owner_node = NODE.into();
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let mut record = test_support::record(&owner, nonce, HostedState::Bound);
    record.expected = Some(rig.expected(nonce));
    rig.core.world().sessions[0].name =
        crate::domain::provider::naming::build_hosted_session_name(CHANNEL);
    record.location = Some(HostedLocation {
        host: "herdr_core".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        named_session: crate::domain::provider::naming::build_hosted_session_name(CHANNEL),
        pane_id: PANE.into(),
    });
    sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
        .bind(&key).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(test_support::wire(&record)).execute(pool).await.unwrap();
    for (ext, value) in [("host_kind", "herdr_core"), ("spawn_nonce", nonce.as_str())] {
        let marker = crate::services::session_host::session_temp_path(&logical, ext);
        std::fs::write(marker, value).unwrap();
    }
    std::fs::write(
        &path,
        format!("{}\n", json!({"type":"mode","sessionId":session})),
    )
    .unwrap();
    let binding = claude(&path, &session);
    let proposal = binding_events::Proposal::for_binding_for_test(
        Some(CHANNEL),
        &logical,
        &binding,
        None,
        binding_events::CauseSource::Hook(binding_events::BindingCause::Startup),
    )
    .unwrap();
    binding_events::record_verified(&proposal, &source).unwrap();
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(&logical, binding);
    crate::services::claude_tui::readiness::test_support::pre_source(&logical, &path);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let mut answer = move |body: &str| {
        let now = chrono::Utc::now().to_rfc3339();
        for row in [
            json!({"type":"user","uuid":uuid(),"sessionId":session,"timestamp":now,"message":{"role":"user","content":body}}),
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,"apiBlockIndex":0,"message":{"id":uuid(),"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
            json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
        ] {
            writeln!(file, "{row}").unwrap();
        }
    };
    answer("prior");
    let (tx, rx) = oneshot::channel();
    let mut signal = Some(tx);
    rig.core.world().on_input = Some(Box::new(move |session| {
        answer(session.typed.last().unwrap());
        session.report("working");
        if let Some(tx) = signal.take() {
            let _ = tx.send(());
        }
    }));
    (
        writer,
        rx,
        target(Path::new(&owner.runtime_root), &owner.logical_key, nonce),
        registration,
    )
}

async fn receipt_kickoff(dir: &Path, rig: &SessionFixture, refused: bool) {
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::claude_tui::owner_input;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::services::turn_orchestrator::test_support::queue_item;
    use chat::{queue::cancel_backstop_test_support as probe, terminal::relay_e2e::discord_mock};
    use sha2::{Digest, Sha256};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let base = dir.canonicalize().unwrap();
    let root = base.join("runtime");
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(CHANNEL);
    let api = chat::admin_host_guard::tests::Recorder::start().await;
    let own = Arc::get_mut(&mut shared).unwrap();
    own.restart.current_generation = 2;
    own.provider = ProviderKind::Claude;
    own.token_hash = crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN.into();
    own.api_port = api.port;
    let namespace = format!("claude/{}", own.token_hash);
    let active = ActivationRoot::activate(&authority, &base, &namespace).unwrap();
    assert!(
        own.restart
            .native_channel_owners
            .set(ChannelOwners::new(active).unwrap().enable_clear())
            .is_ok()
    );
    shared.settings.write().await.provider = ProviderKind::Claude;
    shared.restart.reconcile_done.store(true, Ordering::Release);
    let generation = chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "2").unwrap();
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(CHANNEL);
    mock.allow_channel(CHANNEL + 10);
    mock.name_channel(CHANNEL, LABEL);
    let posts = mock.channel_posts.clone();
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    chat::ready_gateway_for_test(&shared, ctx);
    let (writer, mut entered, target, registration) = receipt_pane(&shared, &pool, rig, dir).await;
    let mut transcript = File::create(root.join("kickoff.jsonl")).unwrap();
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&transcript.metadata().unwrap());
    let mut source = crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target,
            "claude".into(),
            "native".into(),
            root.join("kickoff.jsonl"),
        ),
        file: [dev, ino],
        offset: 0,
        binding_watermark: None,
    };
    let mailbox = shared.mailbox(channel);
    let (sibling, sibling_key) =
        reserve_receipt(&shared, CHANNEL, CHANNEL + 2, &source, FRAME, false).await;
    let owner = active_owner(&shared, CHANNEL).await;
    let mut failed = source.target.value();
    failed["_attempt"] = serde_json::to_value(&sibling_key).unwrap();
    let (_, proof) = owner_input::capture_scope(
        "claude".into(),
        failed,
        CHANNEL,
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| Ok(())),
        Arc::new(|_| Ok(())),
        || owner_input::vetoed("fixture: no key reached the old pane"),
    );
    let proof = proof.unwrap();
    owner
        .lock()
        .await
        .confirm_no_first_key(&sibling, &proof, false)
        .await
        .unwrap();
    mailbox
        .v2_request(move |slot| slot.as_mut().unwrap().refuse_not_sent(&sibling_key, proof))
        .await
        .unwrap();
    owner.lock().await.ack_no_first_key(&sibling).await.unwrap();
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&sibling)
            .unwrap()
            .phase,
        AttemptPhase::NotSent { .. }
    ));

    let (older, old_key) =
        reserve_receipt(&shared, CHANNEL, CHANNEL + 1, &source, FRAME, false).await;
    r3_keyed(&shared, CHANNEL, &older, &old_key).await;
    let frames = root.join("unused-registry.json");
    let old = receipt_fixture(&owner, &older, &frames).await;
    slot_rows(&mut transcript);
    let completion = probe::KickoffCompletion::install(channel);
    chat::spawn_turn_completion_idle_queue_listener(shared.clone(), ProviderKind::Claude);
    completion.listener_ready(Duration::from_secs(10)).await;
    let mut capture = SupplyCapture::new(&old, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    absorption_rows(&mut transcript, &pasted_frame());

    let message = 1_430_000_000_009_054_404;
    let body = "새 턴 입력";
    source.offset = transcript.metadata().unwrap().len();
    let (next, next_key) = reserve_receipt(&shared, CHANNEL, message, &source, body, true).await;
    let fixture = receipt_fixture(&owner, &next, &frames).await;
    let (turn, actor) = b2b_active(&fixture, &shared).await;
    r3_keyed(&shared, CHANNEL, &next, &next_key).await;
    assert!(
        chat::marks::note_intake_turn_started_current_with_attempt(
            &shared,
            channel,
            turn.user_msg_id.into(),
            "native_input_turn_started",
        )
        .await
        .delivered()
    );
    native_poll(&mut capture, &shared).await;
    retired(&owner, &older, ResultKind::Executed).await;
    assert_eq!(owned_receipts(&owner, &older).await, ["own-command"]);
    let submitted = chrono::Utc::now();
    let mut prompt = user("next-turn", body);
    prompt["timestamp"] = json!(submitted);
    writeln!(transcript, "{prompt}").unwrap();
    native_poll(&mut capture, &shared).await;
    assert_eq!(owned_receipts(&owner, &next).await, ["next-turn"]);
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&next)
            .unwrap()
            .phase,
        AttemptPhase::Receipted { .. }
    ));
    let mut original = queue_item(CHANNEL, message + 1, 7, 2, ORIGINAL);
    original.resumed_from = refused.then_some(message);
    let admitted = admission::AdmissionTicket::new();
    assert_eq!(
        admission::admit(&mailbox, &original, admitted.clone()).await,
        admission::Admission::Accepted(admitted.clone())
    );
    assert_eq!(entered.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    assert!(rig.core.world().sessions[0].typed.is_empty());
    let mut events = chat::turn_completion_events::subscribe_turn_completion_events(&shared);
    let ending = if refused {
        let mut notice = user("note", "<task-notification>done</task-notification>");
        notice["origin"] = json!({"kind":"task-notification"});
        let stop = refusal("next-turn");
        let reply = answer("task-answer", "task answer");
        format!("{notice}\n{stop}\n{reply}\n{CLOSE}")
    } else {
        let answered = answer("next-answer", "the next answer");
        format!("{answered}\n{CLOSE}")
    };
    writeln!(transcript, "{ending}").unwrap();
    if refused {
        use crate::services::agent_protocol::NativeTerminalKind;
        use crate::services::claude::hosted_turn::replay_hosted_turn;
        let mut file = File::open(&source.transcript).unwrap();
        let len = file.metadata().unwrap().len();
        assert_eq!(
            replay_hosted_turn(&mut file, submitted, len).map(|(start, kind, _)| (start, kind)),
            Some((source.offset, NativeTerminalKind::Aborted))
        );
    }
    native_poll(&mut capture, &shared).await;
    if refused {
        let mut visible = std::collections::BTreeSet::new();
        for op in shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target.message_id.get() == message)
        {
            if op.add {
                visible.insert(op.emoji);
            } else {
                visible.remove(&op.emoji);
            }
        }
        assert!(visible.is_empty(), "refused input still marked {visible:?}");
    } else {
        retired(&owner, &next, ResultKind::Executed).await;
    }

    tokio::time::timeout(WAIT_CAP, entered)
        .await
        .unwrap()
        .unwrap();
    let sent = rig.core.world().sessions[0].typed.clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].matches(ORIGINAL).count(), 1);
    let (before, _) = sent[0].split_once(ORIGINAL).unwrap();
    assert_eq!(before.matches(STOP_NOTE).count(), usize::from(refused));
    assert_eq!(rig.keys().iter().filter(|k| *k == "enter").count(), 1);
    let (c_id, c_ticket) = poll_within(
        async || {
            let state = owner.lock().await;
            state
                .settlement()
                .attempts()
                .filter(|(_, attempt)| {
                    attempt.ticket.input == message + 1 && attempt.phase.may_have_sent()
                })
                .find_map(|(id, _)| Some((id.clone(), state.native_ticket(id)?)))
                .filter(|(_, ticket)| ticket.source.is_some())
                .ok_or_else(|| "C's exact source and first-key intent not durable".to_string())
        },
        WAIT_CAP,
        "C's native custody",
    )
    .await
    .unwrap();
    let actual_source = c_ticket.source.as_ref().unwrap();
    let logical = actual_source.target["owner"].as_str().unwrap();
    let execution = actual_source.target["execution_nonce"].as_str().unwrap();
    let mut actual = SupplyCapture::resume_at_scope(
        &c_ticket,
        &root.join("hosted-receipt-writer"),
        true,
        (0, hex::encode(Sha256::digest(b""))),
        actual_source.file[0],
        (logical, execution),
        |event| vec![event],
    );
    native_poll(&mut actual, &shared).await;
    retired(&owner, &c_id, ResultKind::Executed).await;
    completion.processed(1, WAIT_CAP).await;
    assert_eq!(completion.started_requests(), 0);
    poll_within(
        async || {
            let state = admission::exact_turn(&mailbox, &admitted, &original).await?;
            (state.settled() && !chat::queue::input_owner::drive::running_for_test(CHANNEL))
                .then_some(())
                .ok_or_else(|| format!("C: {state:?}"))
        },
        WAIT_CAP,
        "C leaves the durable queue",
    )
    .await
    .unwrap();

    let checks = |bot: &SharedData, id| {
        bot.turn_view_reconciler
            .ops()
            .iter()
            .filter(|op| op.add && op.emoji == '✅' && op.target.message_id.get() == id)
            .count()
    };
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&sibling)
            .unwrap()
            .phase,
        AttemptPhase::NotSent { .. }
    ));
    assert_eq!(checks(&shared, message), usize::from(!refused));
    assert_eq!(checks(&shared, CHANNEL + 1), 0);
    let event = events.try_recv().unwrap();
    assert!(event.queue_is_eligible() && event.turn_id == Some(message));
    let terminal = receipts(&pool, turn).await;
    let completed = |row: &(Vec<String>, Option<String>)| row.1.as_deref() == Some("completed");
    if refused {
        assert!(!terminal.iter().any(completed), "{terminal:?}");
    } else {
        assert_eq!(terminal.len(), 1);
        assert!(completed(&terminal[0]));
    }
    let snapshot = mailbox.snapshot().await;
    assert_ne!(snapshot.active_turn_nonce.as_deref(), actor.turn_nonce());
    if let Some(token) = snapshot.cancel_token {
        assert!(!Arc::ptr_eq(&actor, &token));
        assert_ne!(token.turn_nonce(), actor.turn_nonce());
        assert_eq!(snapshot.active_user_message_id.unwrap().get(), message + 1);
    }
    let pending = chat::queue_persistence_context(&shared, &ProviderKind::Claude, channel);
    let (file, ns) = crate::services::turn_orchestrator::v2_queue(&pending, channel).unwrap();
    mailbox.v2_adopt(file, ns).await.unwrap();
    native_poll(&mut capture, &shared).await;
    let mut replay = SupplyCapture::new(&old, &root.join("writer-reloaded"), true);
    native_poll(&mut replay, &shared).await;
    assert!(
        admission::exact_turn(&mailbox, &admitted, &original)
            .await
            .unwrap()
            .settled()
    );
    assert_eq!(rig.core.world().sessions[0].typed, sent);
    assert_eq!(rig.keys().iter().filter(|k| *k == "enter").count(), 1);
    let posts = posts.lock().unwrap().clone();
    assert!(posts.iter().all(|(_, post)| !post.contains(STOP_NOTE)));
    let stored: Vec<String> = sqlx::query_scalar("SELECT user_message FROM session_transcripts")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(stored.iter().all(|input| !input.contains(STOP_NOTE)));
    assert_eq!(checks(&shared, message), usize::from(!refused));
    while let Ok(event) = events.try_recv() {
        assert_ne!(event.turn_id, Some(message));
    }
    writer.stop_and_join().await.unwrap();
    drop(registration);
    let cancel = complete_independent_cancel(&shared, &base, CHANNEL + 10).await;
    assert_eq!(checks(&shared, cancel.user_msg_id), 0);
    server.abort();
    pool.close().await;
    db.drop().await;
}

async fn complete_independent_cancel(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
) -> TurnKey {
    use crate::services::turn_orchestrator::native_settlement::{
        Command, Control, EffectCapture, EffectReason, NativeControlKind, NativeControlResult,
    };
    let _screen =
        crate::config::session_hosts::screen_test_support::Screen::new([(channel, "claude")]);
    let (f, id, owner) = effect_fixture(
        shared,
        &root.join("runtime/cancel.json"),
        channel,
        true,
        target(root, "fixture-pane", "incarnation-1"),
    )
    .await;
    let (key, token) = b2b_active(&f, shared).await;
    let mailbox = shared.mailbox(key.channel_id);
    use crate::services::chat::session_termination::{
        TerminationResult, capture_turn, settle_captured,
    };
    let captured = capture_turn(shared, &ProviderKind::Claude, key.channel_id)
        .await
        .unwrap();
    let ordinary = settle_captured(shared, &ProviderKind::Claude, captured).await;
    assert!(matches!(ordinary, TerminationResult::Indeterminate(_)));
    let snapshot = mailbox.snapshot().await;
    assert!(Arc::ptr_eq(snapshot.cancel_token.as_ref().unwrap(), &token));
    let mut state = owner.lock().await;
    let fence = state.settlement().control_fence(&id).unwrap();
    let event = state
        .settlement()
        .request_native_control(fence.clone(), &snapshot, NativeControlKind::Terminate)
        .unwrap();
    state.commit_native_control(event).await.unwrap();
    let permit = state.claim_native_control(&fence, &snapshot).await.unwrap();
    permit
        .authorize(state.settlement(), &fence, &snapshot)
        .unwrap();
    let event = permit.confirm(NativeControlResult::Ended);
    state.commit_native_control(event).await.unwrap();
    state
        .publish_effect(
            id.clone(),
            Command::CommitControl(Control::Cancelled { row: None }),
            EffectCapture {
                joined: Vec::new(),
                row: None,
                proof: None,
                origins: Vec::new(),
                confirmed_at: chrono::Utc::now(),
                reason: EffectReason::Outcome,
            },
        )
        .await
        .unwrap();
    drop(state);
    assert!(shared.native_effects().drive(&owner, &id).await.unwrap());
    retired(&owner, &id, ResultKind::Cancelled).await;
    let terminal = receipts(shared.pg_pool.as_ref().unwrap(), key).await;
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].1.as_deref(), Some("cancelled"));
    key
}

fn write_answer(
    shared: &SharedData,
    channel: u64,
    session: &str,
    path: &Path,
    input: &str,
    reply: &str,
) {
    let turn_id = channel.to_string();
    let mut file = File::options().append(true).open(path).unwrap();
    if shared.provider == ProviderKind::Codex {
        start_codex_turn(&mut file, session, &turn_id);
        for row in codex_input(&turn_id, input)
            .into_iter()
            .chain(codex_reply(&turn_id, reply, "final_answer"))
            .chain([codex_event("task_complete", &turn_id)])
        {
            writeln!(file, "{row}").unwrap();
        }
    } else {
        for mut row in [
            user(&turn_id, input),
            answer(&format!("reply-{channel}"), reply),
        ] {
            row["sessionId"] = json!(session);
            writeln!(file, "{row}").unwrap();
        }
        writeln!(file, "{CLOSE}").unwrap();
    }
}

pub(in crate::services::chat) async fn reserve_bound_input(
    shared: &Arc<SharedData>,
    channel: u64,
    (logical, nonce): &(String, String),
    pin: &crate::db::dispatched_sessions::hosted_execution::record::AdoptedSource,
    input: &str,
) -> (Fixture, AttemptId) {
    let runtime = crate::config::runtime_root().unwrap();
    let root = runtime.as_path();
    let path = Path::new(&pin.path);
    let source = crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target(root, logical, nonce),
            shared.provider.as_str().into(),
            pin.session_id.clone(),
            path.into(),
        ),
        file: [pin.file.0, pin.file.1],
        offset: pin.delivery_start,
        binding_watermark: None,
    };
    let (id, key) = reserve_receipt(shared, channel, channel + 1, &source, input, true).await;
    r3_keyed(shared, channel, &id, &key).await;
    let owner = active_owner(shared, channel).await;
    let fixture = receipt_fixture(&owner, &id, &path.with_extension("json")).await;
    (fixture, id)
}

pub(in crate::services::chat) async fn bound_thread_exchange(
    shared: &Arc<SharedData>,
    channel: u64,
    execution: &(String, String),
    session: &str,
    path: &Path,
) {
    let pin = crate::services::session_host::adopted::pin_transcript(session, path).unwrap();
    let root = crate::config::runtime_root().unwrap();
    let input = format!("input {channel}");
    let reply = format!("answer {channel}");
    let (fixture, _) = reserve_bound_input(shared, channel, execution, &pin, &input).await;
    let (turn, _actor) = b2b_active(&fixture, shared).await;
    let mut capture = SupplyCapture::resume_at(
        &fixture,
        &root.join(format!("writer-{channel}")),
        true,
        pin.delivery_start,
        pin.prefix_hash,
    );
    write_answer(shared, channel, session, path, &input, &reply);
    native_poll(&mut capture, shared).await;
    native_poll(&mut capture, shared).await;
    publish(&mut capture).await.unwrap();
    let posts = capture.posts.to(channel);
    assert!(
        matches!(posts.as_slice(), [text] if text.contains(&reply)),
        "{posts:?}"
    );
    let saved = receipts(shared.pg_pool.as_ref().unwrap(), turn).await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("completed"));
}

#[tokio::test]
async fn stopping_before_a_receipt_releases_the_thread_for_parent_node_selection_pg() {
    use crate::services::chat::actions::move_node::verify_family;
    use crate::services::chat::outbound::ports::IdleClear;
    use crate::services::turn_orchestrator::native_settlement::NativeControlResult::{
        InterruptAccepted, Unconfirmed,
    };
    use ProviderKind::{Claude, Codex};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let http = Arc::new(Http::new(""));
    for (provider, restart, stop) in [
        (Claude, false, InterruptAccepted),
        (Claude, true, InterruptAccepted),
        (Codex, false, InterruptAccepted),
        (Codex, true, InterruptAccepted),
        (Codex, false, Unconfirmed),
    ] {
        let parent = crate::test_support::synthetic_channel_id();
        let channel = crate::test_support::synthetic_channel_id();
        let _discord = crate::services::chat::state::test_rest::recording_mock(7000, channel).await;
        let shared =
            with_root_routes(receipt_boot(&pool, &root, provider.clone(), 1, channel).await);
        let (first, id, owner) = registered_primary(&shared, &root, channel, "stopped").await;
        let old = stop_before_receipt(&shared, &first, &owner, &id, stop).await;
        drop(owner);
        let shared = if restart {
            stop_shared(shared).await;
            with_root_routes(receipt_boot(&pool, &root, provider.clone(), 2, channel).await)
        } else {
            shared
        };
        let owner = active_owner(&shared, channel).await;
        let source = first.ticket.source.as_ref().unwrap();
        let text = "next question";
        let (next, key) = reserve_receipt(&shared, channel, channel + 2, source, text, true).await;
        let fixture = receipt_fixture(&owner, &next, &root.join("next.json")).await;
        let (turn, _) = b2b_active(&fixture, &shared).await;
        r3_keyed(&shared, channel, &next, &key).await;
        let mut capture =
            SupplyCapture::new(&fixture, &root.join(format!("writer-{channel}")), true);
        native_poll(&mut capture, &shared).await;
        assert!(receipts(&pool, old).await.is_empty());
        write_answer(
            &shared,
            channel,
            &source.session_id,
            &source.transcript,
            text,
            "reply",
        );
        native_poll(&mut capture, &shared).await;
        native_poll(&mut capture, &shared).await;
        retired(&owner, &next, ResultKind::Executed).await;
        assert_eq!(receipts(&pool, turn).await.len(), 1);
        let current = shared.mailbox(old.channel_id).snapshot().await;
        assert!(
            !current.holds_input(),
            "{provider:?} restart={restart} stop={stop:?}"
        );
        let local = crate::db::dispatched_sessions::hosted_execution::test_support::owner(
            &channel.to_string(),
        );
        verify_family(
            IdleClear(
                &crate::services::chat::outbound::channel::turn_io(&http),
                &shared,
            ),
            &[parent, channel],
            &local.owner_node,
        )
        .await
        .unwrap();
        assert_eq!(
            receipts(&pool, old).await,
            [(vec!["stopped".to_owned()], Some("cancelled".into()))]
        );
        drop(owner);
        stop_shared(shared).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn restart_mid_send_replays_only_an_absent_unstarted_input_before_its_followers_pg() {
    use crate::services::chat::{
        finish::native_prepare::fixtures, host_teardown_gate::test_support::ResumeOwnerWakeProbe,
        input::start::test_support::owner_input::recover as owner_recover,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let _log = BindingLogRoot::enter(&root);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut channel =
        ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) + 9307;
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let boot = |generation| {
            let mut shared = b2b_shared(Some(pool.clone()));
            let data = Arc::get_mut(&mut shared).unwrap();
            data.provider = provider.clone();
            data.restart.current_generation = generation;
            fixtures::activate(&shared, &root);
            shared
                .turn_view_reconciler
                .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
            shared
        };
        let shared = boot(1);
        let mut cases = vec![];
        for case in [
            "missing", "recorded", "queued", "started", "torn", "changed",
        ] {
            channel += 10;
            let cid = ChannelId::new(channel);
            let path = root.join(format!("{channel}.jsonl"));
            let mut file = File::create(&path).unwrap();
            let codex = provider == ProviderKind::Codex;
            if codex {
                codex_prompt(&mut file, "native", 1_796_439_600_250);
            } else {
                writeln!(file, "{}", user("working", FRAME)).unwrap();
            }
            let meta = file.metadata().unwrap();
            let target = receipt_target(&shared, Path::new("/adk/hosted.sock"), channel).await;
            let source = crate::domain::human_input::native_source::Source {
                origin: crate::domain::human_input::native_source::Source::origin(
                    target,
                    provider.as_str().into(),
                    "native".into(),
                    path,
                ),
                file: crate::services::tui_o::shadow::capture::file_identity(&meta).into(),
                offset: meta.len(),
                binding_watermark: None,
            };
            bound_in_log(channel, &source);
            let (id, key) =
                reserve_receipt(&shared, channel, channel + 1, &source, "first", false).await;
            r3_authorized(&shared, channel, &id, &key).await;
            shared
                .mailbox(cid)
                .v2_request(move |slot| {
                    let queue = slot.as_mut().unwrap();
                    if matches!(case, "recorded" | "started") {
                        queue.payload_started(&key, 10_001)?;
                    }
                    for (n, text) in [(2, "second"), (3, "third")] {
                        let item = serde_json::from_value(json!({
                            "author_id": 7, "message_id": channel + n, "channel_id": channel,
                            "text": text, "queued_generation": 1
                        }))
                        .unwrap();
                        assert!(queue.enqueue(&item)?);
                    }
                    Ok(())
                })
                .await
                .unwrap();
            match case {
                "recorded" => {
                    busy_rows(&mut file, codex, 2, "first");
                    if codex {
                        for row in codex_reply("one", "the joined answer", "final_answer") {
                            writeln!(file, "{row}").unwrap();
                        }
                    }
                }
                "queued" if codex => writeln!(file, "{}", codex_input("one", "first")[0]).unwrap(),
                "queued" => {
                    let record = json!({"type":"queue-operation", "operation":"enqueue",
                        "sessionId":"native", "content":"first"});
                    writeln!(file, "{record}").unwrap();
                }
                "torn" => file.write_all(b"{").unwrap(),
                "changed" => {
                    let mut next = source;
                    next.session_id = "next".into();
                    next.transcript = root.join(format!("next-{channel}.jsonl"));
                    let meta = File::create(&next.transcript).unwrap().metadata().unwrap();
                    next.file =
                        crate::services::tui_o::shadow::capture::file_identity(&meta).into();
                    bound_in_log(channel, &next);
                }
                _ if codex => writeln!(file, "{}", codex_input("one", "quote: first")[0]).unwrap(),
                _ => writeln!(file, "{}", user("quote", "quote: first")).unwrap(),
            }
            cases.push((cid, case, id));
        }
        stop_shared(shared).await;
        for generation in [2, 3] {
            let shared = boot(generation);
            for (cid, case, id) in &cases {
                let mailbox = shared.mailbox(*cid);
                let (_wake, _) = ResumeOwnerWakeProbe::install(&shared, *cid, &mailbox);
                assert!(Box::pin(owner_recover(&shared, *cid)).await);
                let queued = mailbox
                    .v2_request(|slot| {
                        Ok(slot
                            .as_ref()
                            .unwrap()
                            .snapshot
                            .items
                            .iter()
                            .map(|m| m.text.clone())
                            .collect::<Vec<_>>())
                    })
                    .await
                    .unwrap();
                let expected = if *case == "missing" {
                    vec!["first", "second", "third"]
                } else {
                    vec!["second", "third"]
                };
                assert_eq!(queued, expected, "{provider:?} {case} boot {generation}");
                let posts = sqlx::query_as::<_, (String, String)>(
                    "SELECT session_key, content FROM message_outbox
                     WHERE target=$1 AND reason_code IN ('hosted.recovery_refusal', 'retained.unconfirmed')"
                ).bind(format!("channel:{}", cid.get())).fetch_all(&pool).await.unwrap();
                assert_eq!(
                    posts.len(),
                    usize::from(matches!(*case, "started" | "torn" | "changed")),
                    "{case}"
                );
                if let Some((key, text)) = posts.first() {
                    assert!(key.contains(&format!(":{}:claim-", cid.get() + 1)));
                    assert!(text.contains("다시 보내"));
                }
                if *case == "recorded" {
                    let owner = active_owner(&shared, cid.get()).await;
                    assert!(
                        matches!(
                            owner.lock().await.settlement().attempt(id).unwrap().phase,
                            AttemptPhase::Receipted { .. }
                        ),
                        "{provider:?} boot {generation}"
                    );
                    assert!(!owned_receipts(&owner, id).await.is_empty());
                }
            }
            stop_shared(shared).await;
        }
    }
    pool.close().await;
    db.drop().await;
}

pub(in crate::services::chat) async fn steered_group(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    target: Value,
    answered: &str,
    bodies: &[&str],
) {
    let inputs: Vec<_> = bodies
        .iter()
        .enumerate()
        .map(|(i, body)| (channel + i as u64 + 2, *body))
        .collect();
    let receive = prepare_steered_group(shared, root, channel, target, answered, &inputs).await;
    receive.await;
}

pub(in crate::services::chat) async fn prepare_steered_group(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    target: Value,
    answered: &str,
    inputs: &[(u64, &str)],
) -> futures::future::BoxFuture<'static, ()> {
    let codex = shared.provider == ProviderKind::Codex;
    let path = root.join("runtime/steered.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let transcript = path.with_extension("jsonl");
    let mut file = File::create(&transcript).unwrap();
    if codex {
        codex_prompt(&mut file, "native", 1_796_439_600_250);
    } else {
        let started = answer("answer", "the native answer");
        writeln!(file, "{}\n{started}", user("own", FRAME)).unwrap();
    }
    let metadata = file.metadata().unwrap();
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    let source = crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target,
            shared.provider.as_str().into(),
            "native".into(),
            transcript,
        ),
        file: [dev, ino],
        offset: metadata.len(),
        binding_watermark: None,
    };
    let mut joins = vec![];
    for &(message, body) in inputs {
        let (id, key) = reserve_receipt(shared, channel, message, &source, body, false).await;
        r3_keyed(shared, channel, &id, &key).await;
        busy_rows(&mut file, codex, if body == answered { 2 } else { 3 }, body);
        joins.push(id);
    }
    let shared = shared.clone();
    let writer = root.join("writer");
    Box::pin(async move {
        if codex {
            let owner = active_owner(&shared, channel).await;
            let fixture = receipt_fixture(&owner, &joins[0], &path).await;
            let mut capture = SupplyCapture::new(&fixture, &writer, true);
            native_poll(&mut capture, &shared).await;
            for id in joins {
                assert!(!owned_receipts(&owner, &id).await.is_empty());
            }
        }
    })
}

fn closing_row(shared: &SharedData) -> String {
    if shared.provider == ProviderKind::Codex {
        codex_event("task_complete", "one").to_string()
    } else {
        CLOSE.into()
    }
}

pub(in crate::services::chat) struct RunningTurn {
    owner: EffectOwner,
    id: AttemptId,
    transcript: File,
    close: String,
    capture: SupplyCapture,
}

impl RunningTurn {
    pub(in crate::services::chat) async fn start(
        shared: &Arc<SharedData>,
        root: &Path,
        channel: u64,
        target: Value,
    ) -> Self {
        let run = b2b_context(channel, channel + 1);
        let path = root.join("runtime/running.json");
        let context = Some(run.stored());
        let (f, id, owner) = effect_fixture_with_context(
            shared,
            &path,
            channel,
            run.user_msg_id,
            true,
            target,
            context,
        )
        .await;
        b2b_active(&f, shared).await;
        let transcript = if shared.provider == ProviderKind::Codex {
            let source = f.ticket.source.as_ref().unwrap();
            let mut file = File::create(&source.transcript).unwrap();
            codex_prompt(&mut file, &source.session_id, 1_796_439_600_250);
            for row in codex_reply("one", "the native answer", "final_answer") {
                writeln!(file, "{row}").unwrap();
            }
            file
        } else {
            primary_rows(&f, false)
        };
        let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
        Self {
            owner,
            id,
            transcript,
            close: closing_row(shared),
            capture,
        }
    }

    pub(in crate::services::chat) async fn adopt(
        shared: &Arc<SharedData>,
        root: &Path,
        channel: u64,
    ) -> Self {
        use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
        use sha2::{Digest, Sha256};
        let owner = active_owner(shared, channel).await;
        let (id, ticket) = poll_within(
            async || {
                let store = owner.lock().await;
                store
                    .settlement()
                    .attempts()
                    .filter(|(_, attempt)| attempt.phase.may_have_sent())
                    .filter(|(_, attempt)| attempt.phase.source().is_some())
                    .find_map(|(id, _)| Some((id.clone(), store.native_ticket(id)?)))
                    .ok_or_else(|| "no sent input holds a bound source".to_string())
            },
            WAIT_CAP,
            "the running turn's native custody",
        )
        .await
        .unwrap();
        let source = ticket.source.as_ref().unwrap();
        let transcript = File::options()
            .append(true)
            .open(&source.transcript)
            .unwrap();
        let mut capture = SupplyCapture::resume_at_scope(
            &ticket,
            &root.join("writer"),
            true,
            (0, hex::encode(Sha256::digest(b""))),
            source.file[0],
            (
                source.target["owner"].as_str().unwrap(),
                source.target["execution_nonce"].as_str().unwrap(),
            ),
            |event| {
                let log = ChannelBindingLog::new(channel, event.provider);
                log.binding_events_since(channel, 0).unwrap()
            },
        );
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
        Self {
            owner,
            id,
            transcript,
            close: closing_row(shared),
            capture,
        }
    }

    pub(in crate::services::chat) async fn cancelled(mut self, shared: &Arc<SharedData>) {
        let (owner, id, capture) = (&self.owner, &self.id, &mut self.capture);
        poll_within(
            async || {
                native_poll(capture, shared).await;
                let store = owner.lock().await;
                let phase = &store.settlement().attempt(id).unwrap().phase;
                matches!(phase, AttemptPhase::Retired { .. })
                    .then_some(())
                    .ok_or_else(|| format!("{phase:?}"))
            },
            WAIT_CAP,
            "the aborted turn retires",
        )
        .await
        .unwrap();
        retired(owner, id, ResultKind::Cancelled).await;
    }

    pub(in crate::services::chat) async fn log_at(&self, root: &Path) -> BindingLogRoot {
        let log = BindingLogRoot::enter(root);
        let ticket = self.owner.lock().await.native_ticket(&self.id).unwrap();
        bound_in_log(ticket.channel_id, ticket.source.as_ref().unwrap());
        log
    }

    pub(in crate::services::chat) fn answered(&mut self) {
        writeln!(self.transcript, "{}", self.close).unwrap();
    }

    pub(in crate::services::chat) async fn assert_retired(self, answered: bool) {
        let result = if answered {
            ResultKind::Executed
        } else {
            ResultKind::Cancelled
        };
        retired(&self.owner, &self.id, result).await;
    }

    pub(in crate::services::chat) async fn settling(mut self, shared: &Arc<SharedData>) {
        self.answered();
        let (owner, id) = (&self.owner, &self.id);
        let committed = async {
            loop {
                let store = owner.lock().await;
                let phase = &store.settlement().attempt(id).unwrap().phase;
                if matches!(phase, AttemptPhase::OutcomeCommitted { .. }) {
                    return;
                }
                drop(store);
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            biased;
            () = committed => {}
            () = native_poll(&mut self.capture, shared) => panic!("the turn closed at once"),
        }
    }

    pub(in crate::services::chat) async fn end(mut self, shared: &Arc<SharedData>) {
        self.answered();
        native_poll(&mut self.capture, shared).await;
        self.assert_retired(true).await;
    }
}

async fn stored_interrupt_barrier_replays(boot: bool) {
    let mark = "[Request interrupted by user]";
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = r3_boot(&root, &authority, &pool, 1);
    let mut run = b2b_context(81480481, 81480482);
    run.session_key = Some(
        crate::services::chat::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &shared.provider,
            run.tmux_session_name.as_deref().unwrap(),
        ),
    );
    let (f, id, mut owner) = effect_fixture_with_context(
        &shared,
        &root.join("runtime/interrupt.json"),
        run.channel_id,
        run.user_msg_id,
        true,
        effect_target(&root),
        Some(run.stored()),
    )
    .await;
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"user","uuid":"stop","sessionId":"native","message":{"content":[{"type":"text","text":mark}]}}),
    ].map(|row| format!("{row}\n"));
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, rows.concat()).unwrap();
    b2b_active(&f, &shared).await;
    use crate::services::chat::admin_host_guard::tests as api;
    run.turn_nonce = Some(f.ticket.owning_episode.as_ref().unwrap().turn_nonce.clone());
    let key = api::start_writer_session(&shared, &run).await;
    let (own, end) = (rows[0].len() as u64, rows.concat().len() as u64);
    exact_member(&owner, &id, &f, own, end).await;
    let hashes = crate::services::tui_input::human_frame::history::v2::native::frame_hashes(mark);
    let stamp =
        registrations_fingerprint(&owner.lock().await.native_evidence_registrations()).unwrap();
    let observed: Barrier = serde_json::from_value(serde_json::json!({
        "namespace":id.namespace,"ticket":f.ticket,"membership_range":[0,own],
        "membership_row":"own","foreign_range":[own,end],"foreign_row":"stop",
        "foreign_hashes":hashes,"through":end,"registrations_fingerprint":stamp
    }))
    .unwrap();
    let typed = settlement::Barrier::foreign(observed).unwrap();
    owner
        .lock()
        .await
        .commit_observed_barrier(&id, &f.ticket, typed.clone())
        .await
        .unwrap();
    if boot {
        drop(owner);
        drop(shared);
        shared = r3_boot(&root, &authority, &pool, 2);
        owner = effect_owner(&shared, f.ticket.channel_id).await;
    }
    assert_eq!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .barrier(),
        Some(&typed)
    );
    let mut capture = SupplyCapture::new(&f, &root.join("terminal-store"), true);
    let (bad, bad_calls) = recording_port(&f, &shared, &capture, None, true);
    capture.sources.offer_native(&bad).await;
    assert!(bad_calls.lock().unwrap().offers[0].is_err());
    assert_eq!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .barrier(),
        Some(&typed),
    );
    let mut retry = SupplyCapture::new(&f, &root.join("terminal-reobserve"), true);
    let (port, calls) = recording_port(&f, &shared, &retry, None, false);
    retry.sources.offer_native(&port).await;
    assert_eq!(calls.lock().unwrap().offers, [Ok(true)]);
    assert_eq!(
        serde_json::to_value(&calls.lock().unwrap().proofs[0]).unwrap()["supersedes"]["interrupt_row"],
        "stop",
    );
    assert_retired(&owner, &id, settlement::Disposition::Cancelled).await;
    api::assert_writer_idle(&pool, &key).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_terminal_stored_interrupt_barrier_replays_live_and_after_boot_pg() {
    if !crate::services::chat::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::native_8148_terminal_stored_interrupt_barrier_replays_live_and_after_boot_pg"
    )) {
        return;
    }
    stored_interrupt_barrier_replays(false).await;
    stored_interrupt_barrier_replays(true).await;
}

async fn released_by_its_writer(shared: &Arc<SharedData>, channel: ChannelId) {
    poll_within(
        async || match shared.mailbox(channel).has_active_turn().await {
            Ok(false) => Ok(()),
            active => Err(format!("active turn: {active:?}")),
        },
        WAIT_CAP,
        "the exited provider's turn ends without the periodic recovery pass",
    )
    .await
    .unwrap();
}

struct NextCodexLaunch(Option<crate::domain::host_observation::EffortResume>);

impl crate::services::codex::hosted_turn::CodexHostedPorts for NextCodexLaunch {
    fn attach(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &crate::services::tui_prompt_dedupe::binding_events::SourceId,
        _: crate::services::claude::hosted_turn::Confirmed<'_>,
    ) -> Result<bool, String> {
        Err("no attach".into())
    }

    fn confirm_bound(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: crate::services::claude::hosted_turn::Confirmed<'_>,
    ) -> Result<(), String> {
        Err("no bound".into())
    }

    fn owner_port(&self) -> crate::services::hosted_launch::OwnerPort {
        crate::services::chat::SESSION_OWNER_PORT
    }

    fn effort_resume(
        &self,
    ) -> Result<Option<crate::domain::host_observation::EffortResume>, String> {
        Ok(self.0.clone())
    }
}

fn started_codex(root: &Path, channel: u64) -> (String, String, PathBuf) {
    use crate::services::tui_prompt_dedupe::{
        self as dedupe,
        binding_context::{CapturedContext, HookBindingEnvelope, PreparedIncarnation},
        binding_events::HookSignal,
    };
    let native = uuid::Uuid::new_v4().to_string();
    let sessions = root.join("codex/sessions");
    let day = sessions.join("2026/12/25");
    fs::create_dir_all(&day).unwrap();
    let rollout = day.join(format!("rollout-{native}.jsonl"));
    let now = chrono::Utc::now();
    let meta = serde_json::json!({"type":"session_meta","timestamp":now,"payload":{
        "id":native,"timestamp":now,"source":"cli","cwd":"/tmp","originator":"codex_cli_rs"}});
    fs::write(&rollout, format!("{meta}\n")).unwrap();
    let logical = "fixture-pane";
    let prepared = PreparedIncarnation::prepare_at(
        "codex",
        logical,
        Some(channel),
        None,
        false,
        Some(sessions),
    )
    .unwrap();
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(logical, Some(&prepared))
        .unwrap();
    let nonce = prepared.context.execution_nonce.clone();
    let registration = HostedExecutionGuard(logical.to_owned(), nonce.clone());
    dedupe::install_hosted_execution(logical, &nonce);
    dedupe::register_codex_hosted_placeholder(logical, channel);
    let hook = HookSignal {
        event: "session_start".into(),
        source: Some("startup".into()),
        transcript_path: Some(rollout.display().to_string()),
        received_at: now,
        published_at: None,
    };
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(prepared.context.into()),
        observed: Default::default(),
    };
    assert!(dedupe::observe_codex_hosted_hook(&native, &hook, Some(&envelope)).is_some());
    drop(registration);
    let _ = dedupe::clear_tmux_runtime_binding(logical);
    (nonce, native, rollout)
}

#[tokio::test]
async fn a_codex_exit_mid_turn_resumes_its_thread_for_the_next_message_pg() {
    codex_exit_mid_turn(true, None).await;
    for kind in [HostKind::Rex, HostKind::HerdrCore] {
        codex_exit_mid_turn(true, Some(&FakeCore::start(kind))).await;
    }
}

#[tokio::test]
async fn a_codex_pane_closed_mid_turn_resumes_its_thread_for_the_next_message_pg() {
    codex_exit_mid_turn(false, None).await;
}

async fn codex_exit_mid_turn(status_written: bool, core: Option<&FakeCore>) {
    use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
    use crate::services::chat::{
        finish::{active_supply::canonical_host, native_prepare::fixtures::activate},
        queue::resume_intent::hosted_resume,
    };
    use crate::services::codex::hosted_turn::{CodexHostedTurn, launch_of_for_test};
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let _log = BindingLogRoot::enter(&root);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
    shared.settings.write().await.provider = ProviderKind::Codex;
    activate(&shared, &root);
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 94830002;
    let (nonce, native, rollout) = started_codex(&root, channel);
    let (target, _hosts) = running_fixture(&pool, &shared, &rig, channel, &nonce, core).await;

    let meta = fs::metadata(&rollout).unwrap();
    let source = crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target,
            "codex".into(),
            native.clone(),
            rollout.clone(),
        ),
        file: [meta.dev(), meta.ino()],
        offset: meta.len(),
        binding_watermark: None,
    };
    let mut run = b2b_context(channel, channel + 1);
    run.provider = ProviderKind::Codex;
    if core.is_some() {
        run.logical_channel_id = Some(channel + 3);
        run.thread_id = Some(channel);
    }
    let input = (run.user_msg_id, run.user_text.as_str(), Some(run.stored()));
    let (id, key) = r3_reserve_at(&shared, channel, input, "mid-turn", &source, true, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners.bind_source(channel, &id, source, 1).await.unwrap();
    let owner = r3_channel(&shared, channel).await;
    let ticket = owner.lock().await.native_ticket(&id).unwrap();
    let f = Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            root.join("runtime/frames.json"),
        ),
        ticket,
        input: serde_json::Value::Null,
    };
    let (turn, _) = b2b_active(&f, &shared).await;
    r3_keyed(&shared, channel, &id, &key).await;
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    for row in [
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"one"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "internal_chat_message_metadata_passthrough":{"turn_id":"one"},
            "content":[{"type":"input_text","text":"한국어 원본 입력"}]}}),
        json!({"type":"turn_context","payload":{"turn_id":"one","model":"gpt-6.2-sol"}}),
        json!({"type":"response_item","payload":{"type":"custom_tool_call","id":"c","call_id":"run",
            "name":"exec","input":"await tools.exec_command({cmd:'sleep 90'})"}}),
        json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"run"}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    let mut capture = SupplyCapture::new(&f, &root, true);
    capture.poll(&shared).await;
    let finish_writer = serve_writer(
        channel,
        &shared,
        ShadowProvider::Codex,
        capture.writer,
        capture.bindings,
    );

    if status_written {
        exit_provider("codex", &nonce, &root, &rig, core);
    } else {
        rig.end();
    }
    released_by_its_writer(&shared, turn.channel_id).await;
    finish_writer().await;

    let HostedLookup::Found(row) = canonical_host(&shared, &pool, turn.channel_id).await else {
        panic!("canonical row");
    };
    let crate::db::dispatched_sessions::hosted_execution::HostedRecord::Known(record) = &row.record
    else {
        panic!("retired execution");
    };
    let notices = exit_notices(&pool, channel).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("작업이 끝나 답변이 멈췄어요"));
    assert_interrupted(false, &notices[0], &capture.posts.to(channel)[0]);
    let next = NextCodexLaunch(hosted_resume(&shared, turn.channel_id).await.unwrap());
    let at = record.location.as_ref().unwrap();
    let launch = launch_of_for_test(
        &CodexHostedTurn {
            session_id: None,
            pool: &pool,
            owner: record.owner.clone(),
            channel_id: channel,
            endpoint: crate::services::hosted_launch::HostedLaunchEndpoint {
                execution_node: at.execution_node.clone(),
                config_key: at.endpoint_config_key.clone(),
                socket_addr: at.socket_addr.clone(),
                session_name: at.named_session.clone(),
            },
            row: Some(&row.record),
            prompt: "next message",
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            compact_token_limit: None,
            cancel: None,
            bootstrap: false,
        },
        Some(&root.join("codex")),
        &next,
        crate::services::chat::SESSION_OWNER_PORT,
    );
    let launch = launch.map(|launch| (launch.resume, launch.expected_native_session_id));
    pool.close().await;
    db.drop().await;
    assert_eq!(launch, Ok((true, Some(native))));
}

pub(in crate::services::chat) mod restarted_stop_tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
    use crate::services::chat::admin_host_guard::tests::start_writer_session;
    use crate::services::chat::input::test_fixture::StoredRuntime;
    use crate::services::chat::make_shared_data_for_tests_with_storage as make;
    use crate::services::chat::stop::CommandStop;
    use crate::services::chat::stop::codex_stop_delivery::{HostedDelivery, HostedStop};
    use crate::services::chat::stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
    use crate::services::chat::stop::codex_stop_delivery_test_support::{
        Case, Switch, capture_stop_events,
    };
    use crate::services::chat::stop::judged_stop::begin_slash_stop;
    use crate::services::chat::stop::stop_host::tests::Fixture as HostFixture;
    use crate::services::claude_tui::activity;
    use crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE;
    use crate::services::session_host::HostKind::{HerdrCore, Rex};
    use crate::services::session_host::registry::session_core_rig_tests::boot_config;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use crate::services::tui_prompt_dedupe::TEST_LOCK;
    use ProviderKind::{Claude, Codex};
    #[derive(Debug, Clone, Copy)]
    enum Reply {
        First,
        Fresh,
        Several,
        Thread,
        Direct,
        Ended,
        FinishedLive,
        Unmatched,
        Mixed,
        NotBusy,
        UnreadLive,
        UnreadIdle,
        Aborted,
        Late,
        Retry,
        Writer,
        Blocked,
        Retired,
        Submitted,
        ToolRunning,
        ToolDone,
        Compacted,
        Question,
        Permission,
        BackgroundPermission,
        OtherQuestion,
        AfterCompact,
        AfterCompactThread,
    }

    #[test]
    fn slash_stop_after_the_answer_releases_the_waiting_queue_once_pg() {
        check_stops(
            125520,
            &[
                (Rex, Claude, Reply::FinishedLive),
                (HerdrCore, Codex, Reply::FinishedLive),
                (Rex, Claude, Reply::Unmatched),
                (HerdrCore, Claude, Reply::Mixed),
            ],
        );
    }

    #[test]
    fn unread_result_defers_queued_terminal_input_until_own_end_pg() {
        check_stops(
            125550,
            &[
                (HerdrCore, Codex, Reply::UnreadLive),
                (HerdrCore, Codex, Reply::UnreadIdle),
            ],
        );
    }

    #[test]
    fn codex_releases_an_unmatched_handoff_only_after_its_own_end_pg() {
        use Reply::*;
        check_stops(
            125530,
            &[
                (HerdrCore, Codex, Unmatched),
                (HerdrCore, Codex, NotBusy),
                (Rex, Codex, Writer),
                (Rex, Codex, Aborted),
                (HerdrCore, Codex, Retry),
                (HerdrCore, Codex, Late),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_the_codex_input_sent_during_compaction_once_pg() {
        check_stops(
            109730,
            &[
                (Rex, Codex, Reply::AfterCompact),
                (HerdrCore, Codex, Reply::AfterCompactThread),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_the_restarted_reply_on_the_first_request_pg() {
        use Reply::*;
        check_stops(
            109680,
            &[
                (Rex, Claude, First),
                (Rex, Claude, Several),
                (Rex, Claude, Fresh),
                (HerdrCore, Claude, Several),
                (Rex, Claude, Thread),
                (Rex, Codex, Several),
                (HerdrCore, Codex, Several),
                (HerdrCore, Codex, Thread),
                (Rex, Claude, Ended),
                (HerdrCore, Claude, Blocked),
            ],
        );
    }

    #[test]
    fn slash_stop_leaves_a_direct_claude_turn_after_restart_and_reports_why_pg() {
        check_stops(109690, &[(Rex, Claude, Reply::Direct)]);
    }

    #[test]
    fn slash_stop_on_a_settled_claude_turn_answers_no_active_turn_pg() {
        check_stops(
            109700,
            &[
                (Rex, Claude, Reply::Retired),
                (HerdrCore, Claude, Reply::Retired),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_a_restarted_claude_turn_without_open_text_pg() {
        use Reply::*;
        check_stops(
            109710,
            &[
                (Rex, Claude, Submitted),
                (Rex, Claude, ToolRunning),
                (HerdrCore, Claude, ToolRunning),
                (Rex, Claude, ToolDone),
                (Rex, Claude, Compacted),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_a_restarted_claude_turn_waiting_for_an_answer_pg() {
        use Reply::*;
        check_stops(
            109720,
            &[
                (HerdrCore, Claude, Question),
                (HerdrCore, Claude, Permission),
                (HerdrCore, Claude, BackgroundPermission),
                (HerdrCore, Claude, OtherQuestion),
            ],
        );
    }

    #[test]
    fn slash_stop_cancels_a_restarted_codex_prompt_once_pg() {
        check_stops(
            109740,
            &[
                (HerdrCore, Codex, Reply::Permission),
                (Rex, Codex, Reply::Question),
            ],
        );
    }

    fn check_stops(first: u64, cases: &[(HostKind, ProviderKind, Reply)]) {
        use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
        use crate::services::tui_o::cutover::test_override::force_channels;
        let _host = HostFixture::new();
        let cases = (first..).zip(cases);
        let writers: Vec<_> = cases
            .clone()
            .filter(|(_, (_, _, reply))| {
                matches!(
                    reply,
                    Reply::NotBusy | Reply::UnreadLive | Reply::UnreadIdle
                )
            })
            .map(|(n, _)| (Case::channel(n).get(), CodexTui))
            .collect();
        let channels: Vec<_> = writers.iter().map(|&(channel, _)| channel).collect();
        let install = move || (!writers.is_empty()).then(|| force_channels(&writers));
        let _site = install();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || {
                HOSTED_CANCEL_OVERRIDE.set(Some(true));
                std::mem::forget(install());
            })
            .build()
            .unwrap();
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _switch = Switch::on();
        let db = runtime.block_on(TestPostgresDb::create());
        let pool = runtime.block_on(db.connect_and_migrate());
        let session_root = crate::config::runtime_root().unwrap();
        let _log = TestBindingRoot::enter(Some(&session_root));
        let mut failures = Vec::new();
        for (n, &(kind, ref provider, reply)) in cases {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let case = runtime.block_on(Case::new(make, &pool, &session_root, provider.clone(), n));
            let channel = case.channel.get();
            let _turns = TestConfirmation::new(channel);
            let core = FakeCore::start(kind);
            let mut record = case.record.clone();
            let hosts = runtime.block_on(core.take_over_stored(&pool, &mut record, &[]));
            let _scope = if matches!(reply, Reply::Thread | Reply::AfterCompactThread) {
                drop(hosts);
                let parent = channel + 100;
                let config = boot_config(
                    (&record.owner.owner_node, &parent.to_string(), provider),
                    kind,
                    &[&core],
                );
                let relation = force_relation_for_test(channel, Relation::Child { parent });
                (
                    crate::config::session_hosts::force_config_for_test(&config).with_screen(),
                    Some(relation),
                )
            } else {
                (hosts, None)
            };
            let asked = match reply {
                Reply::Question | Reply::OtherQuestion => Some(("AskUserQuestion", json!({}))),
                Reply::Permission => Some(("Bash", json!({}))),
                Reply::BackgroundPermission => Some(("Bash", json!({"run_in_background":true}))),
                _ => None,
            };
            let status = if asked.is_some() || matches!(reply, Reply::Blocked) {
                "blocked"
            } else {
                "working"
            };
            core.world().sessions[0].report(status);
            let stored = StoredRuntime::at(dir);
            let mut before = runtime.block_on(stored.restart(case.shared.clone()));
            Arc::get_mut(&mut before)
                .unwrap()
                .restart
                .current_generation = 1;
            let count = match reply {
                Reply::Submitted => 0,
                Reply::First => 1,
                _ => 4,
            };
            let unmatched = matches!(
                reply,
                Reply::Unmatched
                    | Reply::Mixed
                    | Reply::NotBusy
                    | Reply::UnreadLive
                    | Reply::UnreadIdle
                    | Reply::Writer
            );
            let f = runtime.block_on(record_input(&before, &case, dir, &record, count, unmatched));
            if unmatched
                || matches!(
                    reply,
                    Reply::FinishedLive | Reply::Aborted | Reply::Retry | Reply::Late
                )
            {
                use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
                use crate::services::provider::cancel_token_claude_interrupt::HostedSubmission;
                use crate::services::turn_orchestrator::test_support::queue_item;
                let (turn, token) = runtime.block_on(b2b_active(&f, &before));
                let state = token.prepare_hosted_interrupt(provider.clone(), &record.owner);
                if *provider == Claude && unmatched {
                    use crate::services::claude_tui::host_input::InputRun;
                    use crate::services::provider::cancel_token_claude_interrupt::HostedTurnStart;
                    use crate::services::provider::hosted_before_start::claude_observed_input;
                    let mut start =
                        HostedTurnStart::at_end_of(&record.execution_nonce, &case.path, None);
                    start.offset = f.ticket.source.as_ref().unwrap().offset;
                    claude_observed_input(Some(&token), || start, || InputRun::Applied).unwrap();
                } else {
                    state.submission.lock().unwrap().submission = HostedSubmission::Submitted;
                }
                let mailbox = before.mailbox(case.channel);
                let next = queue_item(channel, 1_430_000_000_000_000_000 + n, 7, 1, ORIGINAL);
                let ticket = admission::AdmissionTicket::new();
                let admitted = admission::admit(&mailbox, &next, ticket.clone());
                assert_eq!(
                    runtime.block_on(admitted),
                    admission::Admission::Accepted(ticket)
                );
                let mut events = subscribe_turn_completion_events(&before);
                let mut wakes = || {
                    std::iter::from_fn(|| events.try_recv().ok())
                        .filter(|e| e.queue_is_eligible())
                        .map(|e| (e.channel_id, e.turn_id))
                        .collect::<Vec<_>>()
                };
                let stop = || {
                    runtime
                        .block_on(begin_slash_stop(&before, provider, case.channel, 7))
                        .0
                };
                if matches!(reply, Reply::Retry | Reply::Late) {
                    assert!(matches!(
                        stop(),
                        CommandStop::Hosted(HostedStop::Requested(HostedDelivery::NotSent(_)))
                    ));
                }
                if *provider == Codex {
                    let actual = case.token.hosted_interrupt_state().unwrap();
                    assert!(state.record_turn_start(actual.turn_start.get().unwrap().clone()));
                    case.append_claude_row(codex_event("task_complete", "another"));
                }
                runtime.block_on(before.native_effects().settle_idle(case.channel, &token));
                assert!(runtime.block_on(mailbox.has_active_turn()).unwrap());
                assert!(wakes().is_empty(), "{reply:?} woke before its own end");
                let finish = || {
                    if *provider == Codex {
                        let end = if matches!(reply, Reply::Aborted) {
                            "turn_aborted"
                        } else {
                            "task_complete"
                        };
                        case.append_claude_row(codex_event(end, "turn-a"));
                    } else {
                        case.append_claude_row(json!({"type":"system","subtype":"turn_duration"}));
                    }
                    core.world().sessions[0].report("idle");
                };
                if !matches!(reply, Reply::UnreadLive) {
                    finish();
                }
                if *provider == Claude && unmatched {
                    runtime.block_on(before.native_effects().settle_idle(case.channel, &token));
                    assert!(runtime.block_on(mailbox.has_active_turn()).unwrap());
                }
                match reply {
                    Reply::Mixed => {
                        case.append_claude_row(json!({"type":"user","uuid":"other","sessionId":"parent",
                            "timestamp":chrono::Utc::now(),"message":{"role":"user","content":"direct"}}));
                        case.append_claude_row(part(9));
                        case.append_claude_row(json!({"type":"system","subtype":"turn_duration"}));
                        assert!(matches!(
                            stop(),
                            CommandStop::Hosted(result) if result.observation().reason == Some("idle")
                        ));
                        assert!(
                            runtime.block_on(mailbox.has_active_turn()).unwrap()
                                && wakes().is_empty()
                        );
                        continue;
                    }
                    Reply::NotBusy | Reply::UnreadLive | Reply::UnreadIdle => {
                        use crate::services::chat::input::start::test_support::{
                            handoff_for_test, owner_input::busy_source::RunningTarget,
                        };
                        use crate::services::chat::queue::input_owner::{
                            origin::InputOrigin,
                            refusal::{Cause, Refusal},
                        };
                        use crate::services::hosted_launch::{
                            force_writer_accepts, o_store_for_test,
                        };
                        let _ready = force_writer_accepts(Some(true));
                        let (store, era) = o_store_for_test(&session_root, &channels);
                        store
                            .open_channel(&era, channel)
                            .unwrap()
                            .unwrap()
                            .set_binding_checkpoint(1)
                            .unwrap();
                        let cause = if matches!(reply, Reply::NotBusy) {
                            Cause::NotBusy
                        } else {
                            runtime.block_on(async {
                                use crate::db::agents::{can_join_turn, channel_ai, visible};
                                channel_ai(&pool, channel, channel, provider, None)
                                    .await
                                    .unwrap();
                                visible(
                                    &pool,
                                    channel,
                                    provider.as_str(),
                                    &[next.message_id - 2],
                                    None,
                                )
                                .await
                                .unwrap();
                                assert!(can_join_turn(&pool, channel, provider.as_str()).await);
                                visible(
                                    &pool,
                                    channel,
                                    "claude",
                                    &[next.message_id - 1],
                                    Some(902),
                                )
                                .await
                                .unwrap();
                                assert!(!can_join_turn(&pool, channel, provider.as_str()).await);
                            });
                            Cause::TurnRunning
                        };
                        let _hold = matches!(reply, Reply::UnreadLive).then(|| {
                            crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(
                                channel,
                            )
                        });
                        let front = runtime
                            .block_on(grant_stalled_for_tests(mailbox.clone(), channel))
                            .unwrap();
                        let session = record.owner.logical_key.clone();
                        let key = Some(format!("codex/{}/{NODE}:{session}", before.token_hash));
                        let row = RunningTarget {
                            channel,
                            session,
                            key,
                            token: Some(token.clone()),
                        };
                        let run = handoff_for_test(
                            (&mailbox, Some(pool.clone())),
                            provider,
                            (channel, front),
                            Some(&before),
                            (row, InputOrigin::Discord),
                        );
                        let result = runtime.block_on(run).0;
                        assert!(
                            core.world().sessions[0].typed.is_empty(),
                            "queued input pasted despite {reply:?}"
                        );
                        if matches!(reply, Reply::UnreadLive) {
                            let later = chrono::Utc::now().timestamp_millis() as u64 + 601_000;
                            let kept = runtime
                                .block_on(mailbox.v2_request(move |slot| {
                                    let owner = slot.as_mut().ok_or("no owner")?;
                                    owner.tick(later)?;
                                    Ok(owner.front().map(|front| front.1.message_id))
                                }))
                                .unwrap();
                            assert_eq!(kept, Some(next.message_id));
                        }
                        assert_eq!(
                            result.as_ref().map_err(|error| error.proof()),
                            Err(Refusal::BeforeKey(cause)),
                            "{result:?}"
                        );
                        if matches!(reply, Reply::UnreadLive) {
                            assert!(runtime.block_on(mailbox.has_active_turn()).unwrap());
                            assert!(wakes().is_empty());
                            finish();
                            runtime.block_on(
                                before.native_effects().settle_idle(case.channel, &token),
                            );
                        }
                    }
                    Reply::Writer => {
                        let mut capture = SupplyCapture::new(&f, &dir.join("finished"), true);
                        for _ in 0..2 {
                            runtime.block_on(native_poll(&mut capture, &before));
                        }
                    }
                    Reply::Late => {
                        let root = session_root.clone();
                        let actor = token.clone();
                        let progress = case.path.metadata().unwrap().len();
                        let config = boot_config(
                            (&record.owner.owner_node, &channel.to_string(), provider),
                            kind,
                            &[&core],
                        );
                        let reader = runtime.spawn_blocking(move || {
                            let _root = TestBindingRoot::enter(Some(&root));
                            let _hosts =
                                crate::config::session_hosts::force_config_for_test(&config)
                                    .with_screen();
                            actor
                                .hosted_interrupt_state()
                                .unwrap()
                                .own_start_observed_for_test(progress, "turn-a");
                        });
                        runtime.block_on(reader).unwrap();
                    }
                    _ => {
                        let CommandStop::Hosted(result) = stop() else {
                            panic!("{reply:?}")
                        };
                        assert!(
                            !runtime.block_on(mailbox.has_active_turn()).unwrap(),
                            "{reply:?} held after {result:?}"
                        );
                        assert_eq!(
                            result.observation().settlement,
                            Some("settled"),
                            "{result:?}"
                        );
                    }
                }
                assert!(
                    !runtime.block_on(mailbox.has_active_turn()).unwrap(),
                    "{provider:?}"
                );
                assert_eq!(
                    wakes(),
                    [(case.channel, Some(turn.user_msg_id))],
                    "{reply:?}"
                );
                let grant = || grant_stalled_for_tests(mailbox.clone(), channel);
                let (_, granted) = runtime.block_on(grant()).unwrap();
                assert_eq!(granted.message_id, next.message_id);
                assert_eq!(granted.text, ORIGINAL);
                assert!(runtime.block_on(grant()).is_none());
                assert!(core.world().sessions[0].keys.is_empty());
                continue;
            }
            let compact = matches!(reply, Reply::AfterCompact | Reply::AfterCompactThread);
            if compact {
                runtime.block_on(input_during_compact(&before, &case, dir, &record));
            }
            let shared = runtime.block_on(stored.restart(before));
            activity::forget_for_tests(&case.owner.logical_key);
            if matches!(reply, Reply::Direct | Reply::Ended | Reply::Retired) {
                case.append_claude_row(json!({"type":"system","subtype":"turn_duration"}));
            }
            if matches!(reply, Reply::Retired) {
                runtime
                    .block_on(
                        sqlx::query(
                            "UPDATE sessions SET active_turn_nonce=NULL WHERE channel_id=$1",
                        )
                        .bind(channel.to_string())
                        .execute(&pool),
                    )
                    .unwrap();
            }
            if matches!(reply, Reply::ToolRunning | Reply::ToolDone) {
                case.append_claude_row(json!({"type":"assistant","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"assistant","content":[
                {"type":"tool_use","id":"fg","name":"Bash","input":{}}]}}));
            }
            if matches!(reply, Reply::ToolDone) {
                case.append_claude_row(json!({"type":"user","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"fg","content":"ok"}]}}));
            }
            if matches!(reply, Reply::Compacted) {
                case.append_claude_row(json!({"type":"system","subtype":"compact_boundary",
                "compactMetadata":{"trigger":"auto"},"sessionId":"parent",
                "timestamp":chrono::Utc::now()}));
                case.append_claude_row(json!({"type":"user","uuid":"summary","isCompactSummary":true,
                "isVisibleInTranscriptOnly":true,"sessionId":"parent","timestamp":chrono::Utc::now(),
                "message":{"role":"user","content":"This session is being continued"}}));
                case.append_claude_row(part(9));
            }
            if matches!(reply, Reply::Direct | Reply::OtherQuestion) {
                case.append_claude_row(json!({"type":"user","uuid":"other","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":"private direct input"}}));
                case.append_claude_row(part(9));
            } else if *provider == Claude && !matches!(reply, Reply::Fresh) {
                activity::advance_clock_for_tests(
                    &case.owner.logical_key,
                    chrono::Duration::seconds(8),
                );
            }
            if let Some((name, input)) = &asked
                && *provider == Claude
            {
                case.append_claude_row(json!({"type":"assistant","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"assistant","stop_reason":"tool_use",
                "content":[{"type":"tool_use","id":"asked","name":name,"input":input}]}}));
            }
            let (logs, _capture) = capture_stop_events();
            let (stop, _) = runtime.block_on(begin_slash_stop(&shared, provider, case.channel, 7));
            let sent = matches!(
                stop,
                CommandStop::Hosted(HostedStop::Requested(HostedDelivery::Sent))
            );
            let codex_prompt = asked.is_some() && *provider == Codex;
            if (compact || codex_prompt) && sent {
                assert_eq!(core.world().sessions[0].keys.len(), 1);
                let again = runtime.block_on(begin_slash_stop(&shared, provider, case.channel, 7));
                assert!(matches!(
                    again.0,
                    CommandStop::Hosted(HostedStop::AlreadyRequested)
                ));
                assert_eq!(core.world().sessions[0].keys.len(), 1);
            }
            if compact && sent {
                case.append_claude_row(codex_event("task_complete", "turn-b"));
                case.append_claude_row(json!({"timestamp":chrono::Utc::now(),"type":"event_msg",
                    "payload":{"type":"task_started","turn_id":"direct"}}));
                for row in codex_input("direct", "from the terminal") {
                    case.append_claude_row(row);
                }
                let direct = runtime.block_on(begin_slash_stop(&shared, provider, case.channel, 7));
                assert!(matches!(direct.0, CommandStop::HostRefused));
            }
            let events = logs.lock().unwrap();
            let keys = core.world().sessions[0].keys.clone();
            let ok = match reply {
                Reply::Direct | Reply::OtherQuestion | Reply::Blocked => {
                    let reason = if matches!(reply, Reply::Blocked) {
                        "foreground"
                    } else {
                        "foreign_prompt"
                    };
                    matches!(stop, CommandStop::HostRefused)
                        && keys.is_empty()
                        && events
                            .iter()
                            .filter(|s| s.contains("restarted stop refused") && s.contains(reason))
                            .count()
                            == 1
                        && events.iter().all(|s| !s.contains("private direct input"))
                }
                Reply::Ended | Reply::Retired => {
                    matches!(stop, CommandStop::NoActiveTurn) && keys.is_empty()
                }
                _ => sent && matches!(keys.as_slice(), [key] if key == "esc" || key == "escape"),
            };
            if !ok {
                failures.push(format!(
                    "{kind:?} {provider:?} {reply:?} sent={sent} keys={keys:?} {events:?}"
                ));
            }
            assert_eq!(case.escapes(), 0);
        }
        assert!(failures.is_empty(), "{failures:#?}");
        runtime.block_on(pool.close());
        runtime.block_on(db.drop());
    }

    fn part(i: usize) -> Value {
        json!({"type":"assistant","uuid":format!("part-{i}"),"sessionId":"parent",
        "timestamp":chrono::Utc::now(),"apiBlockIndex":i,"message":{"id":"reply","role":"assistant",
        "stop_reason":null,"content":[{"type":"text","text":format!("part {i}")}]}})
    }

    fn reply_source(
        case: &Case,
        record: &HostedExecution,
    ) -> crate::domain::human_input::native_source::Source {
        let location = record.location.as_ref().unwrap();
        let target = json!({"host":location.host, "owner":record.owner.logical_key,
            "root":location.socket_addr, "execution_nonce":record.execution_nonce});

        let (dev, ino) =
            crate::services::tui_o::shadow::capture::file_identity(&case.path.metadata().unwrap());
        crate::domain::human_input::native_source::Source {
            origin: crate::domain::human_input::native_source::Source::origin(
                target,
                case.provider.as_str().into(),
                "parent".into(),
                case.path.clone(),
            ),
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        }
    }

    async fn input_during_compact(
        shared: &Arc<SharedData>,
        case: &Case,
        dir: &Path,
        record: &HostedExecution,
    ) {
        let channel = case.channel.get();
        case.append_claude_row(json!({"type":"event_msg","payload":{"type":"item_started",
            "turn_id":"turn-a","item":{"type":"ContextCompaction"}}}));
        let mut source = reply_source(case, record);
        source.offset = case.path.metadata().unwrap().len();
        let frame = crate::services::claude_tui::busy_inject::frame(
            "discord", "7", "tester", "ab12cd34", FRAME,
        );
        let (id, key) = reserve_receipt(shared, channel, channel + 2, &source, &frame, false).await;
        r3_keyed(shared, channel, &id, &key).await;
        case.append_claude_row(json!({"type":"compacted","payload":{"turn_id":"turn-a"}}));
        for row in codex_reply("turn-a", "done", "final_answer") {
            case.append_claude_row(row);
        }
        let owner = active_owner(shared, channel).await;
        let f = receipt_fixture(&owner, &id, &dir.join("next-frames.json")).await;
        let mut capture = SupplyCapture::new(&f, &dir.join("next-writer"), true);
        case.next_codex_turn()();
        for row in codex_input("turn-b", &frame).into_iter().chain(codex_reply(
            "turn-b",
            "working",
            "commentary",
        )) {
            case.append_claude_row(row);
        }
        native_poll(&mut capture, shared).await;
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
    }

    pub(in crate::services::chat) async fn record_reply(
        shared: &Arc<SharedData>,
        case: &Case,
        dir: &Path,
        record: &HostedExecution,
        count: usize,
    ) -> Fixture {
        record_input(shared, case, dir, record, count, false).await
    }

    async fn record_input(
        shared: &Arc<SharedData>,
        case: &Case,
        dir: &Path,
        record: &HostedExecution,
        count: usize,
        unmatched: bool,
    ) -> Fixture {
        use crate::services::chat::handoff::{ReplyRoute, build_agent_handoff_content};
        let channel = case.channel.get();
        let source = reply_source(case, record);
        let (message, frame) = if unmatched {
            (
                10_948_959_568_381_921_679,
                build_agent_handoff_content(
                    "sender",
                    "receiver",
                    "보고 요청",
                    None,
                    Some(false),
                    ReplyRoute::Mailbox,
                ),
            )
        } else {
            (channel + 1, "go".to_string())
        };
        let (id, key) = reserve_receipt(shared, channel, message, &source, &frame, true).await;
        r3_keyed(shared, channel, &id, &key).await;
        let owner = active_owner(shared, channel).await;
        let f = receipt_fixture(&owner, &id, &dir.join("frames.json")).await;
        let mut run = b2b_context(channel, message);
        run.turn_nonce = Some(f.ticket.owning_episode.as_ref().unwrap().turn_nonce.clone());
        run.session_key =
            sqlx::query_scalar("SELECT session_key FROM sessions WHERE channel_id=$1")
                .bind(channel.to_string())
                .fetch_one(shared.pg_pool.as_ref().unwrap())
                .await
                .unwrap();
        start_writer_session(shared, &run).await;
        if case.provider == Codex {
            for row in codex_input("turn-a", if unmatched { "보고 요청" } else { "go" }) {
                case.append_claude_row(row);
            }
        }
        for i in 0..count {
            if case.provider == Claude {
                case.append_claude_row(part(i));
            } else {
                for row in codex_reply("turn-a", &format!("part {i}"), "commentary") {
                    case.append_claude_row(row);
                }
            }
        }
        let mut capture = SupplyCapture::new(&f, &dir.join("writer"), true);
        native_poll(&mut capture, shared).await;
        assert_eq!(
            owned_receipts(&owner, &id).await.is_empty(),
            unmatched,
            "{:?} user receipt",
            case.provider
        );
        f
    }
}

pub(in crate::services::chat) mod joined_turn_tests {
    use super::restarted_stop_tests::record_reply;
    use super::*;
    use crate::config::session_hosts::force_config_for_test;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::chat::input::test_fixture::{StoredRuntime, seed_session};
    use crate::services::chat::make_shared_data_for_tests_with_storage as make;
    use crate::services::chat::queue::input_owner::ingress::enqueue;
    use crate::services::chat::stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
    use crate::services::chat::stop::codex_stop_delivery_test_support::Case;
    use crate::services::chat::stop::stop_host::tests::Fixture as HostFixture;
    use crate::services::hosted_admission::{Admission, force_for_test};
    use crate::services::hosted_launch::{force_writer_accepts, o_store_for_test};
    use crate::services::session_host::registry::session_core_rig_tests::boot_config;
    use crate::services::tui_o::cutover::{boot_ownership, test_override::force_channels};
    use crate::services::tui_o::{ownership::OwnershipGate, turn_mode::TestConfirmation};
    use crate::services::tui_prompt_dedupe::TEST_LOCK;
    use crate::services::turn_orchestrator::{
        QueuePersistenceContext,
        queued_head::root_test_support::{hydrate, queue},
        test_support::queue_item,
    };
    use ProviderKind::{Claude, Codex};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::services::chat) enum Busy {
        RoutineFirst,
        Subagents,
        Restarted,
        Switched,
    }

    pub(in crate::services::chat) async fn switch_ai(
        pool: &sqlx::PgPool,
        channel: u64,
        provider: &ProviderKind,
        first: u64,
        (http, session): (&Http, &str),
    ) {
        use crate::db::agents::{channel_ai, channel_snapshot, finish_switch, visible};
        use crate::services::chat::actions::text_command_match::is_text_command;
        use crate::services::chat::prompt::ChannelRecentContextManifestInput as Context;
        let other = if *provider == Claude { Codex } else { Claude };
        let (old, new) = (other.as_str(), provider.as_str());
        let choose = |change| channel_ai(pool, channel, channel, &other, change);
        choose(None).await.unwrap();
        for (name, id) in [(new, first - 3), (old, first - 2)] {
            visible(pool, channel, name, &[id], None).await.unwrap();
        }
        choose(Some(provider)).await.unwrap();
        finish_switch(pool, channel, &other, provider)
            .await
            .unwrap();
        let target = ChannelId::new(channel);
        let (http, input) = (Some(http), (first, &[][..]));
        let session = Some(session);
        Context::unread(
            Some(pool),
            new,
            http,
            target,
            session,
            input,
            is_text_command,
        )
        .await
        .unwrap();
        let state = channel_snapshot(pool, channel).await.unwrap();
        assert!(!state["read"][new]["from"].is_null(), "{state}");
    }

    pub(in crate::services::chat) async fn wait_behind(
        shared: &Arc<SharedData>,
        channel: u64,
        first: u64,
        busy: Busy,
    ) -> (Vec<(u64, String)>, Vec<u64>) {
        let target = ChannelId::new(channel);
        let provider = &shared.provider;
        let persistence = QueuePersistenceContext::new(provider, &shared.token_hash, None);
        hydrate(&shared.mailbox(target), persistence, target).await;
        let mut waits = Vec::new();
        if matches!(busy, Busy::RoutineFirst | Busy::Restarted) {
            waits = vec![
                (first + 1, "routine 1".to_owned()),
                (first + 2, "routine 2".to_owned()),
                (first + 3, "DISPATCH: separate".to_owned()),
            ];
        }
        for (id, text) in waits.iter().take(2) {
            let context = json!({"origin":"headless","source":"wake-watch",
                "metadata":{"routine_id":"fixture","interrupt_policy":"next_turn"}});
            let item = queue_item(channel, *id, 1, 5, text.clone());
            shared
                .mailbox(target)
                .v2_admit_ticket_with_context(item, format!("routine-{id}"), context)
                .await
                .unwrap();
        }
        let people: Vec<u64> = (first + 4..first + 11).collect();
        let texts = people.iter().map(|id| (*id, format!("person {id}")));
        for (id, text) in waits.iter().skip(2).cloned().chain(texts) {
            let input = chat::mailbox_ops::soft_input(
                id.into(),
                7.into(),
                text,
                None,
                Some("discord"),
                None,
            );
            let queued = enqueue(shared, provider, target, &input).await;
            assert!(queued.unwrap().enqueued);
        }
        (waits, people)
    }

    pub(in crate::services::chat) fn screen_turn_takes_people(provider: ProviderKind, busy: Busy) {
        let _host = HostFixture::new();
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let n = 125_600 + 10 * u64::from(provider == Codex) + busy as u64;
        let channel = Case::channel(n).get();
        let session_root = crate::config::runtime_root().unwrap();
        let core = FakeCore::start(HostKind::HerdrCore);
        let config = boot_config(
            (NODE, &channel.to_string(), &provider),
            core.kind(),
            &[&core],
        );
        let kind = if provider == Claude {
            ClaudeTui
        } else {
            CodexTui
        };
        let (root, stop) = (session_root.clone(), session_root.join("absent-stop"));
        let install = move || {
            (
                TestBindingRoot::enter(Some(&root)),
                force_channels(&[(channel, kind)]),
                force_for_test(Admission::new(true, Some(stop.clone()))),
                force_writer_accepts(Some(true)),
                force_config_for_test(&config).with_screen(),
            )
        };
        let _here = install();
        let _turns = TestConfirmation::new(channel);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || std::mem::forget(install()))
            .build()
            .unwrap()
            .block_on(screen_case(provider, n, busy, &core, &session_root));
    }

    async fn screen_case(
        provider: ProviderKind,
        n: u64,
        busy: Busy,
        core: &FakeCore,
        session_root: &Path,
    ) {
        use crate::services::chat::input::start::owner_drive_for_test;
        use crate::services::chat::queue::input_owner::drive;
        use crate::services::chat::test_fixtures::discord_http::MockDiscord;
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = tempfile::tempdir().unwrap();
        let case = Case::new(make, &pool, session_root, provider.clone(), n).await;
        let (target, channel) = (case.channel, case.channel.get());
        let mut record = case.record.clone();
        let hosts = core.take_over_stored(&pool, &mut record, &[]).await;
        let _hosts = hosts.with_screen();
        let source =
            crate::services::tui_o::shadow::binding_reader::source_id_for("parent", &case.path)
                .unwrap();
        let io = host::test_io::TestHost::new([(channel, source)]);
        let logical = case.owner.logical_key.clone();
        io.sessions.lock().unwrap().insert(channel, logical.clone());
        let gate = Arc::new(OwnershipGate::default());
        let _writer = (provider == Claude).then(|| {
            host::start_managed(ShadowProvider::Claude, true, boot_ownership(), || {
                host::HostParts {
                    io: io.clone(),
                    runtime_root: Some(session_root.to_owned()),
                    gate: gate.clone(),
                    readiness: host::process_readiness(),
                }
            })
        });
        let _store = if provider == Claude {
            gate.acquired();
            poll_within(
                async || {
                    host::channel_accepts(channel)
                        .then_some(())
                        .ok_or_else(|| format!("{:?}", io.alarms.0.lock().unwrap()))
                },
                WAIT_CAP,
                "the screen's answer writer",
            )
            .await
            .unwrap();
            None
        } else {
            let (store, era) = o_store_for_test(session_root, &[channel]);
            let mut opened = store.open_channel(&era, channel).unwrap().unwrap();
            opened.set_binding_checkpoint(1).unwrap();
            drop(opened);
            Some((store, era))
        };
        let transcript = case.path.clone();
        let writes = provider == Claude;
        {
            let mut world = core.world();
            world.sessions[0].report("working");
            world.on_input = Some(Box::new(move |session| {
                if writes {
                    let row = json!({"type":"queue-operation","operation":"enqueue",
                        "content":session.typed.last(),"sessionId":"parent",
                        "timestamp":chrono::Utc::now()});
                    let mut log = File::options().append(true).open(&transcript).unwrap();
                    writeln!(log, "{row}").unwrap();
                }
            }));
        }
        let first = 940_000_008_836_000 + 20 * n;
        let discord = MockDiscord::start_with(Arc::new(|_, path| {
            path.ends_with("/messages").then(|| (200, json!([])))
        }))
        .await;
        let _http = chat::state::test_rest::install(discord.http.clone());
        crate::config_live_reload::install(crate::config::Config::default());
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        if busy == Busy::Switched {
            switch_ai(&pool, channel, &provider, first, (&discord.http, "parent")).await;
        }
        let stored = StoredRuntime::at(root.path());
        let open = async |previous| {
            let mut shared = stored.restart(previous).await;
            let own = Arc::get_mut(&mut shared).unwrap();
            own.restart.current_generation = 1;
            own.owner_wake = |_, _| {};
            own.restart.reconcile_done.store(true, Ordering::Release);
            seed_session(&shared, target).await;
            let name = logical.strip_prefix(&format!("AgentDesk-{}-", provider.as_str()));
            let mut core = shared.core.lock().await;
            core.sessions.get_mut(&target).unwrap().channel_name = name.map(str::to_owned);
            drop(core);
            shared
        };
        let mut shared = open(case.shared.clone()).await;
        let turn = record_reply(&shared, &case, root.path(), &record, 4).await;
        if busy == Busy::Subagents {
            case.append_claude_row(if provider == Claude {
                json!({"type":"assistant","uuid":"child","sessionId":"parent",
                    "timestamp":chrono::Utc::now(),"message":{"id":"child","role":"assistant",
                    "stop_reason":"tool_use","content":[{"type":"tool_use","id":"child",
                    "name":"Agent","input":{"description":"private task","prompt":"look"}}]}})
            } else {
                json!({"timestamp":chrono::Utc::now(),"type":"response_item","payload":{
                    "type":"function_call","name":"spawn_agent","call_id":"child",
                    "arguments":"{}"}})
            });
        }
        let (waits, people) = wait_behind(&shared, channel, first, busy).await;
        if busy == Busy::Restarted {
            shared = open(shared).await;
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            hydrate(&shared.mailbox(target), persistence, target).await;
            assert!(!shared.mailbox(target).has_active_turn().await.unwrap());
        } else {
            b2b_active(&turn, &shared).await;
        }
        assert!(crate::db::agents::can_join_turn(&pool, channel, provider.as_str()).await);
        drive::wake(owner_drive_for_test(
            (shared.mailbox(target), Some(pool.clone())),
            (provider.clone(), channel),
            Arc::new(|front| panic!("{} started beside the running turn", front.1.text)),
            Some(shared.clone()),
        ));
        poll_within(
            async || {
                let typed = core.world().sessions[0].typed.concat();
                let left = queue(&shared.mailbox(target)).await;
                let places: Vec<_> = people
                    .iter()
                    .map(|id| {
                        let name = format!("person {id}");
                        let at = typed.find(&name)?;
                        (typed.rfind(&name) == Some(at)).then_some(at)
                    })
                    .collect();
                (left == waits
                    && places.iter().all(Option::is_some)
                    && places.is_sorted()
                    && waits.iter().all(|(_, text)| !typed.contains(text)))
                .then_some(())
                .ok_or_else(|| format!("waiting {left:?} typed {typed:?}"))
            },
            WAIT_CAP,
            "every person reaches the running screen once, in order",
        )
        .await
        .unwrap();
        drop(shared);
        pool.close().await;
        db.drop().await;
    }
}
