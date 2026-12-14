//! External HTTP admission over the existing bound Herdr execution and real O writer.
use super::*;
use crate::services::discord::health::HealthRegistry;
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
    let outcome = tokio::time::timeout(LIMIT, async {
        loop {
            let posts = intake.posts.to(CHANNEL);
            if intake.mailbox.has_active_turn().await == Ok(false)
                && inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).is_none()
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
        let history =
            crate::services::tui_input::human_frame::history::v2::Registry::runtime().unwrap();
        let native: Vec<_> = history
            .native_classification_registrations()
            .unwrap()
            .into_iter()
            .filter(|r| r.ticket.channel_id == CHANNEL)
            .map(|r| history.native_settlement(&r.namespace, &r.ticket))
            .collect();
        panic!(
            "{error}: row={:?}, O={:?}, bridge={:?}, state={state}, activity={activity:?}, native={native:?}, drives={:?}, {}",
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL),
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
        *COUNTED_DISPATCHES.lock().unwrap() = Some((CHANNEL, 0));
        Self
    }
    fn assert_none(&self) {
        assert_eq!(*COUNTED_DISPATCHES.lock().unwrap(), Some((CHANNEL, 0)));
    }
}
impl Drop for FallbackCount {
    fn drop(&mut self) {
        *COUNTED_DISPATCHES.lock().unwrap() = None;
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
        let first = call(&app, endpoint, "external-http-bound-origin").await;
        assert_eq!(first.0, StatusCode::OK, "{endpoint}: {}", first.1);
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
            !intake.mock.written_texts().is_empty(),
            "the delivery presentation actually reaches Discord's message boundary"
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
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        fallback.assert_none();
        let next = call(&app, endpoint, "external-http-next-origin").await;
        assert_eq!(next.0, StatusCode::OK, "{endpoint}: {}", next.1);
        completed(&intake, 2).await;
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
    drop(intake);
    fx.pool = fx
        .rt
        .block_on(fx.db.as_ref().unwrap().connect_and_migrate());
    let restarted = Intake::new(&fx, &started);
    restarted.runtime.block_on(async {
        let app = app(&fx, &restarted).await;
        let replay = call(&app, endpoint, "external-http-bound-origin").await;
        assert_eq!(
            replay, original,
            "a rebuilt runtime replays the persisted GUID"
        );
        assert_eq!(fx.rig.sends().len(), before + 4);
        assert!(
            restarted.posts.to(CHANNEL).is_empty(),
            "adopted output is not reposted"
        );
        assert_eq!(restarted.mailbox.has_active_turn().await, Ok(false));
        assert!(inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).is_none());
        fallback.assert_none();
    });
    drop(restarted);
    drop(admission_guard);
    drop(registry_guard);
}

