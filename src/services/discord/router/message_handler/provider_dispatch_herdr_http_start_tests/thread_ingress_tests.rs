use super::*;
use discord::recovery_engine::herdr_row_end::{row_end_hook_tests, row_end_pass};
use std::io::Write;

const THREAD_PARENT: u64 = CHANNEL + 1;
const COLD_THREAD: u64 = CHANNEL + 2;
const FOREIGN_THREAD: u64 = CHANNEL + 3;
const FOREIGN_PARENT: u64 = CHANNEL + 4;

struct HostingFixture {
    previous: crate::config::Config,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl HostingFixture {
    fn new() -> Self {
        let lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        Self {
            previous,
            _lock: lock,
        }
    }

    fn install(&self) {
        let config = crate::config_live_reload::current().unwrap();
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        let select =
            crate::services::provider_hosting::resolve_provider_session_selection_with_channel;
        assert!(!select(&ProviderKind::Claude, true, None).requested_tui_hosting);
        assert!(select(&ProviderKind::Claude, true, Some(CHANNEL)).requested_tui_hosting);
    }
}

impl Drop for HostingFixture {
    fn drop(&mut self) {
        crate::services::provider_hosting::install_provider_hosting_config(&self.previous);
    }
}

async fn thread_app(fx: &Fixture, intake: &Intake) -> Router {
    intake.mock.allow_channel(THREAD_PARENT);
    intake.mock.add_thread(CHANNEL, THREAD_PARENT);
    intake.mock.add_thread(COLD_THREAD, THREAD_PARENT);
    intake.mock.add_thread(FOREIGN_THREAD, FOREIGN_PARENT);
    intake.mock.allow_channel(FOREIGN_PARENT);
    intake.shared.settings.write().await.allowed_channel_ids =
        [THREAD_PARENT].into_iter().collect();
    crate::db::agents::insert_agent_channels_for_tests(
        &fx.pool,
        "busy-entry",
        Some(THREAD_PARENT_NAME),
        None,
    )
    .await;
    app(fx, intake).await
}

pub(in crate::services::discord::router::message_handler) fn run_persistent_thread_routine() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, load_hosted_execution_pg,
    };
    use crate::services::discord::health::routine_ports::build_routine_agent_executor;
    use crate::services::discord::router::message_handler::provider_dispatch::OwnerTurn;
    use crate::services::routines::{NewRoutine, RoutineStore};
    use crate::test_support::wait::{await_within, poll_within};

    let fx = Fixture::new("persistent-thread", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::thread(&fx, &started, THREAD_PARENT, false);
    hosting.install();
    let heads = answer_input(&fx, &intake, &started);
    let fallback = FallbackCount::new();
    intake.runtime.block_on(async {
        crate::db::agents::insert_agent_channels_for_tests(
            &fx.pool, "busy-entry", Some(&THREAD_PARENT.to_string()), None,
        ).await;
        let _app = app(&fx, &intake).await;
        let registry = Arc::new(HealthRegistry::new());
        registry.register("claude".into(), intake.shared.clone()).await;
        registry.register_http("claude".into(), intake.shared.serenity_http_or_token_fallback().unwrap()).await;
        let pool = Arc::new(fx.pool.clone());
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(pool.clone(), "UTC", 262144);
        let executor = build_routine_agent_executor(pool, Some(registry), 60);
        let channel = ChannelId::new(CHANNEL);
        assert!(intake.shared.core.lock().await.sessions.get(&channel).and_then(|s| s.channel_name.as_ref()).is_none());
        let expected_key = session_key(&fx.owner);

        for n in 1..=2 {
            let prompt = format!("{INPUT}: persistent run {n}");
            let routine = store.attach_routine(NewRoutine {
                name: format!("Nightly thread report {n}"),
                script_ref: Some("settlement.js".into()),
                agent_id: Some("busy-entry".into()),
                fallback_agent_id: None,
                max_retries: Some(0),
                status: None,
                execution_strategy: "persistent".into(),
                schedule: None,
                next_due_at: None,
                checkpoint: None,
                discord_thread_id: Some(CHANNEL.to_string()),
                timeout_secs: Some(60),
            }).await.unwrap();
            let run = store.claim_run_now(&routine.id).await.unwrap().unwrap();
            let drives = OwnerTurn::drive_results(CHANNEL).len();
            let launch = executor.start_agent_run(&store, run, prompt.clone(), None, None, None, None, false);
            let outcome = await_within(discord::OWNER_ADOPTS_FOR_TEST.scope(true, launch), LIMIT).await.unwrap();
            assert_eq!(outcome.status, "running", "{outcome:?}");
            let result = outcome.result_json.unwrap();
            assert_eq!(result["discord_thread_id"], CHANNEL.to_string());
            let turn_id = result["turn_id"].as_str().unwrap();
            let driven = await_within(async {
                loop {
                    if let Some(result) = OwnerTurn::drive_results(CHANNEL).iter().skip(drives)
                        .find(|result| result.starts_with("Err(") || (result.as_str() == "Ok(())" && fx.rig.sends().len() >= before + 2 * n)) {
                        break result.clone();
                    }
                    tokio::task::yield_now().await;
                }
            }, LIMIT).await;
            let sends = fx.rig.sends();
            let state = intake.mailbox.v2_request(|slot| slot.as_ref().unwrap().json()).await.unwrap();
            let retained = state["retained_inputs"].as_array().unwrap().iter()
                .find(|item| item["input"]["original"]["text"] == prompt);
            let queued = state["items"].as_array().unwrap().iter().any(|item| item["text"] == prompt);
            let foreign_keys = sends[before..].iter().filter(|send| send["pane_id"] != PANE).count();
            let original_loss = usize::from(sends.len() < before + 2 * n && retained.is_none() && !queued);
            let reason = retained.map(|item| &item["reason"]);
            eprintln!("persistent thread turn={turn_id} drive={driven} foreign_keys={foreign_keys} original_loss={original_loss} retained_reason={reason:?} writes={}", sends.len() - before);
            assert_eq!(foreign_keys, 0);
            assert_eq!(original_loss, 0);
            assert_eq!(sends.len(), before + 2 * n, "drive={driven} retained_reason={reason:?}");
            assert!(sends[before + 2 * (n - 1)]["text"].as_str().unwrap().contains(&prompt));
            assert_eq!(sends[before + 2 * n - 1]["keys"], json!(["enter"]));
            completed(&intake, n).await;
            let (key, user, response): (String, String, String) = poll_within(async || {
                sqlx::query_as(
                    "SELECT session_key, user_message, assistant_message FROM session_transcripts
                     WHERE turn_id = $1 AND BTRIM(assistant_message) <> ''",
                ).bind(turn_id).fetch_optional(&fx.pool).await.unwrap().ok_or_else(|| "routine transcript pending".into())
            }, LIMIT, "routine transcript with its registered session key").await.unwrap();
            assert_eq!(key, expected_key);
            assert!(user.contains(&prompt));
            assert_eq!(response.trim(), format!("HTTP session answered {n}"));
            let observed = load_hosted_execution_pg(&fx.pool, HostedLookupKey::SessionKey(&expected_key)).await;
            assert!(matches!(observed, HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(record) if record.execution_nonce == nonce)));
        }
        assert_eq!(heads.lock().unwrap().len(), 4);
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
    });
}

