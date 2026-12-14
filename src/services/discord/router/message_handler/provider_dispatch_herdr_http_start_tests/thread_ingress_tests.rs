use super::*;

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
    persistent_thread(false);
}

#[test]
fn persistent_herdr_routine_refuses_conflicting_thread_rows_pg() {
    if discord::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::persistent_herdr_routine_refuses_conflicting_thread_rows_pg"
    )) {
        persistent_thread(true);
    }
}

async fn thread_notices(fx: &Fixture, intake: &Intake) -> Vec<String> {
    discord::queue_io::input_owner::notice::drain_synchronously_for_tests(
        &fx.pool,
        &intake.mailbox,
        "claude",
        CHANNEL,
    )
    .await
    .unwrap();
    sqlx::query_scalar(
        "SELECT content FROM message_outbox WHERE source='retained_input_notice' AND target=$1 ORDER BY id",
    )
    .bind(format!("channel:{CHANNEL}"))
    .fetch_all(&fx.pool).await.unwrap()
}

async fn direct_thread_inputs(fx: &Fixture, intake: &Intake, expected_key: &str, target: Value) {
    use crate::services::claude_tui::owner_input;
    use crate::services::turn_host::{TurnHost, for_turn};
    use discord::queue_io::input_owner::{effect, ingress, pump};
    use session_host::{HerdrMutation, HostMutation};

    let before = fx.rig.sends().len();
    let TurnHost::Herdr(plan) = for_turn(
        Some(&fx.pool),
        &ProviderKind::Claude,
        CHANNEL,
        Some(expected_key),
    )
    .await
    else {
        panic!("thread lost its bound Herdr pane");
    };
    fx.rig.on_send(|_| {});
    fx.rig.leave_sends_unanswered(true);
    for message in [MESSAGE, MESSAGE + 1] {
        let raw = discord::Intervention {
            author_id: UserId::new(7),
            author_is_bot: false,
            message_id: MessageId::new(message),
            queued_generation: 1,
            source_message_ids: vec![],
            source_message_queued_generations: vec![],
            source_text_segments: vec![],
            text: format!("direct thread input {message}"),
            mode: discord::InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: vec![],
        };
        let original =
            ingress::original(&ProviderKind::Claude, ChannelId::new(CHANNEL), None, &raw).unwrap();
        assert!(matches!(
            original.admit(&intake.mailbox).await,
            OwnerAdmission::Accepted(_)
        ));
        let prepared = effect::PreparedPayload {
            frame: raw.text,
            sources: vec![message.to_string()],
            attempt: json!({"nonce":uuid::Uuid::new_v4().simple().to_string(),"provider":"claude",
                "target":target, "source":{"kind":"pre_source","expected_session_id":null,
                    "expected_transcript":null,"binding_watermark":null}}),
        };
        let (pane, writer, bound) = claude_handoff::bound_herdr(&plan).unwrap();
        assert_eq!(bound, target);
        let submit: owner_input::CreatedSubmit = Box::new(move |frame| {
            if message == MESSAGE {
                owner_input::vetoed("InvalidInput");
                return Err(String::from("InvalidInput").into());
            }
            pane.pin(HerdrMutation::Input).unwrap();
            match pane.send_paste_for_test(&frame).unwrap() {
                HostMutation::Indeterminate(reason) => Err(reason.into()),
                other => panic!("expected a lost write acknowledgement, got {other:?}"),
            }
        });
        let result = pump::submit(
            &intake.mailbox,
            prepared,
            Arc::new(|| chrono::Utc::now().timestamp_millis() as u64),
            effect::created(submit, Some(writer)),
        )
        .await
        .unwrap();
        if message == MESSAGE {
            assert!(
                matches!(result, effect::Completion::NotSent(_)),
                "{result:?}"
            );
            assert_eq!(fx.rig.sends().len(), before);
        } else {
            assert!(
                matches!(result, effect::Completion::WriteUncertain(_)),
                "{result:?}"
            );
            intake
                .mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    owner.tick(
                        owner
                            .deadline_due()
                            .ok_or("missing confirmation deadline")?,
                    )
                })
                .await
                .unwrap();
        }
    }
    let state = intake
        .mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    let retained = state["retained_inputs"].as_array().unwrap();
    assert_eq!(retained.len(), 2);
    assert_eq!(retained[0]["input"]["original"]["message_id"], MESSAGE);
    assert_eq!(retained[0]["disposition"], "known_not_sent");
    assert_eq!(retained[1]["input"]["original"]["message_id"], MESSAGE + 1);
    assert_eq!(retained[1]["notice"]["kind"], "unconfirmed");
    let notices = thread_notices(fx, intake).await;
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[0].contains("같은 내용을 다시 보내 주세요"));
    assert!(notices[1].contains("전달 여부를 확인하지 못해"));
    assert!(notices[1].contains("중복 실행될 수 있습니다"));
    assert_eq!(thread_notices(fx, intake).await, notices);
    assert_eq!(fx.rig.sends().len(), before + 1);
}

