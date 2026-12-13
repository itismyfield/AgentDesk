use super::*;
use crate::services::discord::health::health_port::OwnerInputRuntimePort;
use crate::services::discord::health::health_port::owner_input::{OwnerInput, owner_input_actor};
use crate::services::routines::store::{ClaimedRoutineRun, RoutineRecord};
use crate::services::routines::{NewRoutine, RoutineStore};
use crate::test_support::wait::{WAIT_CAP, await_within};

async fn attach_routine(store: &RoutineStore, strategy: &str) -> RoutineRecord {
    store
        .attach_routine(NewRoutine {
            agent_id: Some("busy-entry".into()),
            fallback_agent_id: None,
            max_retries: Some(0),
            script_ref: Some("settlement.js".into()),
            name: "Herdr routine".into(),
            status: None,
            execution_strategy: strategy.into(),
            schedule: None,
            next_due_at: Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: Some(60),
        })
        .await
        .unwrap()
}

async fn run_history(app: Router, run: &ClaimedRoutineRun) -> Value {
    let request = Request::builder()
        .uri(format!("/routines/{}/runs", run.routine_id))
        .extension(crate::server::routes::auth::loopback_peer())
        .body(Body::empty())
        .unwrap();
    let response = await_within(app.oneshot(request), WAIT_CAP).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = await_within(to_bytes(response.into_body(), 1 << 20), WAIT_CAP)
        .await
        .unwrap();
    let history: Value = serde_json::from_slice(&body).unwrap();
    let entry = &history["runs"][0];
    assert_eq!(entry["id"], run.run_id);
    entry.clone()
}