#[test]
fn external_thread_http_start_and_deliver_use_live_child_pg() {
    let fx = Fixture::new("thread-http-live", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::new_thread(&fx, &started, THREAD_PARENT);
    hosting.install();
    let heads = answer_input(&fx, &intake, &started);
    let fallback = FallbackCount::new();
    intake.runtime.block_on(async {
        let app = thread_app(&fx, &intake).await;
        let cases = [
            (11, "start"),
            (11, "deliver"),
            (12, "start"),
            (12, "deliver"),
            (10, "start"),
            (10, "deliver"),
        ];
        for (i, (kind, endpoint)) in cases.into_iter().enumerate() {
            intake.mock.add_thread_kind(CHANNEL, THREAD_PARENT, kind);
            let origin = format!("external-thread-{kind}-{endpoint}");
            let result = call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
            assert_eq!(result.0, StatusCode::OK, "{endpoint}: {}", result.1);
            completed(&intake, i + 1).await;
            let sends = fx.rig.sends();
            assert_eq!(sends.len(), before + 2 * (i + 1));
            assert!(
                sends[before + 2 * i]["text"]
                    .as_str()
                    .unwrap()
                    .contains(INPUT)
            );
            assert_eq!(sends[before + 2 * i]["pane_id"], PANE);
            assert_eq!(sends[before + 2 * i + 1]["pane_id"], PANE);
            assert_eq!(sends[before + 2 * i + 1]["keys"], json!(["enter"]));
            assert_eq!(
                heads.lock().unwrap()[2 * i]["original"]["channel_id"],
                CHANNEL
            );
            if endpoint == "deliver" {
                assert_eq!(result.1["channel_id"], CHANNEL.to_string());
                intake
                    .shared
                    .restart
                    .reconcile_done
                    .store(false, Ordering::Release);
                let replay = call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
                assert_eq!(
                    replay, result,
                    "a replay does not reacquire child execution"
                );
                intake
                    .shared
                    .restart
                    .reconcile_done
                    .store(true, Ordering::Release);
            }
        }
        assert!(intake.posts.to(THREAD_PARENT).is_empty());
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
    });
}

#[test]
fn external_thread_http_unavailable_has_no_effect_pg() {
    let fx = Fixture::new("thread-http-unavailable", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::new_thread(&fx, &started, THREAD_PARENT);
    hosting.install();
    intake.runtime.block_on(async {
        let app = thread_app(&fx, &intake).await;
        let channels = || async {
            intake
                .shared
                .mailboxes
                .snapshot_all()
                .await
                .into_keys()
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before_channels = channels().await;
        for endpoint in ["start", "deliver"] {
            let origin = format!("cold-thread-{endpoint}");
            let cold = call_target(&app, endpoint, &origin, "imessage", Some(COLD_THREAD)).await;
            assert_eq!(
                cold.0,
                StatusCode::SERVICE_UNAVAILABLE,
                "{endpoint}: {}",
                cold.1
            );
        }
        intake
            .shared
            .restart
            .reconcile_done
            .store(false, Ordering::Release);
        for endpoint in ["start", "deliver"] {
            let origin = format!("boot-thread-{endpoint}");
            let boot = call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
            assert_eq!(
                boot.0,
                StatusCode::SERVICE_UNAVAILABLE,
                "boot/{endpoint}: {}",
                boot.1
            );
        }
        intake
            .shared
            .restart
            .reconcile_done
            .store(true, Ordering::Release);
        sqlx::query(
            "INSERT INTO intake_session_owners
            (provider, raw_channel_id, owner_instance_id, generation)
            VALUES ('claude', $1, 'another-node', 1)",
        )
        .bind(CHANNEL.to_string())
        .execute(&fx.pool)
        .await
        .unwrap();
        for endpoint in ["start", "deliver"] {
            let remote =
                call_target(&app, endpoint, "remote-child", "imessage", Some(CHANNEL)).await;
            assert_eq!(
                remote.0,
                StatusCode::SERVICE_UNAVAILABLE,
                "{endpoint}: {}",
                remote.1
            );
            let foreign = call_target(
                &app,
                endpoint,
                "foreign-child",
                "imessage",
                Some(FOREIGN_THREAD),
            )
            .await;
            assert_eq!(
                foreign.0,
                StatusCode::FORBIDDEN,
                "{endpoint}: {}",
                foreign.1
            );
            let not_thread = call_target(
                &app,
                endpoint,
                "not-thread",
                "imessage",
                Some(FOREIGN_PARENT),
            )
            .await;
            assert_eq!(
                not_thread.0,
                StatusCode::FORBIDDEN,
                "{endpoint}: {}",
                not_thread.1
            );
            intake.mock.fail_channel(CHANNEL);
            let unread =
                call_target(&app, endpoint, "unread-child", "imessage", Some(CHANNEL)).await;
            intake.mock.heal_channel(CHANNEL);
            assert_eq!(
                unread.0,
                StatusCode::SERVICE_UNAVAILABLE,
                "{endpoint}: {}",
                unread.1
            );
            assert_eq!(unread.1["status"], "thread_parent_unverified");
            assert_eq!(unread.1["retryable"], true);
        }
        let origins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imsg_reply_obligations")
            .fetch_one(&fx.pool)
            .await
            .unwrap();
        let unexpected_sessions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE channel_id = ANY($1)")
                .bind([THREAD_PARENT.to_string(), COLD_THREAD.to_string()])
                .fetch_one(&fx.pool)
                .await
                .unwrap();
        assert_eq!(unexpected_sessions, 0);
        assert_eq!(channels().await, before_channels);
        assert_eq!(origins, 0);
        assert_eq!(fx.rig.sends().len(), before);
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        assert!(intake.posts.to(CHANNEL).is_empty());
        assert!(intake.posts.to(THREAD_PARENT).is_empty());
        let state = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(state["items"], json!([]));
        assert!(state["head_injection"].is_null());
    });
}

#[test]
fn external_thread_http_revalidates_herdr_pane_before_first_key_pg() {
    let fx = Fixture::new("thread-http-locator", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::new_thread(&fx, &started, THREAD_PARENT);
    hosting.install();
    let fallback = FallbackCount::new();
    let context = match fx.record() {
        HostedRecord::Known(record) => context_of(&record.execution_nonce),
        other => panic!("{other:?}"),
    };
    intake.runtime.block_on(async {
        let app = thread_app(&fx, &intake).await;
        let (entered, release) = super::super::super::super::OwnerTurn::pause_late(CHANNEL);
        let reply = call_target(
            &app,
            "start",
            "late-thread-locator",
            "imessage",
            Some(CHANNEL),
        )
        .await;
        assert_eq!(reply.0, StatusCode::OK, "{}", reply.1);
        entered
            .recv_timeout(LIMIT)
            .expect("the actual owner reaches the pre-key observer");
        assert_eq!(fx.rig.sends().len(), before);
        fx.rig.run_provider(&context, true);
        release.send(()).unwrap();
        wait_for_idle_turn_to_unwind(&intake).await;
        assert_eq!(
            fx.rig.sends().len(),
            before,
            "the stale locator has no key effect"
        );
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        assert!(
            !intake
                .posts
                .to(CHANNEL)
                .iter()
                .any(|post| post.contains("HTTP session answered"))
        );
        assert!(intake.posts.to(THREAD_PARENT).is_empty());
        fallback.assert_none();
    });
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ResidualCase {
    Residual,
    Posted,
    Torn,
    Delayed,
    Replaced,
    Mixed,
}

impl ResidualCase {
    pub(super) async fn run(
        self,
        fx: &Fixture,
        intake: &Intake,
        started: &Started,
        app: &Router,
        gate: &OutputGate,
    ) {
        let actor = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let before = fx.rig.sends().len();
        let path = &started.path;
        let answer = |letter: &str| {
            json!({"type":"assistant","uuid":uuid(),"sessionId":started.session,
            "timestamp":chrono::Utc::now().to_rfc3339(),"apiBlockIndex":0,
            "message":{"id":uuid(),"role":"assistant","stop_reason":null,
            "content":[{"type":"text","text":format!("HTTP session answered {letter}")}]}})
        };
        let posts = || intake.posts.to(CHANNEL);
        let notices = || {
            intake
                .mock
                .delivered_texts()
                .iter()
                .filter(|text| text.contains("공급자 프로세스가 종료") || text.contains("재시작"))
                .count()
        };
        let root = crate::config::runtime_root().unwrap();
        let ends =
            || crate::services::tui_o::store::restart_end::read_durable(&root, CHANNEL).unwrap();
        let posted = matches!(self, Self::Posted | Self::Torn);
        let mut expected = Vec::new();
        if posted || self == Self::Residual {
            let count = if self == Self::Posted { 257 } else { 1 };
            let records: Vec<_> = (0..count)
                .map(|i| {
                    let label = format!("A{i}");
                    expected.push(format!("HTTP session answered {label}"));
                    answer(&label)
                })
                .collect();
            append(path, &records);
            let through = path.metadata().unwrap().len();
            let delivered = discord::recovery_engine::o_delivery_progress::o_delivered_through;
            let channel = ChannelId::new(CHANNEL);
            tokio::time::timeout(LIMIT, async {
                while delivered(channel, path, through).await.is_err() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(posts(), expected);
        }
        if self == Self::Delayed {
            gate.held.store(true, Ordering::SeqCst);
            append(path, &[answer("B")]);
            tokio::time::timeout(LIMIT, gate.entered.notified())
                .await
                .unwrap();
            let next = call_source(app, "start", "pending-behind-output", "api").await;
            assert_eq!(next.0, StatusCode::OK, "{}", next.1);
        } else if self == Self::Torn {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            let tail = answer("B").to_string();
            file.write_all(&tail.as_bytes()[..tail.len() - 1]).unwrap();
        } else if self != Self::Posted {
            if self == Self::Replaced {
                let old = path.with_extension("previous");
                std::fs::rename(path, &old).unwrap();
                std::fs::copy(old, path).unwrap();
            }
            if self == Self::Mixed {
                let other = json!({"type":"user","uuid":uuid(),"sessionId":started.session,
                    "timestamp":chrono::Utc::now().to_rfc3339(),"message":{"role":"user","content":"different prompt"}});
                append(path, &[other]);
            }
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            write!(file, "{}", answer("B")).unwrap();
        }
        let context = super::super::super::context_of("0123456789abcdef0123456789abcdef");
        fx.rig.show_panes(&[PANE]);
        fx.rig
            .foreground(&[session_host::herdr_socket_rig_tests::SHELL]);
        fx.rig.provider_seen(&context, false);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _hook = row_end_hook_tests::on_while("live_after_end", move || {
            let _ = tx.send(());
            Box::pin(async {})
        });
        let pass = || row_end_pass(&intake.shared, &ProviderKind::Claude);
        tokio::time::timeout(LIMIT, async {
            loop {
                pass().await;
                row_end_hook_tests::settled_tasks().await;
                if rx.try_recv().is_ok() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if matches!(self, Self::Replaced | Self::Mixed | Self::Delayed) {
            assert_eq!(notices(), 0);
            assert!(posts().is_empty());
            assert_eq!(fx.rig.sends().len(), before);
            assert!(!actor.is_completion_cleanup() && !actor.cancelled.load(Ordering::SeqCst));
            let held = intake.mailbox.cancel_token().await.unwrap().unwrap();
            assert!(Arc::ptr_eq(&held, &actor));
            if self != Self::Delayed {
                assert!(ends().is_empty());
                return;
            }
            gate.open();
        }
        tokio::time::timeout(LIMIT, async {
            while !actor.is_completion_cleanup() {
                pass().await;
                row_end_hook_tests::settled_tasks().await;
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        pass().await;
        row_end_hook_tests::settled_tasks().await;
        assert_eq!(notices(), usize::from(posted));
        if !posted {
            expected.push("HTTP session answered B".to_owned());
        }
        assert_eq!(posts(), expected);
        if self == Self::Posted {
            completed(intake, 257).await;
            assert!(intake.mailbox.cancel_token().await.unwrap().is_none());
        }
    }
}
