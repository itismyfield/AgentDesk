use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support as fixture;
use crate::domain::ids::{MessageId, UserId};
use std::sync::atomic::Ordering;

#[test]
fn m1_hold_release_window_preserves_input_until_settlement() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::discord_fixture::make_shared_data_for_tests();
            let channel = ChannelId::new(5_340_114);
            let transition = shared
                .session_transition_locks
                .lock(channel)
                .lock_owned()
                .await;
            crate::services::claude::hosted_turn::hold("execution-window").unwrap();
            test_queue::queue_original(&shared, channel).await;
            let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (probe_shared, probe_opened) = (shared.clone(), opened.clone());
            probe_settlement_window(Box::new(move || {
                Box::pin(async move {
                    assert!(
                        crate::services::claude::hosted_turn::input_holds()
                            .unwrap()
                            .is_empty(),
                        "the window opens only after the hold is gone"
                    );
                    assert_eq!(
                        test_queue::take_queued(&probe_shared, channel).await,
                        None,
                        "input arriving before settlement must not start"
                    );
                    assert_eq!(
                        test_queue::queued_texts(&probe_shared, channel).await,
                        vec![test_queue::ORIGINAL.to_string()]
                    );
                    probe_opened.store(true, Ordering::Relaxed);
                })
            }));
            assert_eq!(
                settle_and_release(
                    &shared,
                    &ProviderKind::Claude,
                    "execution-window",
                    None,
                    transition
                )
                .await
                .map(drop),
                Ok(())
            );
            assert!(opened.load(Ordering::Relaxed));
            assert!(
                shared
                    .session_transition_locks
                    .lock(channel)
                    .try_lock_owned()
                    .is_ok(),
                "settlement must return the transition permit to the input consumer"
            );
            assert_eq!(
                test_queue::take_queued(&shared, channel).await.as_deref(),
                Some(test_queue::ORIGINAL)
            );
            assert_eq!(test_queue::take_queued(&shared, channel).await, None);
        });
}

#[test]
fn m1_host_terminated_settles_exact_turn_and_publishes_queue_once() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::discord_fixture::make_shared_data_for_tests();
            let channel = ChannelId::new(5_340_113);
            let _screen = crate::config::session_hosts::screen_test_support::Screen::new([(
                channel.get(),
                "claude",
            )]);
            let token = test_turn::start(&shared, channel, 51, "turn-a").await;
            let captured = capture_turn(&shared, &ProviderKind::Claude, channel)
                .await
                .unwrap();
            crate::services::claude::hosted_turn::hold("execution-a").unwrap();
            let mut events =
                super::super::turn_completion_events::subscribe_turn_completion_events(&shared);
            test_queue::queue_original(&shared, channel).await;
            let transition = shared
                .session_transition_locks
                .lock(channel)
                .lock_owned()
                .await;
            let probe_shared = shared.clone();
            probe_settlement_window(Box::new(move || {
                Box::pin(async move {
                    assert!(
                        probe_shared
                            .session_transition_locks
                            .lock(channel)
                            .try_lock_owned()
                            .is_err(),
                        "transition stays owned until settlement"
                    );
                    assert_eq!(test_queue::take_queued(&probe_shared, channel).await, None);
                })
            }));
            assert_eq!(
                settle_and_release(
                    &shared,
                    &ProviderKind::Claude,
                    "execution-a",
                    captured,
                    transition
                )
                .await
                .map(drop),
                Ok(())
            );
            assert!(
                crate::services::claude::hosted_turn::input_holds()
                    .unwrap()
                    .is_empty()
            );
            let mut eligible = 0;
            while let Ok(event) = events.try_recv() {
                if event.queue_is_eligible() {
                    eligible += 1;
                }
            }
            assert_eq!(
                eligible, 1,
                "host settlement authorizes exactly one queue edge"
            );
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            assert!(
                shared
                    .mailbox(channel)
                    .snapshot()
                    .await
                    .cancel_token
                    .is_none()
            );
            assert!(!token.cancelled.load(Ordering::Relaxed));
            assert_eq!(
                test_queue::take_queued(&shared, channel).await.as_deref(),
                Some(test_queue::ORIGINAL),
                "the settled channel kicks its queue exactly once"
            );
            assert_eq!(test_queue::take_queued(&shared, channel).await, None);
        });
}

