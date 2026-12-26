use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support as fixture;
use serenity::model::id::{MessageId, UserId};
use std::sync::atomic::Ordering;

#[test]
fn close_ack_and_refusal_details_do_not_claim_a_gone_execution() {
    let cases = [
        (
            HerdrTerminateResult::Acknowledged,
            "indeterminate",
            "close acknowledged, run unfinished",
        ),
        (
            HerdrTerminateResult::NotSent("before write".into()),
            "not_sent",
            "before write",
        ),
        (
            HerdrTerminateResult::Indeterminate("lost reply".into()),
            "indeterminate",
            "lost reply",
        ),
        (
            HerdrTerminateResult::ConfirmationRequired,
            "confirmation_required",
            "herdr asks for a confirmation the service never gives",
        ),
    ];
    for (close, name, detail) in cases {
        assert_eq!(
            TerminationResult::Close(close).outcome(),
            (name, detail.to_string())
        );
    }
}

#[test]
fn m1_hold_release_window_preserves_input_until_settlement() {
    let _lock = crate::config::shared_test_env_lock();
    let _root = crate::config::TestRuntimeRootGuard::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::make_shared_data_for_tests();
            let channel = ChannelId::new(5_340_114);
            let transition = shared
                .session_transition_locks
                .lock(channel)
                .lock_owned()
                .await;
            crate::services::claude::herdr_turn::hold("execution-window").unwrap();
            test_queue::queue_original(&shared, channel).await;
            let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (probe_shared, probe_opened) = (shared.clone(), opened.clone());
            probe_settlement_window(Box::new(move || {
                Box::pin(async move {
                    assert!(
                        crate::services::claude::herdr_turn::input_holds()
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
    let _lock = crate::config::shared_test_env_lock();
    let _root = crate::config::TestRuntimeRootGuard::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::make_shared_data_for_tests();
            let channel = ChannelId::new(5_340_113);
            let token = test_turn::start(&shared, channel, 51, "turn-a").await;
            let captured = capture_turn(&shared, &ProviderKind::Claude, channel)
                .await
                .unwrap();
            crate::services::claude::herdr_turn::hold("execution-a").unwrap();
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
                crate::services::claude::herdr_turn::input_holds()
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
    let _lock = crate::config::shared_test_env_lock();
    let _root = crate::config::TestRuntimeRootGuard::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::make_shared_data_for_tests();
            let channel = ChannelId::new(5_340_116);
            let token_a = test_turn::start(&shared, channel, 51, "turn-a").await;
            let captured = capture_turn(&shared, &ProviderKind::Claude, channel)
                .await
                .unwrap();
            crate::services::claude::herdr_turn::hold("execution-a").unwrap();
            crate::services::claude::herdr_turn::hold("execution-b").unwrap();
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
            let holds = crate::services::claude::herdr_turn::input_holds().unwrap();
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
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::services::tui_o::writer::agy_delivery::{LiveReplay, TurnLease};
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
    let root = crate::config::TestRuntimeRootGuard::new();
    let mut shared = super::super::make_shared_data_for_tests();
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
        reserve_agy(root.path(), channel, 51, recorded);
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
    use super::super::turn_completion_events::{
        TurnCompletionPhase, subscribe_turn_completion_events,
    };
    use super::super::turn_finalizer::cleanup::{
        begin_reaction_cleanup_recording, take_reaction_cleanup_records,
    };

    let root = crate::config::TestRuntimeRootGuard::new();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        for (message, real) in [(940_000_000_000_191_u64, true), (191, false)] {
            let mut shared = super::super::make_shared_data_for_tests();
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
            let first = start_rowless(&shared, channel, message, None).await;
            if provider == ProviderKind::Antigravity {
                reserve_agy(
                    root.path(),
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
                super::super::queue_io::mailbox_try_start_turn_behind_queue(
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
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let (a, b) = (ChannelId::new(9_054_100), ChannelId::new(9_054_200));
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
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = super::super::make_shared_data_for_tests();
    let channel = ChannelId::new(10_184_002);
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
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = super::super::make_shared_data_for_tests();
    let channel = ChannelId::new(10_184_003);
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
    let _root = crate::config::TestRuntimeRootGuard::new();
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

mod external_adoption {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use sqlx::PgPool;

    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLocation, test_support,
    };
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::external_adopt::{Place, Refusal, commit};
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::herdr::contract::ServerWitness;
    use crate::services::session_host::herdr::external_probe::ExternalSession;
    use crate::services::tui_prompt_dedupe::binding_events;

    const NODE: &str = "test-node";
    const PARENT: u64 = 826_600;
    const THREAD: u64 = 826_601;
    const SID: &str = "82650000-0000-4000-8000-000000000061";
    const NONCE: &str = "82650000000000000000000000000061";

    fn thread(kind: u8, archived: bool) -> Value {
        json!({"id": THREAD.to_string(), "guild_id": "1", "parent_id": PARENT.to_string(),
        "type": kind, "name": "ops", "position": 0, "permission_overwrites": [],
        "thread_metadata": {"archived": archived, "auto_archive_duration": 10080,
            "archive_timestamp": "2026-12-23T00:00:00+00:00", "locked": false}})
    }

    struct Fixture {
        _root: crate::config::TestRuntimeRootGuard,
        _hosts: crate::config::session_hosts::ForcedSessionHosts,
        db: TestPostgresDb,
        pool: PgPool,
        answer: Arc<Mutex<Value>>,
        place: Place,
        session: ExternalSession,
        children: PathBuf,
    }

    impl Fixture {
        async fn new() -> Self {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let root = crate::config::runtime_root().unwrap();
            let events = root.join("binding-log");
            let transcript = root.join("projects/work").join(format!("{SID}.jsonl"));
            let children = transcript.with_extension("").join("subagents");
            for dir in [&events, &children] {
                std::fs::create_dir_all(dir).unwrap();
            }
            binding_events::set_test_root(Some(&events));
            std::fs::write(&transcript, "{}\n").unwrap();
            let answer = Arc::new(Mutex::new(thread(11, false)));
            let served = answer.clone();
            let app = axum::Router::new().fallback(move || {
                let body = served.lock().unwrap().clone();
                async move { axum::Json(body) }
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
                shared: crate::services::discord::make_shared_data_for_tests(),
                http,
                parent: serde_json::from_value(parent).unwrap(),
                thread: serde_json::from_value(thread(11, false)).unwrap(),
                created: false,
            };
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate_with_max_connections(4).await;
            Self {
                _hosts: crate::config::session_hosts::force_for_test(Some(NODE), &[]),
                db,
                pool,
                answer,
                place,
                session: ExternalSession {
                    provider: ProviderKind::Claude,
                    location: HostedLocation {
                        host: "herdr".into(),
                        execution_node: NODE.into(),
                        endpoint_config_key: "herdr.default".into(),
                        socket_addr: "/adk/herdr.sock".into(),
                        named_session: "agentdesk".into(),
                        pane_id: "w1-1".into(),
                    },
                    witness: ServerWitness {
                        socket: "/adk/herdr.sock".into(),
                        pid: 7,
                        start: crate::services::session_host::StartIdentity::LinuxTicks(1),
                    },
                    expected: test_support::expected(NONCE, 100),
                    provider_session_id: SID.into(),
                    transcript,
                    cwd: root,
                },
                children,
                _root,
            }
        }

        async fn commit(&self) -> Result<HostedExecution, Refusal> {
            commit(&self.pool, &self.place, &self.session, NONCE, None).await
        }

        async fn close(self) {
            self.pool.close().await;
            self.db.drop().await;
        }
    }

    #[tokio::test]
    async fn a_thread_closed_before_the_claim_is_not_adopted_pg() {
        let fixture = Fixture::new().await;
        for (now, code) in [
            (thread(11, true), "thread_closed"),
            (thread(10, false), "not_a_thread"),
        ] {
            *fixture.answer.lock().unwrap() = now;
            assert_eq!(fixture.commit().await.unwrap_err().code, code);
        }
        *fixture.answer.lock().unwrap() = thread(11, false);
        fixture.commit().await.unwrap();
        fixture.close().await;
    }

    #[tokio::test]
    async fn unreadable_children_keep_their_past_output_out_of_the_thread_pg() {
        let fixture = Fixture::new().await;
        let child = fixture.children.join("agent-past.jsonl");
        let row = json!({"type": "assistant", "sessionId": SID, "isSidechain": true});
        std::fs::write(&child, format!("{row}\n")).unwrap();
        let mode = |path: &PathBuf, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        for (path, readable) in [(&fixture.children, 0o755), (&child, 0o644)] {
            mode(path, 0o000);
            let refused = fixture.commit().await;
            mode(path, readable);
            assert_eq!(refused.unwrap_err().code, "children_unreadable");
        }
        let record = fixture.commit().await.unwrap();
        let pinned = &record.external().unwrap().children;
        assert_eq!(pinned.len(), 1);
        assert_eq!(
            pinned[0].delivery_start,
            std::fs::metadata(&child).unwrap().len()
        );
        fixture.close().await;
    }

    #[tokio::test]
    async fn unbind_during_answer_survives_restart_and_blocks_old_thread_pg() {
        use crate::db::dispatched_sessions::hosted_execution::external;
        use crate::services::cluster::intake_router_hook::owner_record::{
            self, AcquireOutcome, OwnerIdentity,
        };
        use crate::services::discord::external_adopt::{self, binding};
        use crate::services::discord::runtime_store::channel_prefs::{
            TerminalMove, begin_terminal_move, terminal_moves,
        };
        use poise::serenity_prelude::{MessageId, UserId};
        let f = Fixture::new().await;
        let provider = ProviderKind::Claude;
        let (_, key, owner) = external_adopt::destination(&f.place, &provider).unwrap();
        let mut tx = f.pool.begin().await.unwrap();
        external::register(
            &mut tx,
            &owner,
            &key,
            f.session.cwd.to_str().unwrap(),
            SID,
            async { Ok(()) },
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
        let shared = &f.place.shared;
        let mailbox = shared.mailbox(f.place.thread.id);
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
            host: "rex".into(),
            resume: None,
        };
        begin_terminal_move(&f.pool, THREAD, &moved).await.unwrap();
        binding::request(&f.pool, &id).await.unwrap().unwrap();
        external_adopt::settle_ended(shared, &f.pool, &provider).await;
        let pending = external_adopt::list(&f.pool).await.unwrap();
        assert_eq!(pending["bindings"][0]["bind_state"], "registered");
        assert_eq!(pending["bindings"][0]["release_requested"], true);
        assert!(
            terminal_moves(&f.pool)
                .await
                .unwrap()
                .contains(&(THREAD, moved))
        );
        mailbox
            .finish_turn(shared.queue_persistence_context(&provider))
            .await;
        let restarted = crate::services::discord::make_shared_data_for_tests();
        let pool = f.pool.clone();
        let restarted_provider = provider.clone();
        tokio::spawn(async move {
            external_adopt::settle_ended(&restarted, &pool, &restarted_provider).await;
        })
        .await
        .unwrap();
        assert_eq!(
            external_adopt::list(&f.pool).await.unwrap()["bindings"][0]["bind_state"],
            "released"
        );
        assert!(
            terminal_moves(&f.pool)
                .await
                .unwrap()
                .iter()
                .all(|(id, _)| *id != THREAD)
        );
        assert!(!binding::waiting(&f.pool, THREAD, &provider).await);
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
