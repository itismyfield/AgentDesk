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
            "{error}: row={:?}, O={:?}, bridge={:?}, state={state}, activity={activity:?}, native={native:?}, debt={debt:?}, drives={:?}, {}",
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
        intake.install_holder(&fx, &started).await;
        let holder = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let heads = answer_on_enter(&fx, &intake, &started, true);
        let http = call_source(&app, "start", "", "api").await;
        assert_eq!(http.0, StatusCode::OK, "{}", http.1);
        assert_same_busy_holder(&fx, &intake, &heads, &holder, before).await;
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
fn external_herdr_http_start_owing_a_receipt_is_kept_unsent_behind_a_running_turn_pg() {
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
        intake.install_holder(&fx, &started).await;
        let attempts = super::super::super::OwnerTurn::drive_results(CHANNEL).len();
        let accepted = call_source(&app, "start", "receipt-busy-origin", "api").await;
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
        assert!(outcome.contains("start_target_unready"), "{outcome}");
        assert_eq!(fx.rig.sends().len(), before);
        let state = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(state["items"].as_array().unwrap().len(), 1, "{state}");
        assert_eq!(state["retained_inputs"], json!([]));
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

fn body_posted(root: &std::path::Path, key: &str) -> bool {
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
    use crate::services::tui_o::store::{delivery_evidence, ledger::PieceOutcome};
    let key = UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: key.into(),
        kind: UnitKind::Body,
    };
    delivery_evidence::local(
        root,
        CHANNEL,
        &[(key.clone(), 0)],
        tokio::time::Instant::now() + Duration::from_millis(500),
    )
    .and_then(|ledger| {
        ledger
            .latest_piece(&key, 0)
            .map(|(_, piece)| matches!(piece.outcome, Some(PieceOutcome::Posted(id)) if id != 0))
    })
    .unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExitTranscript {
    PendingTail,
    AllPosted,
    TruncatedWithoutOpener,
    SummaryWithoutOpener,
    AssistantAfterClosedTurn,
}

fn execution_gone(transcript: ExitTranscript) {
    use ExitTranscript::*;
    let residual = transcript == PendingTail;
    let no_opener = matches!(
        transcript,
        TruncatedWithoutOpener | SummaryWithoutOpener | AssistantAfterClosedTurn
    );
    let tag = match transcript {
        PendingTail => "residual",
        AllPosted => "all-posted",
        TruncatedWithoutOpener => "truncated",
        SummaryWithoutOpener => "summary",
        AssistantAfterClosedTurn => "assistant-only",
    };
    let fx = Fixture::new(&format!("http-execution-gone-{tag}"), None);
    let hooks = crate::services::claude_tui::hook_server::hook_receiver_router();
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let registry_guard = fx.rig.registry_on_this_thread();
    let admission_guard = open_admission();
    let hook_endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
        "http://127.0.0.1:1".into(),
    );
    assert_eq!(
        started.hook(
            &fx,
            "Stop",
            &json!({"session_id":started.session,"transcript_path":started.path})
        ),
        202
    );
    let prior_end = if no_opener {
        let previous = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        append(
            &started.path,
            &[
                json!({"type":"user","uuid":uuid(),"sessionId":started.session,"timestamp":previous,
                "message":{"role":"user","content":"the previous turn"}}),
                json!({"type":"system","subtype":"turn_duration","sessionId":started.session,
                "timestamp":previous,"durationMs":100}),
            ],
        );
        Some(std::fs::metadata(&started.path).unwrap().len())
    } else {
        None
    };
    let gate = Arc::new(OutputGate::default());
    inflight::install_turn_start_sink();
    let intake = Intake::with_launch(
        &fx,
        &started,
        ExpectedPin::Verified,
        gate.clone(),
        (true, None),
        Default::default(),
    );
    let _release = OutputGateRelease(gate.clone());
    let (path, session) = (started.path.clone(), started.session.clone());
    let pasted = Mutex::new(String::new());
    fx.rig.on_send(move |params| {
        if let Some(text) = params["text"].as_str().filter(|text| !text.is_empty()) {
            *pasted.lock().unwrap() = text
                .trim_start_matches("\u{1b}[200~")
                .trim_end_matches("\u{1b}[201~")
                .into();
        }
        if !no_opener
            && params["keys"] == json!(["enter"])
            && params["text"].as_str().is_none_or(str::is_empty)
        {
            append(
                &path,
                &[json!({"type":"user","uuid":uuid(),"sessionId":session,
                "timestamp":chrono::Utc::now().to_rfc3339(),
                "message":{"role":"user","content":pasted.lock().unwrap().clone()}})],
            );
        }
    });
    let fallback = FallbackCount::new();
    intake.runtime.block_on(async {
        let app = app(&fx, &intake).await;
        let response = call(&app, "start", "external-execution-gone-origin").await;
        assert_eq!(response.0, StatusCode::OK, "{}", response.1);
        let actor = tokio::time::timeout(LIMIT, async {
            loop {
                if let Some(actor) = intake.mailbox.cancel_token().await.unwrap()
                    && actor
                        .herdr_interrupt_state()
                        .is_some_and(|state| state.turn_start.get().is_some())
                    && fx.rig.sends().len() == before + 2
                {
                    break actor;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).unwrap();
        assert_eq!(
            row.runtime_kind,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui)
        );
        assert_eq!(row.tmux_session_name.as_deref(), Some(fx.logical()));
        assert!(
            !discord::is_synthetic_headless_message_id_raw(row.current_msg_id),
            "the response anchor is absent or a real Discord message"
        );
        let root = crate::config::runtime_root().unwrap();
        let make_body = |id: &str, text: &str| {
            json!({
                "type":"assistant","uuid":uuid(),"sessionId":started.session,
                "timestamp":chrono::Utc::now().to_rfc3339(), "apiBlockIndex":0,
                "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}],
                    "stop_reason":"tool_use"}
            })
        };
        if let Some(prior_end) = prior_end {
            assert!(prior_end > 0);
            assert_eq!(
                row.herdr_turn_start.as_ref().unwrap().start.offset,
                prior_end
            );
            assert_eq!(std::fs::metadata(&started.path).unwrap().len(), prior_end);
        }
        match transcript {
            AllPosted => {
                append(
                    &started.path,
                    &[make_body("live-A", "HTTP session answered A")],
                );
                tokio::time::timeout(LIMIT, async {
                    while !body_posted(&root, "live-A:0") {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("A has an O receipt before the provider exits");
            }
            TruncatedWithoutOpener | SummaryWithoutOpener => {
                let tail = if transcript == TruncatedWithoutOpener {
                    r#"{"type":"user","uuid":"truncated"#.to_owned()
                } else {
                    json!({"type":"summary","summary":"not an assistant response"}).to_string()
                };
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&started.path)
                    .unwrap();
                std::io::Write::write_all(&mut file, tail.as_bytes()).unwrap();
            }
            AssistantAfterClosedTurn => {
                gate.held.store(true, Ordering::SeqCst);
                append(
                    &started.path,
                    &[make_body("live-A", "HTTP session answered A")],
                );
            }
            PendingTail => {}
        }
        if residual {
            append(
                &started.path,
                &[make_body("live-A", "HTTP session answered A")],
            );
            tokio::time::timeout(LIMIT, async {
                while !body_posted(&root, "live-A:0") {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("A is already Posted in O");
            gate.held.store(true, Ordering::SeqCst);
            append(
                &started.path,
                &[make_body("live-B", "HTTP session answered B")],
            );
            tokio::time::timeout(LIMIT, gate.entered.notified())
                .await
                .expect("B is prepared but its real POST is blocked");
            assert!(!body_posted(&root, "live-B:0"));
            let tail = make_body("live-C", "HTTP session answered C");
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&started.path)
                .unwrap();
            std::io::Write::write_all(&mut file, tail.to_string().as_bytes()).unwrap();
        }
        let notice =
            "⚠️ 공급자 프로세스가 종료되어 진행 중이던 응답을 이어붙이지 못했습니다.".to_owned();
        let context = super::super::context_of(&nonce);
        fx.rig.show_panes(&[PANE]);
        fx.rig
            .foreground(&[crate::services::session_host::herdr_socket_rig_tests::SHELL]);
        fx.rig.provider_seen(&context, false);
        if !residual {
            use discord::recovery_engine::herdr_row_end::{row_end_hook_tests, row_end_pass};
            let pass = || row_end_pass(&intake.shared, &ProviderKind::Claude);
            if transcript == AssistantAfterClosedTurn {
                tokio::time::timeout(LIMIT, async {
                    while crate::services::tui_o::store::restart_end::read_durable(&root, CHANNEL)
                        .unwrap()
                        .is_empty()
                    {
                        pass().await;
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("assistant-only replay publishes the authenticated end before delivery");
                assert!(!body_posted(&root, "live-A:0"));
                assert!(intake.mailbox.has_active_turn().await.unwrap());
                gate.open();
            }
            tokio::time::timeout(LIMIT, async {
                while intake.mailbox.has_active_turn().await.unwrap() {
                    pass().await;
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the ended source must not hold the mailbox");
            let answers = usize::from(matches!(transcript, AllPosted | AssistantAfterClosedTurn));
            completed(&intake, answers).await;
            pass().await;
            row_end_hook_tests::settled_tasks().await;
            assert!(actor.is_completion_cleanup());
            let notices = intake.mock.delivered_texts();
            assert_eq!(
                notices.iter().filter(|text| *text == &notice).count(),
                usize::from(transcript != AssistantAfterClosedTurn)
            );
            assert!(
                !notices.iter().any(
                    |text| text.contains("재시작") || text.contains("[Interrupted by restart]")
                )
            );
            assert_eq!(
                intake
                    .posts
                    .to(CHANNEL)
                    .iter()
                    .filter(|text| text.contains("HTTP session answered A"))
                    .count(),
                answers
            );
            fallback.assert_none();
            return;
        }
        use crate::services::tui_o::store::restart_end;
        use discord::recovery_engine::herdr_row_end::{row_end_hook_tests, row_end_pass};
        let (finished, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let _finished = row_end_hook_tests::on_pass_finished(CHANNEL, finished);
        let provider = ProviderKind::Claude;
        let pass = || row_end_pass(&intake.shared, &provider);
        tokio::time::timeout(LIMIT, async {
            loop {
                pass().await;
                passes.recv().await.unwrap();
                if !restart_end::read_durable(&root, CHANNEL)
                    .unwrap()
                    .is_empty()
                {
                    break;
                }
                assert!(intake.mailbox.has_active_turn().await.unwrap());
            }
        })
        .await
        .expect("an authenticated physical end wakes O while B is held");
        assert!(!body_posted(&root, "live-B:0"));
        assert!(
            intake
                .mailbox
                .cancel_token()
                .await
                .unwrap()
                .is_some_and(|token| Arc::ptr_eq(&token, &actor))
        );
        assert!(!actor.is_completion_cleanup());
        assert!(!intake.mock.written_texts().contains(&notice));
        gate.open();
        tokio::time::timeout(LIMIT, async {
            while !body_posted(&root, "live-C:0") {
                tokio::task::yield_now().await;
            }
            while intake.mailbox.has_active_turn().await.unwrap() {
                pass().await;
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the physical tail gets an O receipt before settlement");
        completed(&intake, 3).await;
        pass().await;
        row_end_hook_tests::settled_tasks().await;
        assert!(actor.is_completion_cleanup());
        assert_eq!(restart_end::read_durable(&root, CHANNEL).unwrap().len(), 1);
        for suffix in ["A", "B", "C"] {
            let expected = format!("HTTP session answered {suffix}");
            assert_eq!(
                intake
                    .posts
                    .to(CHANNEL)
                    .iter()
                    .filter(|text| text.contains(&expected))
                    .count(),
                1
            );
        }
        assert!(
            !intake
                .mock
                .written_texts()
                .iter()
                .any(|text| text.contains("공급자 프로세스")
                    || text.contains("재시작")
                    || text.contains("[Interrupted by restart]"))
        );
        fallback.assert_none();
    });
    drop(intake);
    drop(hook_endpoint);
    drop(hooks);
    drop(admission_guard);
    drop(registry_guard);
}

#[test]
fn external_herdr_http_exit_drains_pending_and_unterminated_body_once_pg() {
    execution_gone(ExitTranscript::PendingTail);
}

#[test]
fn external_herdr_http_exit_with_all_progress_posted_notices_once_pg() {
    execution_gone(ExitTranscript::AllPosted);
}

#[test]
fn external_herdr_http_exit_without_opener_consumes_nonbody_tail_pg() {
    execution_gone(ExitTranscript::TruncatedWithoutOpener);
    execution_gone(ExitTranscript::SummaryWithoutOpener);
}

#[test]
fn external_herdr_http_exit_replays_assistant_only_after_prior_turn_pg() {
    execution_gone(ExitTranscript::AssistantAfterClosedTurn);
}

#[derive(Default)]
pub(super) struct OutputGate {
    held: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl OutputGate {
    fn open(&self) {
        self.held.store(false, Ordering::SeqCst);
        self.release.notify_one();
    }
}

struct OutputGateRelease(Arc<OutputGate>);
impl Drop for OutputGateRelease {
    fn drop(&mut self) {
        self.0.open();
    }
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