#[test]
fn m2_natural_a_then_b_late_settlement_preserves_b() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::discord_fixture::make_shared_data_for_tests();
            let channel = ChannelId::new(5_340_116);
            let _screen = crate::config::session_hosts::screen_test_support::Screen::new([(
                channel.get(),
                "claude",
            )]);
            let token_a = test_turn::start(&shared, channel, 51, "turn-a").await;
            let captured = capture_turn(&shared, &ProviderKind::Claude, channel)
                .await
                .unwrap();
            crate::services::claude::hosted_turn::hold("execution-a").unwrap();
            crate::services::claude::hosted_turn::hold("execution-b").unwrap();
            let transition = shared
                .session_transition_locks
                .lock(channel)
                .lock_owned()
                .await;
            let token_b = Arc::new(std::sync::Mutex::new(None));
            let (probe_shared, probe_a, probe_b) =
                (shared.clone(), token_a.clone(), token_b.clone());
            probe_settlement_window(Box::new(move || {
                Box::pin(async move {
                    test_turn::finish_naturally(&probe_shared, channel, 51, "turn-a", &probe_a)
                        .await;
                    let b = test_turn::start(&probe_shared, channel, 61, "turn-b").await;
                    *probe_b.lock().unwrap() = Some(b);
                })
            }));
            assert_eq!(
                settle_and_release(
                    &shared,
                    &ProviderKind::Claude,
                    "execution-a",
                    captured,
                    transition
                )
                .await
                .map(drop),
                Ok(())
            );
            let token_b = token_b
                .lock()
                .unwrap()
                .take()
                .expect("B started in the window");
            let active = test_turn::active(&shared, channel).await.expect("B active");
            assert!(Arc::ptr_eq(&active, &token_b));
            assert!(!token_b.cancelled.load(Ordering::Relaxed));
            assert_eq!(token_b.turn_nonce(), Some("turn-b"));
            let holds = crate::services::claude::hosted_turn::input_holds().unwrap();
            assert!(holds.iter().any(|(nonce, _)| nonce == "execution-b"));
            assert!(!holds.iter().any(|(nonce, _)| nonce == "execution-a"));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
        });
}

async fn start_rowless(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    id: u64,
    nonce: Option<&str>,
) -> Arc<CancelToken> {
    let token = Arc::new(match nonce {
        Some(nonce) => CancelToken::from_persisted_turn_nonce(Some(nonce.into())),
        None => CancelToken::new(),
    });
    assert!(
        super::super::mailbox_try_start_turn(
            shared,
            channel,
            token.clone(),
            UserId::new(7),
            MessageId::new(id),
        )
        .await
    );
    super::super::bot_runtime::increment_global_active(shared, "termination regression");
    token
}

fn reserve_agy(root: &std::path::Path, channel: ChannelId, id: u64, nonce: uuid::Uuid) {
    use crate::services::chat::agy_delivery::{LiveReplay, TurnLease};
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use std::num::NonZeroU64;

    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let lease = TurnLease {
        key: TurnKey {
            destination: NonZeroU64::new(channel.get()).unwrap(),
            id: NonZeroU64::new(id).unwrap(),
            nonce,
        },
        revision: NonZeroU64::MIN,
    };
    LiveReplay::reserve_for_test(root, &gate, epoch, lease, (uuid::Uuid::new_v4(), &[], None));
}

#[tokio::test]
async fn recorded_acp_turn_is_captured_from_its_own_delivery_record() {
    let root = crate::config::runtime_root().unwrap();
    let mut shared = super::super::discord_fixture::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
    shared.settings.write().await.provider = ProviderKind::Antigravity;
    for (channel, matches) in [(8_339_001, false), (8_339_002, true)] {
        let channel = ChannelId::new(channel);
        let token = start_rowless(&shared, channel, 51, None).await;
        let nonce = token.turn_nonce().unwrap();
        let recorded = if matches {
            nonce.parse().unwrap()
        } else {
            uuid::Uuid::new_v4()
        };
        reserve_agy(&root, channel, 51, recorded);
        let capture = capture_turn(&shared, &ProviderKind::Antigravity, channel).await;
        if matches {
            assert_eq!(capture.unwrap().unwrap().nonce(), Some(nonce));
        } else {
            assert!(capture.is_err());
        }
    }
}

