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
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(5_340_113);
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some("turn-a".into())));
        shared.mailbox(channel).restore_active_turn(token.clone(), UserId::new(7), MessageId::new(51)).await;
        shared.restart.global_active.store(1, Ordering::Relaxed);
        let key = TurnKey::new(channel, 51, shared.restart.current_generation).with_episode_nonce(Some("turn-a"));
        shared.turn_finalizer.register_start_with_completion_admission(key, ProviderKind::Claude,
            super::super::inflight::RelayOwnerKind::Watcher,
            super::super::turn_finalizer::CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
            &shared);
        let mut row = super::super::inflight::InflightTurnState::new(ProviderKind::Claude,
            channel.get(), None, 7, 51, 52, "original prompt".into(), None, None, None, None, 0);
        row.turn_nonce = Some("turn-a".into());
        super::super::inflight::save_inflight_state(&row).unwrap();
        let captured = capture_turn(&shared, &ProviderKind::Claude, channel).await.unwrap();
        crate::services::claude::herdr_turn::hold("execution-a").unwrap();
        let mut events = super::super::turn_completion_events::subscribe_turn_completion_events(&shared);
        test_queue::queue_original(&shared, channel).await;
        let transition = shared.session_transition_locks.lock(channel).lock_owned().await;
        let probe_shared = shared.clone();
        probe_settlement_window(Box::new(move || Box::pin(async move {
            assert!(probe_shared.session_transition_locks.lock(channel).try_lock_owned().is_err(), "transition stays owned until settlement");
            assert_eq!(test_queue::take_queued(&probe_shared, channel).await, None);
        })));
        assert_eq!(settle_and_release(&shared, &ProviderKind::Claude, "execution-a", captured, transition).await.map(drop), Ok(()));
        assert!(crate::services::claude::herdr_turn::input_holds().unwrap().is_empty());
        let mut eligible = 0;
        while let Ok(event) = events.try_recv() { if event.queue_is_eligible() { eligible += 1; } }
        assert_eq!(eligible, 1, "host settlement authorizes exactly one queue edge despite missing output barriers");
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        assert!(shared.mailbox(channel).snapshot().await.cancel_token.is_none());
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert_eq!(test_queue::take_queued(&shared, channel).await.as_deref(), Some(test_queue::ORIGINAL), "the settled channel kicks its queue exactly once");
        assert_eq!(test_queue::take_queued(&shared, channel).await, None);
    });
}

// A natural terminal settled A and B took the channel before the late HostTerminated for A:
// that duplicate settles nothing of B and still reports the retire.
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
            assert_eq!(
                test_turn::inflight(channel),
                Some((61, Some("turn-b".into())))
            );
            let holds = crate::services::claude::herdr_turn::input_holds().unwrap();
            assert!(holds.iter().any(|(nonce, _)| nonce == "execution-b"));
            assert!(!holds.iter().any(|(nonce, _)| nonce == "execution-a"));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
        });
}

#[test]
fn recorded_acp_turn_is_captured_from_its_own_delivery_record() {
    let root = crate::config::TestRuntimeRootGuard::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = super::super::make_shared_data_for_tests();
            let channel = ChannelId::new(8_339_001);
            let nonce = "10000000-0000-4000-8000-000000000001";
            let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(nonce.into())));
            let mailbox = shared.mailbox(channel);
            let started = mailbox.try_start_turn(
                token,
                poise::serenity_prelude::UserId::new(7),
                poise::serenity_prelude::MessageId::new(51),
            );
            assert!(started.await);
            let dir = root.path().join("o_store/8339001/agy-delivery");
            std::fs::create_dir_all(&dir).unwrap();
            let reserve = |nonce: &str| {
                let record = serde_json::json!({
                    "version": 5, "key": {"destination": 8_339_001, "id": 51, "nonce": nonce},
                    "revision": 1, "fingerprint": vec![0_u8; 32], "last_seq": 0, "receipts": [],
                    "footer": null, "attempt": null, "ended": null,
                    "live": {"execution_nonce": nonce, "origin": null, "cards": []},
                });
                std::fs::write(dir.join("51.json"), record.to_string()).unwrap();
            };
            let capture = || capture_turn(&shared, &ProviderKind::Antigravity, channel);
            reserve("20000000-0000-4000-8000-000000000002");
            assert!(capture().await.is_err());
            reserve(nonce);
            let captured = capture().await.unwrap().unwrap();
            assert_eq!(captured.nonce(), Some(nonce));
        });
}