#[test]
fn herdr_routine_own_key_refusal_is_visible_in_run_history_pg() {
    use crate::services::discord::health as entry;

    let fx = Fixture::new("routine-own-key-diagnostics", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch_pinless(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry_guard = fx.rig.registry_on_this_thread();
    let _admission_guard = open_admission();
    let intake = Intake::with_expected_pin(&fx, &started, ExpectedPin::Registered);
    intake.runtime.block_on(async {
        let router = app(&fx, &intake).await;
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
        let routine = attach_routine(&store, "fresh").await;
        let run = store.claim_run_now(&routine.id).await.unwrap().unwrap();
        let channel = ChannelId::new(CHANNEL);
        let reservation = entry::reserve_headless_agent_turn(channel);
        let turn = reservation.turn_id().to_string();
        let metadata = json!({"agent_id":"busy-entry", "routine_id":run.routine_id,
            "routine_run_id":run.run_id, "turn_id":turn, "execution_mode":"tmux"});
        assert!(
            store
                .mark_agent_turn_started(
                    &run.run_id,
                    &turn,
                    Some(metadata.clone()),
                    "busy-entry",
                    "primary"
                )
                .await
                .unwrap()
        );
        let result = entry::start_reserved_headless_agent_turn_with_owner_channel(
            &registry,
            channel,
            channel,
            ProviderKind::Claude,
            INPUT.to_string(),
            Some("routine".into()),
            Some(metadata),
            None,
            Some("routine-own-pane".into()),
            reservation,
        );
        let refusal = await_within(result, WAIT_CAP)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(refusal, "herdr turn refused: executor_not_wired");
        assert!(
            store
                .fail_run(&run.run_id, &refusal, None, None)
                .await
                .unwrap()
        );
        let history = run_history(router, &run).await;
        assert_eq!(history["status"], "failed");
        assert_eq!(history["run_spec"]["effective_execution_mode"], "thread");
        assert_eq!(history["run_spec"]["execution_backend"], "tmux");
        assert_eq!(
            history["discord_log_sections"]["last_agent_host"],
            json!({
                "turn_id":turn, "standing":"apart", "host":"herdr", "refusal":"executor_not_wired"
            })
        );
        assert_eq!(fx.rig.sends().len(), before);
    });
}

#[test]
fn e0_herdr_channel_key_routine_withdraws_while_waiting_for_idle_pg() {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::services::discord::health::routine_ports::build_routine_agent_executor;
    use crate::services::discord::queue_io::input_owner::held_watch;
    use discord::router::message_handler::provider_dispatch::OwnerTurn;

    let fx = Fixture::new("routine-settlement-herdr-idle", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch_pinless(&fx, &launcher);
    let before = fx.rig.sends().len();
    let registry_guard = fx.rig.registry_on_this_thread();
    let admission_guard = open_admission();
    let intake = Intake::with_expected_pin(&fx, &started, ExpectedPin::Registered);
    native_busy(&started);
    intake.runtime.block_on(async {
        let router = app(&fx, &intake).await;
        let channel = ChannelId::new(CHANNEL);
        let registry = Arc::new(HealthRegistry::new());
        registry
            .register("claude".into(), intake.shared.clone())
            .await;
        let http = intake.shared.serenity_http_or_token_fallback().unwrap();
        registry.register_http("claude".into(), http).await;

        let pool = Arc::new(fx.pool.clone());
        let store =
            RoutineStore::new_with_timezone_and_checkpoint_limit(pool.clone(), "UTC", 262144);
        let routine = attach_routine(&store, "persistent").await;
        let run = store.claim_due_runs(1).await.unwrap().pop().unwrap();
        assert_eq!(run.routine_id, routine.id);
        let now = chrono::Utc::now();
        let turn = discord::router::reserve_headless_turn().turn_id(channel);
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
            (ChannelMailboxHandle::ROUTINE_DELIVERY_DEADLINE):now.timestamp_millis()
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
        let mut intent = context.clone();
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
        let drives = OwnerTurn::drive_results(CHANNEL).len();
        registry.wake_owner("claude", CHANNEL).await;
        await_within(
            async {
                while OwnerTurn::drive_results(CHANNEL).len() == drives {
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        assert!(matches!(
            OwnerTurn::start_wait_screen_for_test(&intake.shared, channel, &context).await,
            Some(Screen::ActiveTurn | Screen::Unknown)
        ));
        let (_, looked) =
            held_watch::watch_observed(source_retry_drive(&intake), original.message_id);
        assert_eq!(
            await_within(looked, WAIT_CAP).await.unwrap().verdict,
            held_watch::Verdict::Keep
        );

        let executor = build_routine_agent_executor(pool, Some(registry), 60);
        let outcomes = executor.poll_agent_runs(&store, 10, false).await.unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, "failed");
        assert_eq!(
            outcomes[0].result_json.as_ref().unwrap()["status"],
            "channel_input_unavailable"
        );
        let history = run_history(router, &run).await;
        let wait = &history["discord_log_sections"]["last_agent_wait"];
        assert_eq!(wait["turn_id"], turn);
        assert!(
            matches!(
                wait["reason"].as_str(),
                Some("active_turn" | "readiness_unknown")
            ),
            "{wait}"
        );
        let owner = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.json())
            .await
            .unwrap();
        assert_eq!(owner["items"], json!([]));
        assert!(owner["head_injection"].is_null());
        assert_eq!(owner["retained_inputs"], json!([]));
        assert_eq!(fx.rig.sends().len(), before);
    });
    drop(intake);
    drop(admission_guard);
    drop(registry_guard);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndedCase {
    PromptOnly,
    Residual,
    NativeSummary,
    SourceReplaced,
}

impl EndedCase {
    fn tag(self) -> &'static str {
        match self {
            Self::PromptOnly => "missing",
            Self::Residual => "residual",
            Self::NativeSummary => "summary-only",
            Self::SourceReplaced => "source-replaced",
        }
    }
}

pub(super) fn execution_gone_cases() {
    for case in [
        EndedCase::PromptOnly,
        EndedCase::Residual,
        EndedCase::NativeSummary,
        EndedCase::SourceReplaced,
    ] {
        execution_gone(case);
    }
    posted_batches_are_complete();
}

fn body_posted(root: &Path, key: &str) -> bool {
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

fn posted_batches_are_complete() {
    use crate::services::discord::inflight::removal::custody_notice::{
        BodyDelivery, live_body_delivery,
    };
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
    use crate::services::tui_o::store::ledger::LedgerEntry;
    use crate::services::tui_o::writer::{pieces::PieceWork, test_support::Harness};
    for (count, width) in [(257, 0), (65, 1024)] {
        let fixture = Harness::new();
        let root = fixture._runtime.path();
        let channel = fixture.channel_id;
        let mut store = fixture.channel();
        let mut pieces = Vec::new();
        for serial in 0..count {
            let key = UnitKey {
                channel_id: channel,
                provider: ShadowProvider::Claude,
                native_key: format!("source-{serial}-{}", "x".repeat(width)),
                kind: UnitKind::Body,
            };
            let payload = format!("body {serial}");
            store
                .append_ledger(LedgerEntry::Prepared {
                    tool_card_members: Vec::new(),
                    serial,
                    unit_key: key.clone(),
                    piece_index: 0,
                    payload: payload.clone(),
                    anchor_id: 100,
                    epoch: 1,
                    local_retry: None,
                    notice_origin: None,
                    reply_to: Some(None),
                })
                .unwrap();
            store
                .append_ledger(LedgerEntry::Posted {
                    tool_card_members: Vec::new(),
                    serial,
                    msg_id: 1000 + serial,
                    confirmation: None,
                })
                .unwrap();
            pieces.push(PieceWork {
                tool_card_members: Vec::new(),
                unit_key: key,
                index: 0,
                payload,
                output_origin: None,
                notice_origin: None,
                reply: None,
            });
        }
        let deadline = || tokio::time::Instant::now() + LIMIT;

        let requested: Vec<_> = pieces
            .iter()
            .map(|piece| (piece.unit_key.clone(), piece.index))
            .collect();
        assert!(
            crate::services::tui_o::store::delivery_evidence::local(
                root,
                channel,
                &requested,
                deadline(),
            )
            .is_none()
        );
        assert!(live_body_delivery(root, channel, &pieces, deadline()) == BodyDelivery::Posted);
        pieces.last_mut().unwrap().payload.push('!');
        assert!(live_body_delivery(root, channel, &pieces, deadline()) == BodyDelivery::Unknown);
    }
}

fn execution_gone(case: EndedCase) {
    let residual = case == EndedCase::Residual;
    let summary_only = case == EndedCase::NativeSummary;
    let replacement = case == EndedCase::SourceReplaced;
    let tag = case.tag();
    let fx = Fixture::new(&format!("http-execution-gone-{tag}"), None);
    let hooks = crate::services::claude_tui::hook_server::hook_receiver_router();
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let registry_guard = fx.rig.registry_on_this_thread();
    let admission_guard = open_admission();
    let hook_endpoint = (!summary_only).then(|| {
        crate::services::claude_tui::hook_server::publish_hook_endpoint("http://127.0.0.1:1".into())
    });
    assert_eq!(
        started.hook(
            &fx,
            "Stop",
            &json!({"session_id":started.session,"transcript_path":started.path})
        ),
        202
    );
    let gate = Arc::new(OutputGate::default());
    let _gate_release = OutputGateRelease(gate.clone());
    let intake = Intake::with_launch(
        &fx,
        &started,
        ExpectedPin::Verified,
        gate.clone(),
        (!summary_only, None),
        (None, None),
    );
    let (path, session) = (started.path.clone(), started.session.clone());
    let pasted = Mutex::new(String::new());
    fx.rig.on_send(move |params| {
        if let Some(text) = params["text"].as_str().filter(|text| !text.is_empty()) {
            *pasted.lock().unwrap() = text
                .trim_start_matches("\u{1b}[200~")
                .trim_end_matches("\u{1b}[201~")
                .into();
        }
        if !summary_only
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
                    && actor.herdr_interrupt_state().is_some_and(|state| state.turn_start.get().is_some())
                    && fx.rig.sends().len() == before + 2 {
                    break actor;
                }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).unwrap();
        assert_eq!(row.runtime_kind, Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui));
        assert_eq!(row.tmux_session_name.as_deref(), Some(fx.logical()));
        assert!(!discord::is_synthetic_headless_message_id_raw(row.current_msg_id),
            "the response anchor is absent or a real Discord message");
        let flush = summary_only.then(|| {
            let path = started.path.clone();
            let session = started.session.clone();
            let once = AtomicBool::new(false);
            discord::recovery_engine::herdr_row_end::row_end_hook_tests::on_while("live_after_end", move || {
                let first = !once.swap(true, Ordering::SeqCst);
                let (path, session) = (path.clone(), session.clone());
                Box::pin(async move {
                    if first {
                        append(&path, &[json!({"type":"system","subtype":"stop_hook_summary",
                            "sessionId":session,"timestamp":chrono::Utc::now().to_rfc3339()})]);
                    }
                })
            })
        });
        let root = crate::config::runtime_root().unwrap();
        let make_body = |id: &str, text: &str| json!({
            "type":"assistant","uuid":uuid(),"sessionId":started.session,
            "timestamp":chrono::Utc::now().to_rfc3339(), "apiBlockIndex":0,
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}],
                "stop_reason":"tool_use"}
        });
        if residual {
            append(&started.path, &[make_body("live-A", "HTTP session answered A")]);
            tokio::time::timeout(LIMIT, async {
                while !body_posted(&root, "live-A:0") {
                    tokio::task::yield_now().await;
                }
            }).await.expect("A is already Posted in O");
            gate.held.store(true, Ordering::SeqCst);
            append(&started.path, &[make_body("live-B", "HTTP session answered B")]);
            tokio::time::timeout(LIMIT, gate.entered.notified()).await
                .expect("B is prepared but its real POST is blocked");
            assert!(!body_posted(&root, "live-B:0"));
        }
        let replace = replacement.then(|| {
            let path = started.path.clone();
            discord::recovery_engine::herdr_row_end::row_end_hook_tests::on_while("live_after_notice", move || {
                let path = path.clone();
                Box::pin(async move {
                    let previous = path.with_extension("old-jsonl");
                    std::fs::rename(&path, &previous).unwrap();
                    std::fs::write(path, std::fs::read(previous).unwrap()).unwrap();
                })
            })
        });
        let notice = "⚠️ 공급자 프로세스가 종료되어 진행 중이던 응답을 이어붙이지 못했습니다.".to_owned();
        let mut next_message = None;
        if !summary_only && !replacement {
            let next = call_source(&app, "start", "after-execution-gone-machine", "api").await;
            assert_eq!(next.0, StatusCode::OK, "{}", next.1);
            next_message = Some(next.1["turn_id"].as_str().unwrap().rsplit(':').next().unwrap().parse::<u64>().unwrap());
            assert_eq!(fx.rig.sends().len(), before + 2, "the machine waits for its own turn");
            intake.mock.refuse_message_writes(!residual);
        }
        let context = super::super::super::context_of("0123456789abcdef0123456789abcdef");
        fx.rig.show_panes(&[PANE]);
        fx.rig.foreground(&[crate::services::session_host::herdr_socket_rig_tests::SHELL]);
        fx.rig.provider_seen(&context, false);
        use discord::recovery_engine::herdr_row_end::{row_end_hook_tests, row_end_pass};
        use crate::services::tui_o::store::{durable::fault, restart_end};
        let (finished, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let _finished = row_end_hook_tests::on_pass_finished(CHANNEL, finished);
        let keep = || async {
            let held = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                .expect("unsettled delivery retains the inflight row");
            assert_eq!(held.turn_nonce, row.turn_nonce);
            assert!(intake.mailbox.cancel_token().await.unwrap()
                .is_some_and(|token| Arc::ptr_eq(&token, &actor)));
            assert!(!actor.is_completion_cleanup() && !actor.cancelled.load(Ordering::SeqCst));
            assert_eq!(fx.rig.sends().len(), before + 2);
        };
        row_end_pass(&intake.shared, &ProviderKind::Claude).await;
        tokio::time::timeout(LIMIT, passes.recv()).await.unwrap().unwrap();
        if summary_only {
            assert!(restart_end::read(&root, CHANNEL).unwrap().is_empty());
            assert!(intake.mock.written_texts().iter().all(|text| {
                text != &notice && !text.contains("재시작")
            }));
            assert_eq!(fx.rig.sends().len(), before + 2);
            drop(flush);
            return;
        }
        if replacement {
            keep().await;
            drop(replace);
            row_end_pass(&intake.shared, &ProviderKind::Claude).await;
            tokio::time::timeout(LIMIT, passes.recv()).await.unwrap().unwrap();
            keep().await;
            assert!(restart_end::read(&root, CHANNEL).unwrap().is_empty());
            assert_eq!(intake.mock.delivered_texts().iter().filter(|text| *text == &notice).count(), 1);
            return;
        }
        if residual {
            keep().await;
            assert!(!body_posted(&root, "live-B:0"));
            assert!(restart_end::read_durable(&root, CHANNEL).unwrap().len() == 1);
            assert!(intake.mock.written_texts().iter().all(|text| text != &notice));
            gate.open();
            tokio::time::timeout(LIMIT, async {
                while !body_posted(&root, "live-B:0") {
                    tokio::task::yield_now().await;
                }
            }).await.expect("B must acquire an actual Posted receipt");
        } else {
            keep().await;
            assert!(intake.mock.refused_texts().contains(&notice));
            assert!(restart_end::read(&root, CHANNEL).unwrap().is_empty());
            intake.mock.refuse_message_writes(false);
            let sync = fault::plant(
                &root.join("o_restart_ends").join(CHANNEL.to_string()),
                fault::Step::ReplaceDirSync, std::io::ErrorKind::Other, None,
            );
            for _ in 0..2 {
                row_end_pass(&intake.shared, &ProviderKind::Claude).await;
                tokio::time::timeout(LIMIT, passes.recv()).await.unwrap().unwrap();
                keep().await;
            }
            assert_eq!(restart_end::read(&root, CHANNEL).unwrap().len(), 1);
            assert!(restart_end::read_durable(&root, CHANNEL).is_err());
            assert_eq!(intake.mock.delivered_texts().iter().filter(|text| *text == &notice).count(), 1);
            drop(sync);
        }
        {
            std::fs::write(fx.cwd.path().join("tmux"),
                "#!/bin/sh\necho \"can't find session: ended legacy pane\" >&2\nexit 1\n").unwrap();
            fx.rig.show_panes(&[]);
            fx.rig.answer("workspace.create", json!({"type":"workspace_created","root_pane":{
                "pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":0,"cwd":fx.cwd.path()}}));
            discord::recovery_engine::herdr_row_end::row_end_pass(&intake.shared, &ProviderKind::Claude).await;
            let pending = tokio::time::timeout(LIMIT, async {
                loop {
                    discord::recovery_engine::herdr_row_end::row_end_pass(&intake.shared, &ProviderKind::Claude).await;
                    let raw: Option<Value> = sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
                        .bind(CHANNEL.to_string()).fetch_one(&fx.pool).await.unwrap();
                    if let HostedRecord::Known(record) = HostedRecord::decode(raw.as_ref())
                        && record.state == HostedState::Pending && record.location.is_some() {
                        break record;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("completion wakes the already queued machine into its actual next launch");
            let nonce = &pending.execution_nonce;
            assert_ne!(nonce, actor.herdr_interrupt_state().unwrap().submission.lock().unwrap().execution.as_ref().unwrap());
            let context = crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", nonce).unwrap();
            let session = context.expected_native_session_id.unwrap();
            assert_eq!(session, started.session, "the successor resumes the channel's native source");
            let context_path = crate::config::runtime_root().unwrap().join(format!("runtime/binding_contexts/claude/{nonce}.json"));
            let launch = &fx.rig.sends()[before + 2];
            assert_eq!(launch["keys"], json!(["enter"]));
            assert!(launch["text"].as_str().unwrap().starts_with("bash "), "one shell command launches the successor");
            assert_eq!(fx.rig.sends().len(), before + 3, "no original input before SessionStart");
            fx.rig.run_provider(&context_path, false);
            fx.rig.foreground(&[crate::services::session_host::herdr_socket_rig_tests::PROVIDER]);
            fx.rig.show_panes(&[PANE]);
            let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
                (name == "AGENTDESK_BINDING_CONTEXT").then(|| context_path.clone().into_os_string())
            }).encode().unwrap();
            let successor = Started { session, path: started.path.clone(), envelope };
            let heads = answer_input(&fx, &intake, &successor);
            use crate::services::claude_tui::hook_server::relay_receipts::{
                RELAY_REQUEST_ID_HEADER, RELAY_PUBLISHED_AT_HEADER, RELAY_DEADLINE_HEADER, RELAY_RESPOND_BY_HEADER,
            };
            let now = chrono::Utc::now();
            let hook = Request::builder().method("POST")
                .uri(format!("/hooks/claude/SessionStart?session_id={}", successor.session))
                .header("content-type", "application/json")
                .header(crate::services::tui_prompt_dedupe::binding_context::BINDING_HEADER, successor.envelope.as_str())
                .header(RELAY_REQUEST_ID_HEADER, uuid())
                .header(RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339())
                .header(RELAY_DEADLINE_HEADER, (now + chrono::Duration::minutes(5)).to_rfc3339())
                .header(RELAY_RESPOND_BY_HEADER, (now + chrono::Duration::minutes(4)).to_rfc3339())
                .body(Body::from(json!({"session_id":successor.session,"source":"resume",
                    "transcript_path":successor.path}).to_string())).unwrap();
            let hooked = hooks.clone().oneshot(hook).await.unwrap();
            assert_eq!(hooked.status(), StatusCode::ACCEPTED);
            completed(&intake, if residual { 3 } else { 1 }).await;
            {
                let heads = heads.lock().unwrap();
                assert_eq!(heads.len(), 2, "the next machine original has one paste and Enter");
                assert_eq!(heads[0]["original"]["message_id"].as_u64(), next_message);
                assert_eq!(heads[0]["original"]["author_is_bot"], true);
                assert_eq!(heads[0]["attempt"]["target"]["execution_nonce"], *nonce);
                assert_eq!(crate::services::claude_tui::host_input::busy::observed(heads[0]["attempt"]["nonce"].as_str().unwrap()), 0);
            }
            assert!(actor.is_completion_cleanup() && actor.cancelled.load(Ordering::SeqCst));
            assert_eq!(fx.rig.sends().len(), before + 5, "one launch command, then one paste and Enter per original");
            tokio::time::timeout(LIMIT, async {
                while !intake.posts.to(CHANNEL).iter().any(|text| text.starts_with("-# ⏱️ ")) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("the next own-turn publishes its tool summary");
            let posts = intake.posts.to(CHANNEL);
            assert_eq!(posts.iter().filter(|text| text.contains("HTTP session answered 1")).count(), 1);
            for text in ["HTTP session answered A", "HTTP session answered B"] {
                assert_eq!(posts.iter().filter(|post| post.contains(text)).count(), usize::from(residual));
            }
            assert_eq!(posts.iter().filter(|text| text.starts_with("-# ⏱️ ")).count(), 1);
            assert_eq!(posts.len(), if residual { 4 } else { 2 });
            assert_eq!(intake.mock.delivered_texts().iter().filter(|text| *text == &notice).count(), usize::from(!residual));
            assert!(!intake.mock.written_texts().iter().any(|text| text.contains("재시작") || text.contains("[Interrupted by restart]")));
            let bound: Value = sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
                .bind(CHANNEL.to_string()).fetch_one(&fx.pool).await.unwrap();
            let HostedRecord::Known(bound) = HostedRecord::decode(Some(&bound)) else { panic!("the next own-turn has a Bound execution") };
            assert_eq!(bound.state, HostedState::Bound);
            assert_eq!(&bound.execution_nonce, nonce);
            assert_eq!(fx.rig.requests().iter().filter(|request| request["method"] == "workspace.create").count(), 1);
            fallback.assert_none();
        }
    });
    drop(intake);
    drop(hook_endpoint);
    drop(admission_guard);
    drop(registry_guard);
}