#[tokio::test]
async fn rowless_host_termination_releases_only_the_captured_turn() {
    use super::super::finish::cleanup::{
        begin_reaction_cleanup_recording, take_reaction_cleanup_records,
    };
    use super::super::turn_completion_events::{
        TurnCompletionPhase, subscribe_turn_completion_events,
    };

    let root = crate::config::runtime_root().unwrap();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        for (message, real) in [(940_000_000_000_191_u64, true), (191, false)] {
            let mut shared = super::super::discord_fixture::make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
            shared.settings.write().await.provider = provider.clone();
            let channel = ChannelId::new(
                10_184_001
                    + message % 10
                    + match provider {
                        ProviderKind::Claude => 0,
                        ProviderKind::Codex => 100,
                        _ => 200,
                    }
                    + if real { 10 } else { 0 },
            );
            let _screen =
                crate::config::session_hosts::screen_test_support::Screen::both(channel.get());
            let first = start_rowless(&shared, channel, message, None).await;
            if provider == ProviderKind::Antigravity {
                reserve_agy(
                    &root,
                    channel,
                    message,
                    first.turn_nonce().unwrap().parse().unwrap(),
                );
            }
            let capture = || capture_turn(&shared, &provider, channel);
            let old = capture().await.unwrap().unwrap();
            assert_eq!(old.nonce(), first.turn_nonce());
            assert!(Arc::ptr_eq(&old.token, &first));
            let duplicate = capture().await.unwrap();
            let mut events = subscribe_turn_completion_events(&shared);
            let persistence = super::super::queue_persistence_context(&shared, &provider, channel);
            let next_id = message + 1;
            let item = crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                serde_json::from_value(serde_json::json!({
                    "author_id": 7, "message_id": next_id, "source_message_ids": [next_id],
                    "queued_generation": 1, "text": "next input",
                }))
                .unwrap(),
                std::time::SystemTime::now(),
                std::time::Instant::now(),
            );
            let mailbox = shared.mailbox(channel);
            crate::services::turn_orchestrator::test_support::admit_v2_fixture(
                &mailbox,
                channel,
                item,
                &persistence,
            )
            .await
            .unwrap();
            begin_reaction_cleanup_recording();
            assert_eq!(
                settle_captured(&shared, &provider, Some(old)).await,
                TerminationResult::Retired
            );
            assert!(!first.cancelled.load(Ordering::Relaxed));
            assert!(test_turn::active(&shared, channel).await.is_none());
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            let cleanup = take_reaction_cleanup_records();
            if real {
                assert_eq!(cleanup.len(), 1);
                assert_eq!(cleanup[0].message_id, message);
                assert_eq!(cleanup[0].channel_id, channel.get());
                assert_eq!(cleanup[0].source, "turn_finalizer_cleanup");
            } else {
                assert!(cleanup.is_empty());
            }
            let mut released = 0;
            let mut eligible = 0;
            while let Ok(event) = events.try_recv() {
                assert_eq!(event.channel_id, channel);
                assert_eq!(event.turn_id, Some(message));
                released += usize::from(event.phase == TurnCompletionPhase::MailboxReleased);
                eligible += usize::from(event.queue_is_eligible());
            }
            assert_eq!((released, eligible), (1, 1));
            let front = mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().expect("next input");
                    assert!(owner.grant_front(&front)?);
                    Ok(owner.claim_turn(front.1.message_id, &front).unwrap())
                })
                .await
                .unwrap();
            assert_eq!(front.1.message_id, next_id);
            assert_eq!(front.1.text, "next input");
            let next = Arc::new(CancelToken::new());
            assert!(
                super::super::queue::mailbox_try_start_turn_behind_queue(
                    &shared,
                    channel,
                    next.clone(),
                    UserId::new(7),
                    MessageId::new(next_id),
                    Some(front),
                )
                .await
            );
            super::super::bot_runtime::increment_global_active(&shared, "termination regression");
            begin_reaction_cleanup_recording();
            assert_eq!(
                settle_captured(&shared, &provider, duplicate).await,
                TerminationResult::Retired
            );
            assert!(take_reaction_cleanup_records().is_empty());
            assert!(events.try_recv().is_err());
            assert!(Arc::ptr_eq(
                &test_turn::active(&shared, channel).await.unwrap(),
                &next
            ));
            assert!(!next.cancelled.load(Ordering::Relaxed));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_settlement_waiting_on_one_channel_holds_no_other_channel() {
    use super::super::turn_completion_events::subscribe_turn_completion_events;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, recv_within};
    let shared = super::super::discord_fixture::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let (a, b) = (ChannelId::new(9_054_100), ChannelId::new(9_054_200));
    let _screen = crate::config::session_hosts::screen_test_support::Screen::new([
        (a.get(), "claude"),
        (b.get(), "claude"),
    ]);
    let a_token = start_rowless(&shared, a, 51, None).await;
    let b_token = start_rowless(&shared, b, 52, None).await;
    let captured_a = capture_turn(&shared, &provider, a).await.unwrap();
    let captured_b = capture_turn(&shared, &provider, b).await.unwrap();
    let duplicate = capture_turn(&shared, &provider, a).await.unwrap();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (entered, holding) = tokio::sync::oneshot::channel();
    let mailbox = shared.mailbox(a);
    let held = tokio::spawn(async move {
        mailbox
            .v2_request(move |_| {
                let _ = entered.send(());
                recv_within(&gate, WAIT_CAP);
                Ok(())
            })
            .await
    });
    await_within(holding, WAIT_CAP).await.unwrap();
    let mut events = subscribe_turn_completion_events(&shared);
    let mut first = Box::pin(settle_captured(&shared, &provider, captured_a));
    assert!(futures::poll!(first.as_mut()).is_pending());
    drop(first);

    assert_eq!(
        await_within(settle_captured(&shared, &provider, captured_b), WAIT_CAP).await,
        TerminationResult::Retired
    );
    assert!(!b_token.cancelled.load(Ordering::Relaxed));
    assert!(test_turn::active(&shared, b).await.is_none());
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);

    release.send(()).unwrap();
    held.await.unwrap().unwrap();
    let mut a_eligible = 0;
    let mut b_eligible = 0;
    for _ in 0..4 {
        let event = await_within(events.recv(), WAIT_CAP).await.unwrap();
        if event.queue_is_eligible() {
            a_eligible += usize::from(event.channel_id == a);
            b_eligible += usize::from(event.channel_id == b);
        }
    }
    assert_eq!((a_eligible, b_eligible), (1, 1));
    assert!(!a_token.cancelled.load(Ordering::Relaxed));
    assert!(test_turn::active(&shared, a).await.is_none());
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    assert_eq!(
        settle_captured(&shared, &provider, duplicate).await,
        TerminationResult::Retired
    );
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn idle_cleanup_requires_the_same_expired_rowless_turn() {
    let shared = super::super::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(10_184_002);
    let _screen =
        crate::config::session_hosts::screen_test_support::Screen::new([(channel.get(), "claude")]);
    let provider = ProviderKind::Claude;
    let mailbox = shared.mailbox(channel);
    let original = start_rowless(&shared, channel, 51, Some("expired")).await;
    let turn = capture_turn(&shared, &provider, channel)
        .await
        .unwrap()
        .unwrap();
    let expired =
        || idle_channel_expired(&shared, Some(&mailbox), channel, Some((&turn, 360)), None);
    assert!(!expired().await);
    mailbox
        .age_active_turn_for_test(std::time::Duration::from_secs(6 * 3600))
        .await;
    assert!(expired().await);
    test_turn::finish_naturally(&shared, channel, 51, "expired", &original).await;
    let replacement = start_rowless(&shared, channel, 51, Some("expired")).await;
    assert!(!expired().await);
    assert!(!same_turn(Some(&turn), Some(&mailbox)).await);
    let _ = settle_captured(&shared, &provider, Some(turn)).await;
    assert!(Arc::ptr_eq(
        &test_turn::active(&shared, channel).await.unwrap(),
        &replacement
    ));
}