#[tokio::test]
async fn rowless_host_termination_releases_only_the_captured_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let shared = super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(10_184_001);
        let start = |nonce| {
            test_turn::start_without_inflight(&shared, provider.clone(), channel, 51, nonce)
        };
        let first = start("first").await;
        let capture = || capture_turn(&shared, &provider, channel);
        let old = capture().await.unwrap().unwrap();
        assert_eq!(old.nonce(), Some("first"));
        assert!(Arc::ptr_eq(&old.token, &first));
        assert!(old.dispatch_id.is_none());
        let duplicate = capture().await.unwrap();
        assert_eq!(
            settle_captured(&shared, &provider, Some(old)).await,
            TerminationResult::Retired
        );
        assert!(test_turn::active(&shared, channel).await.is_none());
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        let next = start("second").await;
        let _ = settle_captured(&shared, &provider, duplicate).await;
        assert!(Arc::ptr_eq(
            &test_turn::active(&shared, channel).await.unwrap(),
            &next
        ));
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
        assert!(
            super::super::inflight::load_inflight_state_read_only_result(&provider, channel.get())
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn idle_cleanup_requires_the_same_expired_rowless_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = super::super::make_shared_data_for_tests();
    let channel = ChannelId::new(10_184_002);
    let provider = ProviderKind::Claude;
    let mailbox = shared.mailbox(channel);
    test_turn::start_without_inflight(&shared, provider.clone(), channel, 51, "expired").await;
    let turn = capture_turn(&shared, &provider, channel)
        .await
        .unwrap()
        .unwrap();
    let expired = || {
        idle_channel_expired(
            &shared,
            Some(&mailbox),
            &provider,
            channel,
            Some((&turn, 360)),
            None,
        )
    };
    assert!(!expired().await);
    mailbox
        .age_active_turn_for_test(std::time::Duration::from_secs(6 * 3600))
        .await;
    assert!(expired().await);
    let replacement = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "expired".into(),
    )));
    mailbox
        .restore_active_turn(replacement.clone(), UserId::new(7), MessageId::new(51))
        .await;
    assert!(!expired().await);
    assert!(!same_turn(Some(&turn), Some(&mailbox)).await);
    let _ = settle_captured(&shared, &provider, Some(turn)).await;
    assert!(Arc::ptr_eq(
        &test_turn::active(&shared, channel).await.unwrap(),
        &replacement
    ));
}

#[tokio::test]
async fn another_inflight_nonce_does_not_authorize_a_close() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = super::super::make_shared_data_for_tests();
    let channel = ChannelId::new(10_184_003);
    test_turn::start(&shared, channel, 51, "old").await;
    let provider = ProviderKind::Claude;
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "current".into(),
    )));
    shared
        .mailbox(channel)
        .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(51))
        .await;
    assert!(capture_turn(&shared, &provider, channel).await.is_err());
    assert!(Arc::ptr_eq(
        &test_turn::active(&shared, channel).await.unwrap(),
        &token
    ));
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

    use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, test_support};
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::external_adopt::{Place, Refusal, commit};
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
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
        endpoint: HerdrLaunchEndpoint,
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
                endpoint: HerdrLaunchEndpoint {
                    execution_node: NODE.into(),
                    config_key: "herdr.default".into(),
                    socket_addr: "/adk/herdr.sock".into(),
                    herdr_session: "agentdesk".into(),
                },
                session: ExternalSession {
                    provider: ProviderKind::Claude,
                    pane_id: "w1-1".into(),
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
            commit(
                &self.pool,
                &self.place,
                &self.endpoint,
                &self.session,
                NONCE,
                None,
            )
            .await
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
}