fn persistent_thread(conflict: bool) {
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

        if conflict {
            for host in ["old-a", "old-b"] {
                sqlx::query("INSERT INTO sessions(session_key, provider, status, channel_id)
                    VALUES ($1, 'claude', 'idle', $2)")
                    .bind(format!("claude/{TOKEN}/{host}:{}", fx.logical()))
                    .bind(CHANNEL.to_string()).execute(&fx.pool).await.unwrap();
            }
        }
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
                timeout_secs: Some(if conflict { 1 } else { 60 }),
            }).await.unwrap();
            let run = store.claim_run_now(&routine.id).await.unwrap().unwrap();
            let drives = OwnerTurn::drive_results(CHANNEL).len();
            let launch = executor.start_agent_run(&store, run, prompt.clone(), None, None, None, None, false);
            let outcome = await_within(discord::OWNER_ADOPTS_FOR_TEST.scope(true, launch), LIMIT).await.unwrap();
            assert_eq!(outcome.status, "running", "{outcome:?}");
            let result = outcome.result_json.unwrap();
            assert_eq!(result["discord_thread_id"], CHANNEL.to_string());
            let turn_id = result["turn_id"].as_str().unwrap();
            if conflict {
                let context = &result["owner_input"]["context"];
                let key = discord::router::message_handler::headless_turn::owner_channel_start_key(
                    &intake.shared, channel, context,
                ).await;
                assert_eq!(key, Some((None, true)));
                poll_within(async || {
                    let history = store.list_runs(&routine.id, 1).await.unwrap().pop().unwrap();
                    let wait = &history.discord_log_sections["last_agent_wait"];
                    if wait["turn_id"] == turn_id && wait["reason"] == "readiness_unknown" {
                        Ok(())
                    } else {
                        Err(format!("no host wait for {turn_id}: {wait:?}"))
                    }
                }, LIMIT, "unproven thread key held before first key").await.unwrap();
                let deadline = context[ChannelMailboxHandle::ROUTINE_DELIVERY_DEADLINE].as_i64().unwrap();
                poll_within(async || {
                    (chrono::Utc::now().timestamp_millis() >= deadline).then_some(())
                        .ok_or_else(|| "routine delivery deadline not reached".into())
                }, LIMIT, "routine delivery deadline").await.unwrap();
                let closed = executor.poll_agent_runs(&store, 1, false).await.unwrap().pop().unwrap();
                assert_eq!(closed.run_id, outcome.run_id);
                assert_eq!(closed.status, "failed");
                assert_eq!(closed.result_json.unwrap()["status"], "channel_input_unavailable");
                let saved = store.list_runs(&routine.id, 1).await.unwrap().pop().unwrap();
                assert_eq!(saved.status, "failed");
                assert!(saved.finished_at.is_some());
                let state = intake.mailbox.v2_request(|slot| slot.as_ref().unwrap().json()).await.unwrap();
                assert_eq!(state["items"], json!([]));
                assert!(state["head_injection"].is_null());
                assert_eq!(state["retained_inputs"], json!([]));
                assert!(thread_notices(&fx, &intake).await.is_empty());
                assert!(!intake.mock.written_texts().iter().any(|text| text.contains("보내 주세요")));
                assert_eq!(fx.rig.sends().len(), before);
                assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
                fallback.assert_none();
                return;
            }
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
        let target = {
            let heads = heads.lock().unwrap();
            assert_eq!(heads.len(), 4);
            let target = heads[0]["attempt"]["target"].clone();
            assert_eq!(target["execution_nonce"], nonce);
            assert_eq!(target["owner"], fx.logical());
            assert!(heads.iter().all(|head| head["attempt"]["target"] == target));
            target
        };
        direct_thread_inputs(&fx, &intake, &expected_key, target).await;
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
    });
}

