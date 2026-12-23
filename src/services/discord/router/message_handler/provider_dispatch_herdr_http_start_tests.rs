//! External HTTP admission over the existing bound Herdr execution and real O writer.
use super::*;
use crate::services::discord::health::HealthRegistry;
use crate::services::tui_o::writer::WriterAlarm;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

#[path = "provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs"]
mod thread_ingress;

pub(super) async fn app(fx: &Fixture, intake: &Intake) -> Router {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agents WHERE id='busy-entry')")
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    if !exists {
        crate::db::agents::insert_agent_channels_for_tests(
            &fx.pool,
            "busy-entry",
            Some(&CHANNEL.to_string()),
            None,
        )
        .await;
    }
    if !intake.listener_started.swap(true, Ordering::SeqCst) {
        use discord::queue_io::cancel_backstop_test_support as observed;
        let before = observed::listener_completed_reconciles(ChannelId::new(CHANNEL));
        discord::queue_io::spawn_turn_completion_idle_queue_listener(
            intake.shared.clone(),
            ProviderKind::Claude,
        );
        tokio::time::timeout(LIMIT, async {
            while observed::listener_completed_reconciles(ChannelId::new(CHANNEL)) <= before {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    intake.shared.settings.write().await.owner_user_id = Some(7);
    let registry = Arc::new(HealthRegistry::new());
    registry
        .register("claude".into(), intake.shared.clone())
        .await;
    let generation = discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let config = crate::config::Config::default();
    let broadcast = crate::eventbus::new_broadcast();
    crate::server::routes::api_router_with_pg(
        config,
        broadcast.clone(),
        crate::eventbus::spawn_batch_flusher(broadcast),
        Some(registry),
        Some(fx.pool.clone()),
    )
}

async fn call(app: &Router, endpoint: &str, origin: &str) -> (StatusCode, Value) {
    call_source(app, endpoint, origin, "imessage").await
}

pub(super) async fn call_source(
    app: &Router,
    endpoint: &str,
    origin: &str,
    source: &str,
) -> (StatusCode, Value) {
    call_target(app, endpoint, origin, source, None).await
}

async fn call_target(
    app: &Router,
    endpoint: &str,
    origin: &str,
    source: &str,
    channel: Option<u64>,
) -> (StatusCode, Value) {
    let mut body = match endpoint {
        "start" => json!({"prompt":INPUT,"source":source,"origin_id":origin}),
        "deliver" => json!({"text":INPUT,"source":source,"origin_id":origin,
            "author_discord_user_id":"7"}),
        _ => panic!("unknown endpoint"),
    };
    if let Some(channel) = channel {
        body["channel_id"] = json!(channel.to_string());
    }
    if origin.is_empty() {
        body.as_object_mut().unwrap().remove("origin_id");
    }
    let request = Request::builder()
        .method("POST")
        .uri(format!("/agents/busy-entry/turn/{endpoint}"))
        .header("content-type", "application/json")
        .extension(crate::server::routes::auth::loopback_peer())
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = discord::OWNER_ADOPTS_FOR_TEST
        .scope(true, app.clone().oneshot(request))
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

pub(super) fn finish_answer(path: &Path, session: &str, n: usize) {
    answer_with_body(path, session, &format!("HTTP session answered {n}"));
}

fn answer_with_body(path: &Path, session: &str, body: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    append(
        path,
        &[
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,
            "apiBlockIndex":0,"message":{"id":uuid(),"role":"assistant",
            "content":[{"type":"text","text":body}],"stop_reason":"end_turn"}}),
            json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
        ],
    );
}

fn answer_input(fx: &Fixture, intake: &Intake, started: &Started) -> Arc<Mutex<Vec<Value>>> {
    answer_on_enter(fx, intake, started, false)
}

pub(super) fn answer_on_enter(
    fx: &Fixture,
    intake: &Intake,
    started: &Started,
    hold_first: bool,
) -> Arc<Mutex<Vec<Value>>> {
    let (session, path) = (started.session.clone(), started.path.clone());
    let heads = Arc::new(Mutex::new(Vec::new()));
    let (seen, mailbox, runtime) = (
        heads.clone(),
        intake.mailbox.clone(),
        intake.runtime.handle().clone(),
    );
    let body = Mutex::new(String::new());
    fx.rig.on_send(move |params| {
        let snapshot = runtime
            .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
            .unwrap();
        seen.lock()
            .unwrap()
            .push(snapshot["head_injection"].clone());
        if let Some(text) = params["text"].as_str() {
            *body.lock().unwrap() = text
                .trim_start_matches("\u{1b}[200~")
                .trim_end_matches("\u{1b}[201~")
                .into();
        }
        if params["keys"] == json!(["enter"]) {
            let n = seen.lock().unwrap().len() / 2;
            let now = chrono::Utc::now().to_rfc3339();
            append(
                &path,
                &[
                    json!({"type":"user","uuid":uuid(),"sessionId":session,"timestamp":now,
                "message":{"role":"user","content":body.lock().unwrap().clone()}}),
                ],
            );
            if !hold_first || n != 1 {
                finish_answer(&path, &session, n);
            }
        }
    });
    heads
}

async fn completed(intake: &Intake, answers: usize) {
    completed_through(intake, answers, None).await;
}

async fn completed_through(intake: &Intake, answers: usize, source: Option<&Path>) {
    let mut debt = None;
    let outcome = tokio::time::timeout(LIMIT, async {
        loop {
            let posts = intake.posts.to(CHANNEL);
            if intake.mailbox.has_active_turn().await == Ok(false)
                && posts
                    .iter()
                    .filter(|text| text.contains("HTTP session answered"))
                    .count()
                    == answers
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        if let Some(path) = source {
            let end = std::fs::metadata(path).unwrap().len();
            let readiness = host::process_readiness();
            loop {
                debt = readiness.undelivered_after(CHANNEL, LIMIT).await;
                if debt.as_ref().is_some_and(|view| {
                    view.owed == 0
                        && view.notice_owed == 0
                        && view.prepared == 0
                        && view.unsealed == 0
                        && view.uncaptured == 0
                        && view.binding_pending == 0
                        && view.verified_work == 0
                        && view.posting == 0
                        && view
                            .captured
                            .iter()
                            .any(|(source, _, through)| source.as_path() == path && *through >= end)
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
    })
    .await;
    if let Err(error) = outcome {
        let state = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        let activity = discord::turn_presence::activity::activity_now(
            &intake.shared,
            &ProviderKind::Claude,
            ChannelId::new(CHANNEL),
        )
        .await;
        panic!(
            "{error}: active={:?}, O={:?}, bridge={:?}, state={state}, activity={activity:?}, debt={debt:?}, drives={:?}, {}",
            intake.mailbox.has_active_turn().await,
            intake.posts.to(CHANNEL),
            intake.mock.written_texts(),
            super::super::super::OwnerTurn::drive_results(CHANNEL),
            intake.writer_state()
        );
    }
    assert!(
        !intake
            .mock
            .written_texts()
            .iter()
            .any(|text| text.contains("HTTP session answered")),
        "the bridge does not publish O's body"
    );
    assert!(intake.posts.to(CHANNEL + 1).is_empty());
}

struct FallbackCount;
impl FallbackCount {
    fn new() -> Self {
        *COUNTED_FALLBACKS.lock().unwrap() = Some((CHANNEL, 0));
        Self
    }
    fn assert_none(&self) {
        assert_eq!(*COUNTED_FALLBACKS.lock().unwrap(), Some((CHANNEL, 0)));
    }
}
impl Drop for FallbackCount {
    fn drop(&mut self) {
        *COUNTED_FALLBACKS.lock().unwrap() = None;
    }
}

fn idle_endpoint(endpoint: &str) {
    let mut fx = Fixture::new(&format!("http-{endpoint}"), None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let registry_guard = fx.rig.registry_on_this_thread();
    let admission_guard = open_admission();
    let intake = Intake::new(&fx, &started);
    let heads = answer_input(&fx, &intake, &started);
    let fallback = FallbackCount::new();
    let original = intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        if endpoint == "start" {
            intake.writer_gate.uncertain_for_test();
            let provider = &ProviderKind::Claude;
            let channel = ChannelId::new(CHANNEL);
            let refusal = crate::services::turn_host::intake_refusal_before_turn(
                Some(&fx.pool),
                provider,
                CHANNEL,
                || {
                    discord::adk_session::build_adk_session_key(
                        &intake.shared,
                        channel,
                        provider,
                        None,
                    )
                },
            )
            .await;
            assert_eq!(
                refusal,
                Some(crate::services::turn_host::HerdrRefusal::OWriterNotReady)
            );
        }
        let first = call(&app, endpoint, "external-http-bound-origin").await;
        assert_eq!(first.0, StatusCode::OK, "{endpoint}: {}", first.1);
        if endpoint == "start" {
            assert_eq!(first.1["status"], "accepted");
            let repeated = call(&app, endpoint, "external-http-bound-origin").await;
            assert_eq!(repeated, first);
            assert_eq!(fx.rig.sends().len(), before);
            let receipts = intake
                .mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            assert_eq!(receipts["admission_receipts"].as_array().unwrap().len(), 1);
            assert_eq!(receipts["items"].as_array().unwrap().len(), 1);
            intake.writer_gate.acquired();
        }
        tokio::time::timeout(LIMIT, async {
            loop {
                let state = intake
                    .mailbox
                    .v2_request(|slot| slot.as_ref().unwrap().json())
                    .await
                    .unwrap();
                if fx.rig.sends().len() == before + 2
                    && state["items"] == json!([])
                    && state["head_injection"].is_null()
                    && state["retained_inputs"] == json!([])
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|error| {
            panic!(
                "{endpoint}: {error}; results={:?}",
                super::super::super::OwnerTurn::drive_results(CHANNEL)
            )
        });
        completed(&intake, 1).await;
        assert!(
            inflight::load_inflight_state_read_only_result(&ProviderKind::Claude, CHANNEL)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            intake
                .posts
                .to(CHANNEL)
                .iter()
                .filter(|text| text.contains("HTTP session answered 1"))
                .count(),
            1
        );
        {
            let heads = heads.lock().unwrap();
            assert_eq!(heads.len(), 2);
            assert_eq!(heads[0]["original"]["channel_id"], CHANNEL);
            let attempt = heads[0]["attempt"]["nonce"].as_str().unwrap();
            assert_eq!(
                crate::services::claude_tui::host_input::busy::observed(attempt),
                0,
                "Idle executes its own turn"
            );
        }
        let closed_writer = (endpoint == "deliver")
            .then(|| crate::services::herdr_launch::force_writer_accepts(Some(false)));
        let replay = call(&app, endpoint, "external-http-bound-origin").await;
        assert_eq!(replay, first, "replay precedes changed readiness");
        drop(closed_writer);
        let sends = fx.rig.sends();
        assert_eq!(sends.len(), before + 2, "{sends:?}");
        assert!(sends[before..].iter().all(|send| send["pane_id"] == PANE));
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
        let next = call(&app, endpoint, "external-http-next-origin").await;
        assert_eq!(next.0, StatusCode::OK, "{endpoint}: {}", next.1);
        completed_through(&intake, 2, Some(&started.path)).await;
        assert_eq!(fx.rig.sends().len(), before + 4);
        assert_eq!(heads.lock().unwrap().len(), 4);
        assert_eq!(
            intake
                .posts
                .to(CHANNEL)
                .iter()
                .filter(|text| text.contains("HTTP session answered 1"))
                .count(),
            1
        );
        assert_eq!(
            intake
                .posts
                .to(CHANNEL)
                .iter()
                .filter(|text| text.contains("HTTP session answered 2"))
                .count(),
            1
        );
        fallback.assert_none();
        first
    });
    // Connections opened by the first intake cannot outlive its I/O runtime.
    intake.runtime.block_on(fx.pool.close());
    let posts = Arc::clone(&intake.posts);
    drop(intake);
    let posted_before = posts.to(CHANNEL).len();
    fx.pool = fx
        .rt
        .block_on(fx.db.as_ref().unwrap().connect_and_migrate());
    let restarted = Intake::with_posts(&fx, &started, Arc::clone(&posts));
    restarted.runtime.block_on(async {
        let app = app(&fx, &restarted).await;
        let replay = call(&app, endpoint, "external-http-bound-origin").await;
        assert_eq!(
            replay, original,
            "a rebuilt runtime replays the persisted GUID"
        );
        assert_eq!(fx.rig.sends().len(), before + 4);
        completed_through(&restarted, 2, Some(&started.path)).await;
        assert_eq!(restarted.mailbox.has_active_turn().await, Ok(false));
        assert!(inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).is_none());
        fallback.assert_none();
    });
    let alarms = restarted.alarms.clone();
    drop(restarted);
    assert_eq!(
        posts.to(CHANNEL).len(),
        posted_before,
        "adopted output is not reposted"
    );
    assert!(
        !alarms
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(_, alarm)| matches!(alarm, WriterAlarm::LedgerViolation { .. })),
        "the restarted writer never violates the persisted ledger"
    );
    drop(admission_guard);
    drop(registry_guard);
}

#[test]
fn external_herdr_http_start_executes_once_pg() {
    idle_endpoint("start");
}

#[test]
fn external_http_start_after_restart_without_cached_session_name_pg() {
    let fx = Fixture::new("http-restart-unnamed", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    let mut config = serde_json::to_value(&*crate::config_live_reload::current().unwrap()).unwrap();
    config["agents"][0]["channels"]["claude"]["workspace"] = json!(fx.cwd.path());
    crate::config_live_reload::install(serde_json::from_value(config).unwrap());
    answer_input(&fx, &intake, &started);
    let fallback = FallbackCount::new();
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        for (n, rest_fails) in [(1, false), (2, true)] {
            if rest_fails {
                intake.mock.fail_channel(CHANNEL);
            }
            let channel = ChannelId::new(CHANNEL);
            intake.shared.core.lock().await.sessions.remove(&channel);
            let origin = format!("restart-unnamed-{n}");
            let (status, body) = call(&app, "start", &origin).await;
            assert_eq!(status, StatusCode::OK, "rest_fails={rest_fails}: {body}");
            completed(&intake, n).await;
            let sends = fx.rig.sends();
            assert_eq!(sends.len(), before + 2 * n);
            assert!(sends[before..].iter().all(|send| send["pane_id"] == PANE));
        }
        assert!(intake.mock.failed_channel_reads() > 0);
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
    });
}

#[test]
fn routine_long_prompt_accepts_once_and_replays_after_claim_closes_pg() {
    use crate::services::routines::{
        NewRoutine, RoutineScriptLoader, RoutineStore,
        discord_port::{
            RoutineBotHttpPort, RoutineInputClaim, RoutineTurnStartRequest, RoutineTurnStartStatus,
        },
        execute_claimed_script_run,
        execution_mode::{ExecutionDefinition, RoutineExecutionMode, RunnerSpec},
    };
    use discord::queue_io::input_owner::{origin::InputOrigin, routine::synthetic_original};

    let fx = Fixture::new("routine-port-start", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let before = fx.rig.sends().len();
    let _registry_guard = fx.rig.registry_on_this_thread();
    let _admission_guard = open_admission();
    let intake = Intake::new(&fx, &started);
    let heads = answer_input(&fx, &intake, &started);
    intake.runtime.block_on(async {
        let _app = app(&fx, &intake).await;
        intake.shared.settings.write().await.allowed_channel_ids.push(CHANNEL);
        let registry = HealthRegistry::new();
        registry.register("claude".into(), intake.shared.clone()).await;
        intake.writer_gate.uncertain_for_test();

        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("long-prompt.js");
        let prompt = format!("  시작{}끝  \n", "가".repeat(3192));
        assert_eq!(prompt.chars().count(), 3200);
        let literal = serde_json::to_string(&prompt).unwrap();
        std::fs::write(&script, format!(
            "agentdesk.routines.register({{name:'long',tick(){{return {{action:'agent',prompt:{literal}}};}}}});"
        )).unwrap();
        let loader = RoutineScriptLoader::new().unwrap();
        let script_ref = loader.load_script(temp.path(), &script).unwrap();
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(fx.pool.clone()), "UTC", 256 * 1024,
        );
        let definition = ExecutionDefinition {
            mode: RoutineExecutionMode::Channel,
            runner: RunnerSpec::quickjs(&script_ref),
        };
        let routine = store.attach_routine_with_execution(NewRoutine {
            agent_id: Some("busy-entry".into()),
            fallback_agent_id: None,
            max_retries: Some(0),
            script_ref: Some(script_ref),
            name: "long".into(),
            status: None,
            execution_strategy: "fresh".into(),
            schedule: None,
            next_due_at: None,
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: None,
            post_prompt: Some(false),
        }, Some(&definition), 3).await.unwrap();
        let claimed = store.claim_run_now(&routine.id).await.unwrap().unwrap();
        let run_id = claimed.run_id.clone();
        let origin = format!("routine:{}:run:{run_id}", routine.id);
        let outcome = discord::OWNER_ADOPTS_FOR_TEST.scope(true, execute_claimed_script_run(
            &store, &loader, Some(&registry), claimed, false, None,
        )).await.unwrap().unwrap();
        assert_eq!(outcome.status, "succeeded", "{:?}", outcome.error);
        let result = outcome.result_json.unwrap();
        assert_eq!(result["start_status"], "accepted");
        let metadata = json!({"human_input":{"origin_id":origin}});
        let (message, ticket) = InputOrigin::stable_identity(CHANNEL, Some("routine-runtime"), Some(&metadata)).unwrap();
        let expected_turn = format!("discord:{CHANNEL}:{message}");
        assert_eq!(result["turn_id"], expected_turn);
        let (original, _) = synthetic_original(&expected_turn, CHANNEL, &prompt, 1).unwrap();
        let saved = intake.mailbox.v2_admission_context(original, ticket).await.unwrap().unwrap();
        assert_eq!(saved["source"], "routine-runtime");
        assert_eq!(saved["metadata"], metadata);
        assert_eq!(saved["preserve_prompt_whitespace"], true);

        let admission = RoutineInputClaim::routine(store.clone(), run_id);
        assert!(admission.check().await.is_err());
        let target = registry.input_target("claude", CHANNEL, false).await.unwrap();
        let repeated = discord::OWNER_ADOPTS_FOR_TEST.scope(true, registry.start_agent_turn(
            &target,
            RoutineTurnStartRequest {
                admission, provider: "claude".into(), channel_id: CHANNEL, parent_channel_id: CHANNEL,
                prompt: prompt.clone(), origin_id: origin,
            },
        )).await.unwrap();
        assert_eq!(repeated.turn_id, expected_turn);
        assert_eq!(repeated.status, RoutineTurnStartStatus::Accepted);
        let state = intake.mailbox.v2_request(|slot| slot.as_ref().unwrap().json()).await.unwrap();
        assert_eq!(state["admission_receipts"].as_array().unwrap().len(), 1);
        assert_eq!(state["items"].as_array().unwrap().len(), 1);
        assert_eq!(fx.rig.sends().len(), before);

        intake.writer_gate.acquired();
        completed(&intake, 1).await;
        let sends = fx.rig.sends();
        assert_eq!(sends.len(), before + 2);
        let pasted = sends[before]["text"].as_str().unwrap();
        assert_eq!(pasted.matches(prompt.as_str()).count(), 1);
        assert_eq!(heads.lock().unwrap().len(), 2);
    });
}

#[test]
fn external_herdr_http_refusals_do_not_claim_the_guid_pg() {
    let fx = Fixture::new("http-refusals", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let registry_guard = fx.rig.registry_on_this_thread();
    let admission_guard = open_admission();
    let intake = Intake::new(&fx, &started);
    let saved = match fx.record() {
        HostedRecord::Known(record) => serde_json::to_value(record).unwrap(),
        other => panic!("{other:?}"),
    };
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        for (reason, expected) in [
            ("switch", "executor_not_wired"),
            ("writer", "o_writer_not_ready"),
            ("host", "hosted_row_unreadable"),
        ] {
            let switch = (reason == "switch").then(|| force_switch_for_test(Some(false)));
            let writer = (reason == "writer")
                .then(|| crate::services::herdr_launch::force_writer_accepts(Some(false)));
            if reason == "host" {
                sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE channel_id=$2")
                    .bind(json!({"schema":99}))
                    .bind(CHANNEL.to_string())
                    .execute(&fx.pool)
                    .await
                    .unwrap();
            }
            let endpoints = if reason == "writer" {
                &["deliver"][..]
            } else {
                &["start", "deliver"]
            };
            for &endpoint in endpoints {
                let response = call(&app, endpoint, &format!("refused-{reason}-{endpoint}")).await;
                assert_eq!(
                    response.0,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{reason}/{endpoint}: {}",
                    response.1
                );
                assert!(
                    response.1.to_string().contains(expected),
                    "{reason}/{endpoint}: {}",
                    response.1
                );
                assert_eq!(fx.rig.sends().len(), before);
                let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imsg_reply_obligations")
                    .fetch_one(&fx.pool)
                    .await
                    .unwrap();
                assert_eq!(rows, 0, "{reason}/{endpoint} claimed the origin");
                let state = intake
                    .mailbox
                    .v2_request(|slot| slot.as_ref().unwrap().json())
                    .await
                    .unwrap();
                assert_eq!(state["items"], json!([]));
                assert_eq!(
                    state["admission_receipts"].as_array().map_or(0, Vec::len),
                    0
                );
                assert!(state["head_injection"].is_null());
            }
            if reason == "host" {
                sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE channel_id=$2")
                    .bind(saved.clone())
                    .bind(CHANNEL.to_string())
                    .execute(&fx.pool)
                    .await
                    .unwrap();
            }
            drop(writer);
            drop(switch);
        }
    });
    drop(intake);
    drop(admission_guard);
    drop(registry_guard);
}

pub(super) fn native_busy(started: &Started) {
    append(
        &started.path,
        &[
            json!({"type":"user","uuid":uuid(),"sessionId":started.session,
            "message":{"role":"user","content":"already running"}}),
            json!({"type":"assistant","uuid":uuid(),"apiBlockIndex":0,"sessionId":started.session,
            "message":{"id":uuid(),"role":"assistant","content":[{"type":"text","text":"working"}]}}),
        ],
    );
    assert!(
        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&started.path).is_busy()
    );
}

#[test]
fn external_herdr_http_machine_start_joins_the_same_running_turn_pg() {
    let fx = Fixture::new("http-machine-busy", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    let fallback = FallbackCount::new();
    native_busy(&started);
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        let holder = intake.install_active_execution(&fx).await;
        let heads = answer_on_enter(&fx, &intake, &started, true);
        let attempts = super::super::super::OwnerTurn::drive_results(CHANNEL).len();
        let http = call_source(&app, "start", "", "api").await;
        assert_eq!(http.0, StatusCode::OK, "{}", http.1);
        assert_same_busy_holder(&fx, &intake, &heads, &holder, before, attempts).await;
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
    });
}

#[test]
fn external_herdr_busy_machine_input_cannot_answer_an_approval_or_survive_its_cancellation_pg() {
    let fx = Fixture::new("http-machine-approval", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _hold = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(CHANNEL);
    let intake = Intake::new(&fx, &started);
    native_busy(&started);
    let modal = "Do you want to proceed?\n❯ 1. Yes\nEnter to confirm";
    assert!(crate::services::claude_tui::busy_inject::modal(modal));
    fx.rig.answer(
        "pane.read",
        json!({"type":"pane_read","read":{
            "pane_id":PANE,"source":"recent_unwrapped","text":modal,"revision":2,"truncated":false
        }}),
    );
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        let holder = intake.install_active_execution(&fx).await;
        let attempts = super::super::super::OwnerTurn::drive_results(CHANNEL).len();
        let accepted = call_source(&app, "start", "", "api").await;
        assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
        let outcome = tokio::time::timeout(LIMIT, async {
            loop {
                let results = super::super::super::OwnerTurn::drive_results(CHANNEL);
                if let Some(result) = results
                    .iter()
                    .skip(attempts)
                    .find(|result| result.as_str() != "loop-settled")
                {
                    break result.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(outcome.starts_with("Err("), "{outcome}");
        assert_eq!(fx.rig.sends().len(), before);
        let queued = intake
            .mailbox
            .v2_request(|slot| {
                let front = slot
                    .as_ref()
                    .unwrap()
                    .front()
                    .ok_or("approval did not retain the original")?;
                Ok(front.1.message_id)
            })
            .await
            .unwrap();
        let cancelled = discord::queue_io::mailbox_cancel_queued_primary_message(
            &intake.shared,
            &ProviderKind::Claude,
            ChannelId::new(CHANNEL),
            MessageId::new(queued),
        )
        .await;
        assert!(cancelled.persistence_error.is_none() && cancelled.removed.is_some());
        let state = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(state["items"], json!([]));
        assert!(state["head_injection"].is_null());
        assert_eq!(fx.rig.sends().len(), before);
        assert!(Arc::ptr_eq(
            &holder,
            &intake.mailbox.cancel_token().await.unwrap().unwrap()
        ));
    });
}

#[test]
fn external_herdr_idle_machine_input_waits_for_an_approval_to_close_pg() {
    let fx = Fixture::new("http-machine-idle-approval", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _hold = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(CHANNEL);
    let intake = Intake::new(&fx, &started);
    let _heads = answer_input(&fx, &intake, &started);
    let show = |text: &str| {
        fx.rig.answer(
            "pane.read",
            json!({"type":"pane_read","read":{
                "pane_id":PANE,"source":"recent_unwrapped","text":text,"revision":2,"truncated":false
            }}),
        );
    };
    show("Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel");
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        let attempts = super::super::super::OwnerTurn::drive_results(CHANNEL).len();
        let accepted = call_source(&app, "start", "", "api").await;
        assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
        let outcome = tokio::time::timeout(LIMIT, async {
            loop {
                let results = super::super::super::OwnerTurn::drive_results(CHANNEL);
                if let Some(result) = results
                    .iter()
                    .skip(attempts)
                    .find(|result| result.as_str() != "loop-settled")
                {
                    break result.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            fx.rig.sends().len(),
            before,
            "an automatic input answered the approval: {outcome}"
        );
        assert!(outcome.starts_with("Err("), "{outcome}");
        show("✻ Baked for 2s");
        completed(&intake, 1).await;
        let sends = fx.rig.sends();
        assert_eq!(sends.len(), before + 2, "{sends:?}");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
    });
}

#[test]
fn external_herdr_wake_watch_with_origin_is_injected_during_a_running_turn_pg() {
    let fx = Fixture::new("http-receipt-busy", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    native_busy(&started);
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        let holder = intake.install_active_execution(&fx).await;
        let heads = answer_on_enter(&fx, &intake, &started, true);
        let attempts = super::super::super::OwnerTurn::drive_results(CHANNEL).len();
        let send = || call_source(&app, "start", "receipt-busy-origin", "wake-watch");
        let (accepted, replay) = tokio::join!(send(), send());
        assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
        assert_eq!(accepted.1["status"], "accepted");
        assert_eq!(accepted, replay);
        assert_same_busy_holder(&fx, &intake, &heads, &holder, before, attempts).await;
    });
}

async fn assert_same_busy_holder(
    fx: &Fixture,
    intake: &Intake,
    heads: &Mutex<Vec<Value>>,
    holder: &Arc<CancelToken>,
    before: usize,
    attempts: usize,
) {
    tokio::time::timeout(LIMIT, async {
        loop {
            let state = intake
                .mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            let results = super::super::super::OwnerTurn::drive_results(CHANNEL);
            let delivered = results
                .iter()
                .skip(attempts)
                .find(|result| result.as_str() != "loop-settled");
            if let Some(outcome) = delivered {
                assert_eq!(outcome, "Ok(())");
            }
            if delivered.is_some()
                && heads.lock().unwrap().len() >= 2
                && state["items"] == json!([])
                && state["head_injection"].is_null()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "busy delivery timed out: sends={}, results={:?}",
            fx.rig.sends().len() - before,
            super::super::super::OwnerTurn::drive_results(CHANNEL)
        )
    });
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), before + 2);
    assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
    assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
    let waiting = discord::queue_io::waiting_inputs::list_waiting_inputs(&intake.mailbox)
        .await
        .unwrap();
    assert!(waiting.is_empty());
    assert!(Arc::ptr_eq(
        holder,
        &intake.mailbox.cancel_token().await.unwrap().unwrap()
    ));
    let notices: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE source='retained_input_notice' AND target=$1",
    )
    .bind(format!("channel:{CHANNEL}"))
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(notices, 0);
}

#[derive(Default)]
pub(super) struct OutputGate {
    held: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct GatedPosts {
    base: Arc<Posts>,
    gate: Arc<OutputGate>,
}

impl crate::services::tui_o::writer::DiscordPort for GatedPosts {
    fn bot_id(&self) -> u64 {
        self.base.bot_id()
    }
    fn post(
        &self,
        channel: u64,
        content: String,
    ) -> impl std::future::Future<Output = crate::services::tui_o::writer::PostOutcome> + Send + 'static
    {
        let (base, gate) = (self.base.clone(), self.gate.clone());
        async move {
            while gate.held.load(Ordering::SeqCst) && content.contains("HTTP session answered") {
                let release = gate.release.notified();
                gate.entered.notify_one();
                if gate.held.load(Ordering::SeqCst) {
                    release.await;
                }
            }
            base.post(channel, content).await
        }
    }
    fn history_after(
        &self,
        channel: u64,
        after: u64,
    ) -> impl std::future::Future<
        Output = Result<Vec<crate::services::tui_o::writer::SeenMessage>, String>,
    > + Send {
        self.base.history_after(channel, after)
    }
    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl std::future::Future<
        Output = Result<Option<crate::services::tui_o::writer::SeenMessage>, String>,
    > + Send {
        self.base.message(channel, id)
    }
}

struct OutputHost {
    base: Arc<SourceHost>,
    port: Arc<GatedPosts>,
}

impl host::HostIo for OutputHost {
    type Port = GatedPosts;
    type Lease = <SourceHost as host::HostIo>::Lease;
    type Alarms = <SourceHost as host::HostIo>::Alarms;
    type Bindings = <SourceHost as host::HostIo>::Bindings;
    fn port(&self) -> impl std::future::Future<Output = Arc<GatedPosts>> + Send {
        std::future::ready(self.port.clone())
    }
    fn lease(&self) -> Self::Lease {
        self.base.lease()
    }
    fn alarms(&self) -> Self::Alarms {
        self.base.alarms()
    }
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Self::Bindings> {
        self.base.bindings(channel, provider)
    }
    fn native_inputs(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Option<crate::services::tui_o::writer::actor::native_input::NativePort> {
        self.base.native_inputs(channel, provider)
    }
    fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl std::future::Future<
        Output = Result<crate::services::tui_o::writer::activation::ActivationFacts, String>,
    > + Send {
        self.base.activation_facts(channel, provider)
    }
    fn intake_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl std::future::Future<Output = Result<host::FencedFacts, String>> + Send {
        self.base.intake_fence(channel, provider)
    }
    fn local_custody(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<crate::services::tui_o::writer::host::Custody, String> {
        self.base.local_custody(channel, provider)
    }
    fn intake_busy(&self, channel: u64) -> impl std::future::Future<Output = bool> + Send {
        self.base.intake_busy(channel)
    }
    fn relaying(&self, channel: u64) -> bool {
        self.base.relaying(channel)
    }
}

pub(super) fn start_writer(
    parts: HostParts<SourceHost>,
    output_gate: Arc<OutputGate>,
) -> Vec<ManagedWriterHandle> {
    let provider = match parts.io.shared.provider {
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => ShadowProvider::Claude,
    };
    let port = Arc::new(GatedPosts {
        base: parts.io.io.posts.clone(),
        gate: output_gate,
    });
    let parts = HostParts {
        io: Arc::new(OutputHost {
            base: parts.io,
            port,
        }),
        runtime_root: parts.runtime_root,
        gate: parts.gate,
        readiness: parts.readiness,
    };
    host::start_managed(
        provider,
        true,
        cutover::boot_ownership()
            .into_iter()
            .filter(|(channel, _, _)| *channel == CHANNEL)
            .collect(),
        || parts,
    )
}

#[test]
fn rowless_writer_refusal_retains_original_and_delivers_next_pg() {
    if !crate::services::discord::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::rowless_writer_refusal_retains_original_and_delivers_next_pg"
    )) {
        return;
    }
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::discord::router::message_handler::{
        provider_dispatch::start_failure, writer_turn::WriterTurn,
    };

    let fx = Fixture::new("writer-refusal", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    answer_input(&fx, &intake, &started);
    intake.runtime.block_on(async {
        let channel = ChannelId::new(CHANNEL);
        let shared = &intake.shared;
        let mailbox = &intake.mailbox;
        let front = intake.front().await;
        let claim = claim_turn(mailbox, MESSAGE, &front).await.unwrap().unwrap();
        let token = Arc::new(CancelToken::new());
        assert!(
            discord::queue_io::mailbox_try_start_turn_behind_queue(
                shared,
                channel,
                token.clone(),
                UserId::new(7),
                MessageId::new(MESSAGE),
                Some(front)
            )
            .await
        );
        discord::increment_global_active(shared, "intake_after_mailbox_slot");
        let next: PendingQueueItem = serde_json::from_value(json!({
            "author_id":8, "message_id":MESSAGE+1, "channel_id":CHANNEL,
            "source_message_ids":[MESSAGE+1], "queued_generation":1, "text":"second input"
        }))
        .unwrap();
        assert!(matches!(
            admit(mailbox, &next, AdmissionTicket::new()).await,
            OwnerAdmission::Accepted(_)
        ));
        let watch = inflight::row_removed::watch(&shared.provider, CHANNEL);
        start_failure::Failure::claimed(mailbox, &claim)
            .commit(
                start_failure::Kind::ExecutorNotWired,
                "executor not wired".into(),
                watch,
                Some(shared.clone()),
                channel,
                Some(token.clone()),
            )
            .await
            .unwrap();
        let mut state = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            CHANNEL,
            None,
            7,
            MESSAGE,
            0,
            INPUT.into(),
            None,
            None,
            None,
            None,
            0,
        );
        state.session_key =
            discord::adk_session::turn_session_key(shared, channel, &shared.provider).await;
        state.turn_nonce = token.turn_nonce().map(str::to_owned);
        let key = discord::admin_host_guard::tests::start_writer_session(shared, &state).await;
        let failed = WriterTurn::new(true, None).finish(
            shared.clone(),
            token,
            state,
            std::sync::mpsc::channel().1,
            tokio::spawn(async { false }),
            false,
        );
        assert!(failed.await.unwrap().is_err());
        discord::admin_host_guard::tests::assert_writer_idle(&fx.pool, &key).await;
        completed(&intake, 1).await;
        let snapshot = mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        let retained = snapshot["retained_inputs"].as_array().unwrap();
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0]["input"]["original"]["text"], INPUT);
        assert_eq!(snapshot["items"], json!([]));
        assert!(fx.rig.sends().iter().any(|s| {
            s["text"]
                .as_str()
                .is_some_and(|t| t.contains("second input"))
        }));
    });
}