#[test]
fn external_herdr_http_start_executes_once_pg() {
    idle_endpoint("start");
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
            for endpoint in ["start", "deliver"] {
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
fn external_herdr_http_machine_and_agent_handoff_join_the_same_running_turn_pg() {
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
        intake.install_holder(&fx, &started).await;
        let holder = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let heads = answer_on_enter(&fx, &intake, &started, true);
        let http = call_source(&app, "start", "machine-busy-origin", "api").await;
        assert_eq!(http.0, StatusCode::OK, "{}", http.1);
        assert_same_busy_holder(&fx, &intake, &heads, &holder, before).await;
        assert_eq!(
            call_source(&app, "start", "machine-busy-origin", "api").await,
            http
        );
        assert_eq!(fx.rig.sends().len(), before + 2);
        let heads = answer_on_enter(&fx, &intake, &started, true);
        let request = Request::builder()
            .method("POST")
            .uri("/agents/busy-entry/handoff")
            .header("content-type", "application/json")
            .extension(crate::server::routes::auth::loopback_peer())
            .body(Body::from(
                json!({"from_agent_id":"fixture-peer","prompt":"agent handoff has an independent original",
                "source":"agent_handoff","prefix":false,"channel_kind":"cc"})
                .to_string(),
            ))
            .unwrap();
        let response = discord::OWNER_ADOPTS_FOR_TEST
            .scope(true, app.oneshot(request))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_same_busy_holder(&fx, &intake, &heads, &holder, before + 2).await;
        assert!(heads.lock().unwrap()[0]["payload"]["frame"].as_str().unwrap()
            .contains("agent handoff has an independent original"));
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
        intake.install_holder(&fx, &started).await;
        let holder = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let attempts = super::super::super::OwnerTurn::drive_results(CHANNEL).len();
        let accepted = call_source(&app, "start", "machine-approval", "api").await;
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

async fn assert_same_busy_holder(
    fx: &Fixture,
    intake: &Intake,
    heads: &Mutex<Vec<Value>>,
    holder: &Arc<CancelToken>,
    before: usize,
) {
    let state = tokio::time::timeout(LIMIT, async {
        loop {
            let state = intake
                .mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            if heads.lock().unwrap().len() >= 2
                && state["items"] == json!([])
                && state["head_injection"].is_null()
            {
                break state;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fx.rig.sends().len(), before + 2);
    assert_eq!(state["retained_inputs"], json!([]));
    assert!(Arc::ptr_eq(
        holder,
        &intake.mailbox.cancel_token().await.unwrap().unwrap()
    ));
    let nonce = heads.lock().unwrap()[0]["attempt"]["nonce"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        crate::services::claude_tui::host_input::busy::observed(&nonce),
        1
    );
    let notices: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE source='retained_input_notice' AND target=$1",
    )
    .bind(format!("channel:{CHANNEL}"))
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(notices, 0);
}

#[test]
fn persistent_routine_joins_herdr_busy_before_its_deadline_pg() {
    use crate::services::discord::health::health_port::OwnerInputRuntimePort;
    use crate::services::discord::health::health_port::owner_input::{
        OwnerInput, owner_input_actor,
    };
    use crate::services::routines::{NewRoutine, RoutineStore};

    let fx = Fixture::new("routine-herdr-busy", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    native_busy(&started);
    intake.runtime.block_on(async {
        let router = app(&fx, &intake).await;
        let channel = ChannelId::new(CHANNEL);
        let registry = HealthRegistry::new();
        registry
            .register("claude".into(), intake.shared.clone())
            .await;
        let http = intake.shared.serenity_http_or_token_fallback().unwrap();
        registry.register_http("claude".into(), http).await;
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(fx.pool.clone()),
            "UTC",
            262144,
        );
        let routine = store
            .attach_routine(NewRoutine {
                agent_id: Some("busy-entry".into()),
                fallback_agent_id: None,
                max_retries: Some(0),
                script_ref: Some("settlement.js".into()),
                name: "Herdr routine".into(),
                status: None,
                execution_strategy: "persistent".into(),
                schedule: None,
                next_due_at: Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
                checkpoint: None,
                discord_thread_id: None,
                timeout_secs: Some(60),
            })
            .await
            .unwrap();
        let run = store.claim_due_runs(1).await.unwrap().pop().unwrap();
        assert_eq!(run.routine_id, routine.id);
        let turn = discord::router::reserve_headless_turn().turn_id(channel);
        let deadline = (chrono::Utc::now() + chrono::Duration::seconds(60)).timestamp_millis();
        let context = json!({
            "status":"input_pending", "origin":"routine","provider":"claude","turn_id":turn,
            "run_id":run.run_id,"routine_id":run.routine_id,"agent_id":"busy-entry",
            "execution_strategy":"persistent","execution_mode":"tmux","source":"routine",
            "metadata":{
                "agent_id":"busy-entry","routine_id":run.routine_id,"routine_run_id":run.run_id,
                "execution_strategy":"persistent","execution_mode":"tmux","turn_id":turn
            },
            "channel_id":CHANNEL.to_string(),"synthetic_label":null,"is_dm":false,
            "channel_name_hint":fx.logical().strip_prefix("AgentDesk-claude-"),
            (ChannelMailboxHandle::ROUTINE_DELIVERY_DEADLINE):deadline
        });
        let owned = owner_input_actor().owned_start(
            &intake.mailbox,
            "claude",
            false,
            (&turn, CHANNEL, INPUT),
        );
        let (original, namespace) = discord::OWNER_ADOPTS_FOR_TEST
            .scope(true, owned)
            .await
            .unwrap()
            .unwrap();
        let input = OwnerInput::new(&original, &namespace, "claude", context.clone());
        let mut intent = context;
        intent["owner_input"] = json!(input);
        assert!(
            store
                .record_agent_input_intent(&run.run_id, None, &turn, &intent)
                .await
                .unwrap()
        );
        assert!(
            owner_input_actor()
                .confirm_admission(&input, &intake.mailbox)
                .await
                .unwrap()
        );

        intake.install_holder(&fx, &started).await;
        let holder = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let heads = answer_on_enter(&fx, &intake, &started, true);
        registry.wake_owner("claude", CHANNEL).await;
        assert_same_busy_holder(&fx, &intake, &heads, &holder, before).await;
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        drop(router);
    });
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
    fn legacy(&self) -> Arc<dyn LegacyView> {
        self.base.legacy()
    }
    fn legacy_busy(&self, channel: u64) -> impl std::future::Future<Output = bool> + Send {
        self.base.legacy_busy(channel)
    }
    fn relaying(&self, channel: u64) -> bool {
        self.base.relaying(channel)
    }
}

pub(super) fn start_writer(
    parts: HostParts<SourceHost>,
    output_gate: Arc<OutputGate>,
) -> Vec<ManagedWriterHandle> {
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
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership()
            .into_iter()
            .filter(|(channel, _, _)| *channel == CHANNEL)
            .collect(),
        || parts,
    )
}