type ThreadHttp<'a> = (&'a Fixture, &'a Intake, &'a Started, &'a Launcher, usize);

fn with_thread_http(tag: &str, scenario: impl FnOnce(ThreadHttp<'_>)) {
    let fx = Fixture::new(tag, None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::new_thread(&fx, &started, THREAD_PARENT);
    hosting.install();
    scenario((&fx, &intake, &started, &launcher, before));
}

#[test]
fn external_thread_http_start_and_deliver_use_live_child_pg() {
    with_thread_http(
        "thread-http-live",
        |(fx, intake, started, launcher, before)| {
            let heads = answer_input(fx, intake, started);
            let fallback = FallbackCount::new();
            intake.runtime.block_on(async {
                let app = thread_app(fx, intake).await;
                let cases = [11, 12, 10]
                    .into_iter()
                    .flat_map(|kind| [(kind, "start"), (kind, "deliver")]);
                for (i, (kind, endpoint)) in cases.enumerate() {
                    intake.mock.add_thread_kind(CHANNEL, THREAD_PARENT, kind);
                    let origin = format!("external-thread-{kind}-{endpoint}");
                    let result =
                        call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
                    assert_eq!(result.0, StatusCode::OK, "{endpoint}: {}", result.1);
                    completed(intake, i + 1).await;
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
                        let replay =
                            call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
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
        },
    );
}

#[test]
fn external_thread_http_unavailable_has_no_effect_pg() {
    with_thread_http(
        "thread-http-unavailable",
        |(fx, intake, _, launcher, before)| {
            intake.runtime.block_on(async {
                let app = thread_app(fx, intake).await;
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
                    let cold =
                        call_target(&app, endpoint, &origin, "imessage", Some(COLD_THREAD)).await;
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
                    let boot =
                        call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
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
                    for (origin, target, expected) in [
                        ("remote-child", CHANNEL, StatusCode::SERVICE_UNAVAILABLE),
                        ("foreign-child", FOREIGN_THREAD, StatusCode::FORBIDDEN),
                        ("not-thread", FOREIGN_PARENT, StatusCode::FORBIDDEN),
                    ] {
                        let result =
                            call_target(&app, endpoint, origin, "imessage", Some(target)).await;
                        assert_eq!(result.0, expected, "{origin}/{endpoint}: {}", result.1);
                    }
                    intake.mock.fail_channel(CHANNEL);
                    let unread =
                        call_target(&app, endpoint, "unread-child", "imessage", Some(CHANNEL))
                            .await;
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
                let origins: i64 =
                    sqlx::query_scalar("SELECT COUNT(*) FROM imsg_reply_obligations")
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
        },
    );
}

#[test]
fn external_thread_http_revalidates_herdr_pane_before_first_key_pg() {
    with_thread_http(
        "thread-http-locator",
        |(fx, intake, _, launcher, before)| {
            let fallback = FallbackCount::new();
            let context = match fx.record() {
                HostedRecord::Known(record) => context_of(&record.execution_nonce),
                other => panic!("{other:?}"),
            };
            intake.runtime.block_on(async {
                let app = thread_app(fx, intake).await;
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
                wait_for_idle_turn_to_unwind(intake).await;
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
        },
    );
}