#[tokio::test]
async fn settling_a_turn_of_a_purged_channel_leaves_no_mailbox_behind() {
    use crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome;
    let shared = super::super::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(10_184_003);
    let _screen =
        crate::config::session_hosts::screen_test_support::Screen::new([(channel.get(), "claude")]);
    let provider = ProviderKind::Claude;
    let token = start_rowless(&shared, channel, 51, Some("purged")).await;
    let turn = capture_turn(&shared, &provider, channel).await.unwrap();
    assert!(turn.is_some());
    test_turn::finish_naturally(&shared, channel, 51, "purged", &token).await;
    assert_eq!(
        shared.mailboxes.remove_idle_entry(channel).await,
        MailboxPurgeOutcome::Removed
    );
    let _ = settle_captured(&shared, &provider, turn).await;
    assert!(shared.mailbox_peek(channel).is_none());
}

async fn retire_after_a_concurrent_write(
    write: impl AsyncFnOnce(&PgPool, &HostedObservation, &HostedExecution),
) -> (Result<(), TerminationResult>, HostedRecord, HostedExecution) {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = fixture::owner("10184004");
    owner.logical_key = "AgentDesk-claude-retire-cas".into();
    let mut launched = fixture::record(&owner, "n1", HostedState::Bound);
    launched.state = HostedState::Pending;
    fixture::insert_session(&pool, &launched).await;
    let key: String = sqlx::query_scalar("SELECT session_key FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    let seen = load(&pool, &key).await.unwrap();
    write(&pool, &seen, &launched).await;
    let result = retire_confirmed(&pool, &seen, &launched).await;
    let stored = load(&pool, &key).await.unwrap().record;
    pool.close().await;
    db.drop().await;
    (result, stored, launched)
}

#[tokio::test]
async fn retire_lands_over_a_bind_of_the_same_execution_pg() {
    let (result, stored, launched) =
        retire_after_a_concurrent_write(async |pool, seen, launched| {
            let bound = hosted_execution::bind_pg(pool, seen, &launched.owner, "n1").await;
            assert_eq!(bound, Ok(HostedCasOutcome::Written));
        })
        .await;
    assert_eq!(result, Ok(()));
    let retired = HostedExecution {
        state: HostedState::Retired,
        ..launched
    };
    assert_eq!(stored, HostedRecord::Known(Box::new(retired)));
}

#[tokio::test]
async fn retire_leaves_the_row_to_the_execution_that_took_it_pg() {
    let (result, stored, launched) =
        retire_after_a_concurrent_write(async |pool, seen, launched| {
            let owner = &launched.owner;
            let retired = hosted_execution::retire_pg(pool, seen, owner, "n1").await;
            assert_eq!(retired, Ok(HostedCasOutcome::Written));
            let freed = load(pool, seen.session_key().unwrap()).await.unwrap();
            let next = fixture::pending(owner, "n2");
            let installed = hosted_execution::install_pending_pg(pool, &freed, next).await;
            assert_eq!(installed, Ok(HostedCasOutcome::Written));
        })
        .await;
    let stale = TerminationResult::Indeterminate("retire CAS stale".into());
    assert_eq!(result, Err(stale));
    let next = fixture::pending(&launched.owner, "n2");
    assert_eq!(stored, HostedRecord::Known(Box::new(next)));
}

#[path = "terminate_tests/external_adoption"]
mod external_adoption {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use sqlx::PgPool;

    use crate::db::dispatched_sessions::hosted_execution::external;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::external_sessions::{self, Place, binding};
    use crate::services::chat::ids::channel_info;
    use crate::services::tui_prompt_dedupe::binding_events;

    const NODE: &str = "test-node";
    const PARENT: u64 = 826_600;
    const THREAD: u64 = 826_601;
    const SID: &str = "82650000-0000-4000-8000-000000000061";

    fn thread(kind: u8, archived: bool) -> Value {
        json!({"id": THREAD.to_string(), "guild_id": "1", "parent_id": PARENT.to_string(),
        "type": kind, "name": "ops", "position": 0, "permission_overwrites": [],
        "thread_metadata": {"archived": archived, "auto_archive_duration": 10080,
            "archive_timestamp": "2026-12-23T00:00:00+00:00", "locked": false}})
    }

    struct Fixture {
        _rest: crate::services::chat::state::test_rest::Guard,
        _root: crate::config::TestRuntimeRootGuard,
        _hosts: crate::config::session_hosts::ForcedSessionHosts,
        db: TestPostgresDb,
        pool: PgPool,
        answer: Arc<Mutex<Value>>,
        place: Place,
        cwd: PathBuf,
    }

    impl Fixture {
        async fn new() -> Self {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let root = crate::config::runtime_root().unwrap();
            let events = root.join("binding-log");
            std::fs::create_dir_all(&events).unwrap();
            binding_events::set_test_root(Some(&events));
            let answer = Arc::new(Mutex::new(thread(11, false)));
            let served = answer.clone();
            let app = axum::Router::new().fallback(move || {
                let body = served.lock().unwrap().clone();
                let status = match body["code"].as_u64() {
                    Some(10003 | 10008) => axum::http::StatusCode::NOT_FOUND,
                    Some(50001) => axum::http::StatusCode::FORBIDDEN,
                    _ => axum::http::StatusCode::OK,
                };
                async move { (status, axum::Json(body)) }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let http = Arc::new(
                poise::serenity_prelude::HttpBuilder::new("test-token")
                    .proxy(proxy)
                    .ratelimiter_disabled(true)
                    .build(),
            );
            let parent = json!({"id": PARENT.to_string(), "guild_id": "1", "type": 0, "name": "ops",
            "position": 0, "permission_overwrites": []});
            let place = Place {
                shared: crate::services::chat::discord_fixture::make_shared_data_for_tests(),
                io: crate::services::chat::outbound::channel::turn_io(&http),
                parent: channel_info(&serde_json::from_value(parent).unwrap()),
                thread: ChannelId::new(THREAD),
                checked: None,
            };
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate_with_max_connections(4).await;
            Self {
                _rest: crate::services::chat::state::test_rest::install(http),
                _hosts: crate::config::session_hosts::force_for_test(Some(NODE), &[]),
                db,
                pool,
                answer,
                place,
                cwd: root,
                _root,
            }
        }

        async fn commit(&mut self) -> Result<(), external::AdoptRefusal> {
            self.register(&ProviderKind::Claude).await
        }

        async fn register(
            &mut self,
            provider: &ProviderKind,
        ) -> Result<(), external::AdoptRefusal> {
            let (key, owner) = external_sessions::destination(&self.place, provider).unwrap();
            let window = binding::Window::initial(&self.cwd.join("transcript.jsonl"))
                .await
                .unwrap();
            let mut tx = self.pool.begin().await.unwrap();
            external::register(
                &mut tx,
                &owner,
                &key,
                self.cwd.to_str().unwrap(),
                SID,
                self.place.usable(),
            )
            .await
            .unwrap()?;
            if *provider == ProviderKind::Antigravity {
                window.store(&mut *tx, THREAD).await.unwrap();
            }
            tx.commit().await.unwrap();
            Ok(())
        }

        async fn close(self) {
            self.pool.close().await;
            self.db.drop().await;
        }
    }

    #[tokio::test]
    async fn transferred_thread_controls_follow_the_running_turn_pg() {
        use crate::db::dispatched_session_canonical_identity::{
            CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
        };
        use crate::db::dispatched_sessions::{HookSessionUpsert, termination};
        use crate::services::chat::{global_stop, runtime_store::channel_prefs};
        use crate::services::cluster::intake_router_hook::owner_record::{
            OwnerIdentity, TransferOutcome, custody, transfer_owner_in_tx,
        };
        use crate::services::session_forwarding::load_cancel_turn_session;

        let mut fixture = Fixture::new().await;
        fixture.commit().await.unwrap();
        let pool = &fixture.pool;
        let (key, owner) =
            external_sessions::destination(&fixture.place, &ProviderKind::Claude).unwrap();
        channel_prefs::end_terminal_move(pool, THREAD, Some("tmux"))
            .await
            .unwrap();
        let channel = owner.channel_id.as_str();
        let token = owner.discord_token_hash.as_str();
        upsert_hook_session_with_identity_pg(
            pool,
            HookSessionUpsert {
                session_key: &key,
                instance_id: Some(NODE),
                provider: "claude",
                status: "turn_active",
                channel_id: Some(channel),
                turn_start_nonce: Some("running"),
                thread_channel_id: Some(channel),
                agent_id: None,
                session_info: None,
                model: None,
                tokens: None,
                cwd: None,
                claude_session_id: None,
                raw_provider_session_id: None,
                dispatched_origin: false,
            },
            Some(CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: token,
                channel_id: channel,
            }),
        )
        .await
        .unwrap();
        let id = OwnerIdentity::new("claude", channel);
        let mut tx = pool.begin().await.unwrap();
        custody::lock(&mut tx, &id).await.unwrap();
        assert!(matches!(
            transfer_owner_in_tx(&mut tx, &id, NODE, 1, "next")
                .await
                .unwrap(),
            TransferOutcome::Transferred { .. }
        ));
        tx.commit().await.unwrap();
        let cancel = load_cancel_turn_session(pool, channel)
            .await
            .unwrap()
            .unwrap();
        let (_, kill) = termination::load_force_kill_session_hosted_pg(pool, &key)
            .await
            .unwrap()
            .unwrap();
        let stops =
            |node| global_stop::running_session_channels(pool, "claude", token, Some(node), true);
        let old = stops(NODE).await.unwrap();
        let new = stops("next").await.unwrap();
        assert_eq!(
            (
                cancel.execution_node.as_deref(),
                kill.execution.execution_node.as_deref(),
                old,
                new
            ),
            (
                Some(NODE),
                Some(NODE),
                vec![channel.to_owned()],
                Vec::<String>::new()
            )
        );
        let locked = kill
            .execution
            .lock(pool, kill.hosted.as_ref())
            .await
            .unwrap();
        locked.disconnect(&kill.execution).await.unwrap();
        assert!(
            load_cancel_turn_session(pool, channel)
                .await
                .unwrap()
                .is_none()
        );
        fixture.close().await;
    }

    #[tokio::test]
    async fn previous_server_finds_a_new_attachment_before_the_first_hook_pg() {
        let mut fixture = Fixture::new().await;
        fixture.commit().await.unwrap();
        let thread: Option<String> = sqlx::query_scalar(
            "SELECT s.channel_id FROM sessions s JOIN external_threads e ON s.channel_id=e.thread_id
             WHERE s.identity_kind='discord_channel' AND s.provider=$1 AND s.claude_session_id=$2
             AND e.bind_state IN ('registered','managed') AND s.instance_id=$3",
        )
        .bind("claude")
        .bind(SID)
        .bind(NODE)
        .fetch_optional(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(thread, Some(THREAD.to_string()));
        fixture.close().await;
    }

    #[tokio::test]
    async fn a_thread_closed_before_the_claim_is_not_adopted_pg() {
        let mut fixture = Fixture::new().await;
        for (now, code) in [
            (thread(11, true), "thread_closed"),
            (thread(10, false), "not_a_thread"),
        ] {
            *fixture.answer.lock().unwrap() = now;
            assert_eq!(fixture.commit().await.unwrap_err().code(), code);
        }
        *fixture.answer.lock().unwrap() = thread(11, false);
        fixture.commit().await.unwrap();
        fixture.close().await;
    }

    #[tokio::test]
    async fn agy_unbind_waits_for_the_last_discord_answer_across_restart_pg() {
        use crate::services::tui_o::{cutover::test_override, ownership};
        if !test_override::isolated_binding_case(concat!(
            module_path!(),
            "::agy_unbind_waits_for_the_last_discord_answer_across_restart_pg"
        )) {
            return;
        }
        use crate::services::chat::agy_delivery::{
            Plan, TurnLease, finish_recorded,
            recovery_tests::{Delivery, Settled, Wire, contents},
        };
        use crate::services::chat::finish::test_support::native_turn::exit_notices;
        use crate::services::tui_o::{ownership::OwnershipGate, store::agy_delivery::TurnKey};
        use std::io::Write;
        use std::num::NonZeroU64;
        let provider = ProviderKind::Antigravity;
        let _boot = test_override::force_channels(&[]);
        ownership::gate(provider.as_str()).acquired();
        for (direct, deleted) in [(false, false), (true, false), (false, true)] {
            let mut f = Fixture::new().await;
            let mut log = std::fs::File::create(f.cwd.join("transcript_full.jsonl")).unwrap();
            let input = |i| json!({"step_index": i, "type":"USER_INPUT"});
            writeln!(log, "{}", input(1)).unwrap();
            f.register(&provider).await.unwrap();
            if direct {
                writeln!(log, "{}", input(2)).unwrap();
            }
            binding::switch_window(&f.pool, THREAD, false)
                .await
                .unwrap();
            writeln!(log, "{}", input(3)).unwrap();
            drop(log);
            let key = TurnKey {
                destination: NonZeroU64::new(THREAD).unwrap(),
                id: NonZeroU64::new(9).unwrap(),
                nonce: uuid::Uuid::new_v4(),
            };
            let lease = TurnLease {
                key,
                revision: NonZeroU64::MIN,
            };
            if deleted {
                external::request_release_on_delete(
                    &f.pool,
                    &THREAD.to_string(),
                    &provider,
                    &f.place.shared.token_hash,
                )
                .await
                .unwrap();
                *f.answer.lock().unwrap() = json!({"code":50001,"message":"Missing Access"});
            } else {
                binding::request(&f.pool, &THREAD.to_string())
                    .await
                    .unwrap()
                    .unwrap();
            }
            let plan =
                Plan::sealed_answer_for_test(&f.cwd, lease, uuid::Uuid::new_v4(), "last reply");
            let mut restarted =
                crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    Some(f.pool.clone()),
                );
            Arc::get_mut(&mut restarted).unwrap().provider = provider.clone();
            if deleted {
                let token = crate::services::provider::CancelToken::from_persisted_turn_nonce(
                    Some(key.nonce.to_string()),
                );
                restarted
                    .mailbox(f.place.thread)
                    .restore_active_turn(
                        Arc::new(token),
                        crate::domain::ids::UserId::new(7),
                        key.id.into(),
                    )
                    .await;
            }
            let settle = async || {
                external_sessions::settle_ended(&restarted, &f.pool, &provider, None).await
            };
            settle().await;
            assert!(exit_notices(&f.pool, THREAD).await.is_empty());
            if deleted {
                *f.answer.lock().unwrap() = json!({"code":10008,"message":"Unknown Message"});
                settle().await;
                assert!(crate::services::chat::agy_delivery::custody_open(THREAD));
                *f.answer.lock().unwrap() = json!({"code":10003,"message":"Unknown Channel"});
                settle().await;
                settle().await;
                assert_eq!(
                    external_sessions::list(&f.pool).await.unwrap()["bindings"][0]["bind_state"],
                    "released"
                );
                assert_eq!(exit_notices(&f.pool, THREAD).await.len(), 1);
                assert!(!crate::services::chat::agy_delivery::custody_open(THREAD));
                f.close().await;
                continue;
            }
            let gate = OwnershipGate::default();
            let wire = Wire::default();
            assert!(
                finish_recorded(
                    &f.cwd,
                    &gate,
                    gate.acquired(),
                    &plan,
                    &wire,
                    &Delivery,
                    &Settled
                )
                .await
                .unwrap()
            );
            settle().await;
            settle().await;
            assert_eq!(
                contents(&wire)
                    .iter()
                    .filter(|s| *s == "last reply")
                    .count(),
                1
            );
            let notices = exit_notices(&f.pool, THREAD).await;
            assert_eq!(notices.len(), 1);
            assert_eq!(
                notices[0].matches("창에서 직접").count(),
                usize::from(direct)
            );
            f.close().await;
        }
    }

    #[tokio::test]
    async fn unbind_during_answer_survives_restart_and_blocks_old_thread_pg() {
        use crate::domain::ids::{MessageId, UserId};
        use crate::services::chat::runtime_store::channel_prefs::{
            TerminalMove, begin_terminal_move, terminal_moves,
        };
        use crate::services::cluster::intake_router_hook::owner_record::{
            self, AcquireOutcome, OwnerIdentity,
        };
        let mut f = Fixture::new().await;
        let provider = ProviderKind::Claude;
        f.commit().await.unwrap();
        let shared = &f.place.shared;
        let mailbox = shared.mailbox(f.place.thread);
        assert!(
            mailbox
                .try_start_turn(
                    Arc::new(crate::services::provider::CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(8)
                )
                .await
        );
        let id = THREAD.to_string();
        let moved = TerminalMove {
            provider: String::new(),
            was_screen: false,
            host: "rex".into(),
            resume: None,
            mode: None,
        };
        begin_terminal_move(&f.pool, THREAD, &moved).await.unwrap();
        binding::request(&f.pool, &id).await.unwrap().unwrap();
        external_sessions::settle_ended(shared, &f.pool, &provider, None).await;
        let pending = external_sessions::list(&f.pool).await.unwrap();
        assert_eq!(pending["bindings"][0]["bind_state"], "registered");
        assert_eq!(pending["bindings"][0]["release_requested"], true);
        assert!(
            terminal_moves(&f.pool)
                .await
                .unwrap()
                .contains(&(THREAD, Ok(moved)))
        );
        mailbox
            .finish_turn(shared.queue_persistence_context(&provider))
            .await;
        let restarted = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let pool = f.pool.clone();
        let restarted_provider = provider.clone();
        tokio::spawn(async move {
            external_sessions::settle_ended(&restarted, &pool, &restarted_provider, None).await;
        })
        .await
        .unwrap();
        assert_eq!(
            external_sessions::list(&f.pool).await.unwrap()["bindings"][0]["bind_state"],
            "released"
        );
        assert!(
            terminal_moves(&f.pool)
                .await
                .unwrap()
                .iter()
                .all(|(id, _)| *id != THREAD)
        );
        assert!(
            external_sessions::wait::waiting(&f.pool, THREAD, &provider)
                .await
                .is_none()
        );
        let mut tx = f.pool.begin().await.unwrap();
        let thread = OwnerIdentity::new(provider.as_str(), &id);
        assert!(matches!(
            owner_record::acquire_owner_in_tx(&mut tx, &thread, NODE)
                .await
                .unwrap(),
            AcquireOutcome::Blocked { .. }
        ));
        tx.rollback().await.unwrap();
        f.close().await;
    }
}
