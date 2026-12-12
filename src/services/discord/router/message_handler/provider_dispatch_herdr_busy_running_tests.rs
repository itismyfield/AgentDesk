//! Managed Busy input enters early and follows the verified source across session changes.
use super::*;
use crate::services::claude_tui::host_input::busy::BusyState;
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;
use crate::services::tui_prompt_dedupe::{self, binding_events};
use crate::test_support::wait::await_within;

fn show_modal(fx: &Fixture) {
    let modal = "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEnter to select · Esc to cancel\n";
    assert!(crate::services::claude_tui::busy_inject::modal(modal));
    fx.rig.answer(
        "pane.read",
        json!({"type":"pane_read", "read": {
            "pane_id":PANE, "source":"recent_unwrapped", "text":modal,
            "revision":3, "truncated":false
        }}),
    );
}

async fn http_front(intake: &Intake) -> OwnerFront {
    use crate::services::discord::queue_io::input_owner::{admission, routine, start};
    let turn = format!("discord:{CHANNEL}:{MESSAGE}");
    let (item, ticket) = routine::synthetic_original(&turn, CHANNEL, INPUT, 1).unwrap();
    let context = start::HeadlessProvenance {
        owner: (7, "http"),
        source: Some("http"),
        metadata: None,
        channel_hint: None,
        label: None,
        dm: None,
    }
    .json(&turn);
    let admitted = admission::admit_with_context(&intake.mailbox, &item, ticket, context).await;
    assert!(matches!(admitted, OwnerAdmission::Accepted(_)));
    intake
        .mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            Ok(front)
        })
        .await
        .unwrap()
}

#[test]
fn active_herdr_busy_input_rebinds_the_source_after_session_replacement_pg() {
    for case in [
        "missing",
        "old",
        "foreign",
        "unknown",
        "prompt",
        "capture-unavailable",
        "modal",
    ] {
        let fx = Fixture::with_root(
            &format!("busy-active-rebind-{case}"),
            None,
            crate::config::TestRuntimeRootGuard::new(),
        );
        let launcher = Arc::new(Launcher::default());
        let (_, started) = reconnect::launch(&fx, &launcher);
        let before = fx.rig.sends().len();
        let _registry = fx.rig.registry_on_this_thread();
        let _admission = open_admission();
        let intake = Intake::with_parked_writer(&fx, &started);
        let native = uuid();
        let path = started.path.with_file_name(format!("{native}.jsonl"));
        let working = json!({"type":"assistant","sessionId":native,"uuid":uuid(),
            "message":{"role":"assistant","content":[{"type":"text","text":"working"}]}});
        append(&path, std::slice::from_ref(&working));
        assert_eq!(
            started.hook(
                &fx,
                "PreToolUse",
                &json!({"session_id":native,"transcript_path":path})
            ),
            202
        );
        let binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()).unwrap();
        assert_eq!(binding.session_id.as_deref(), Some(native.as_str()));
        let pin = binding_events::pinned_source(CHANNEL, fx.logical())
            .unwrap()
            .unwrap();
        assert_eq!(pin.path, path);
        assert_eq!(pin.session_id, native);
        if case == "foreign" {
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({"type":"assistant", "sessionId":uuid(),
                "message":{"role":"assistant","content":[]}})
                ),
            )
            .unwrap();
        } else if case == "unknown" {
            append(
                &path,
                &[json!({"type":"permission-mode","sessionId":native})],
            );
        } else if case == "prompt" {
            // What Claude writes after a submitted prompt, before the first reply record.
            let records = [
                "user",
                "file-history-snapshot",
                "last-prompt",
                "permission-mode",
            ]
            .map(|kind| json!({"type":kind,"sessionId":native,"message":{"content":"next"}}));
            append(&path, &records);
        }
        let heads = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (seen, mailbox, runtime) = (
            heads.clone(),
            intake.mailbox.clone(),
            intake.runtime.handle().clone(),
        );
        fx.rig.on_send(move |_| {
            let snapshot = runtime
                .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
                .unwrap();
            seen.lock()
                .unwrap()
                .push(snapshot["head_injection"].clone());
        });
        intake.runtime.block_on(async {
            intake.install_holder(&fx, &started).await;
            if case == "missing" {
                let mut row =
                    inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                        .unwrap();
                row.output_path = None;
                row.session_id = None;
                inflight::save_inflight_state(&row).unwrap();
            }
            let front = if matches!(case, "unknown" | "modal" | "capture-unavailable") {
                http_front(&intake).await
            } else {
                intake.front().await
            };
            let host = crate::services::turn_host::for_turn(
                Some(&fx.pool),
                &ProviderKind::Claude,
                CHANNEL,
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                    .unwrap()
                    .session_key
                    .as_deref(),
            )
            .await;
            let expected = if case == "foreign" {
                BusyState::Held
            } else {
                BusyState::Busy
            };
            assert!(
                host::channel_accepts(CHANNEL),
                "{case}: source checks run under a ready O writer"
            );
            let observation = claude_handoff::observe_busy(
                CHANNEL,
                fx.logical(),
                &host,
                &intake.shared.token_hash,
            );
            assert_eq!(
                observation.state(),
                expected,
                "{case}: {:?}",
                observation.held_reason()
            );
            if case == "modal" {
                show_modal(&fx);
            } else if case == "capture-unavailable" {
                fx.rig.answer("pane.read", json!({"type":"ok"}));
            }
            let result = await_within(
                dispatch::hand_busy(
                    (intake.mailbox.clone(), Some(fx.pool.clone())),
                    ProviderKind::Claude,
                    (CHANNEL, front),
                    Some(intake.shared.clone()),
                ),
                LIMIT,
            )
            .await;
            let sends = fx.rig.sends();
            if expected == BusyState::Held {
                assert!(
                    result.is_err_and(|error| error.starts_with("NotSent(")),
                    "{case}"
                );
                assert_eq!(
                    sends.len(),
                    before,
                    "{case}: an unverified source cannot key the pane"
                );
            } else {
                assert_eq!(
                    result,
                    Ok(()),
                    "{case}: verified busy input must not wait for turn end"
                );
                assert_eq!(sends.len() - before, 2, "{case}: {sends:?}");
                assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
                assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
                assert_eq!(heads.lock().unwrap().len(), 2);
                for head in heads.lock().unwrap().iter() {
                    assert_eq!(head["attempt"]["source"]["session_id"], native);
                    assert_eq!(
                        head["attempt"]["source"]["transcript"],
                        path.to_str().unwrap()
                    );
                    assert_eq!(head["attempt"]["source"]["file"], json!([pin.dev, pin.ino]));
                }
                use crate::services::tui_turn_state::{
                    TuiTurnState, observe_claude_jsonl_running_turn_state,
                };
                let turn = observe_claude_jsonl_running_turn_state(&path);
                if case == "unknown" {
                    assert_eq!(turn, TuiTurnState::Unknown);
                } else {
                    assert!(turn.is_busy(), "{case}: {turn:?}");
                }
            }
            assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        });
    }
}

#[test]
fn a_managed_herdr_busy_input_observes_early_once_without_a_late_read_pg() {
    let fx = Fixture::with_root(
        "busy-early-entry",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    assert_eq!(before, 2);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    append(
        &started.path,
        &[
            json!({"type":"user","uuid":uuid(),"sessionId":started.session,"message":{"role":"user","content":"keep working"}}),
            json!({"type":"assistant","uuid":uuid(),"apiBlockIndex":0,"sessionId":started.session,"message":{"id":"i8114-working-message","role":"assistant","content":[{"type":"text","text":"working"}]}}),
        ],
    );
    show_modal(&fx);
    intake.runtime.block_on(async {
        let counts = dispatch::OwnerTurn::probes(CHANNEL);
        let front = intake.front().await;
        let (entered, resume) =
            crate::services::discord::router::intake_dispatch::after_upload_take(ChannelId::new(
                CHANNEL,
            ))
            .await
            .pause();
        let start =
            dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
        let holder = async {
            await_within(entered, LIMIT).await.unwrap();
            intake.install_holder(&fx, &started).await;
            resume.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(await_within(start, LIMIT), holder);
        let after = dispatch::OwnerTurn::probes(CHANNEL);
        assert_eq!(
            (after.0 - counts.0, after.1 - counts.1),
            (1, 0),
            "the actual early intake decides before tmux diagnostics; no late rescue"
        );
        assert_eq!(result, Ok(()));
        let sends = fx.rig.sends();
        assert_eq!(sends.len() - before, 2, "{sends:?}");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        assert!(
            crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&started.path)
                .is_busy()
        );
        assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        let state = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(state["items"], json!([]), "{state}");
        assert!(state["head_injection"].is_null(), "{state}");
        assert_eq!(state["retained_inputs"], json!([]), "{state}");
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        let tmux = crate::config::runtime_root()
            .unwrap()
            .join("i8114-tmux.calls");
        assert!(
            std::fs::read_to_string(tmux).unwrap_or_default().is_empty(),
            "early intake queried tmux"
        );
    });
}

impl Intake {
    pub(super) fn new(fx: &Fixture, started: &Started) -> Self {
        Self::with_engine(fx, started, None)
    }

    pub(super) fn with_engine(
        fx: &Fixture,
        started: &Started,
        engine: Option<crate::engine::PolicyEngine>,
    ) -> Self {
        Self::verified(fx, started, engine, None)
    }

    pub(super) fn with_parked_writer(fx: &Fixture, started: &Started) -> Self {
        // Drive O to readiness, then leave its runtime parked during the input assertions.
        let writer_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Self::verified(fx, started, None, Some(writer_runtime))
    }

    fn verified(
        fx: &Fixture,
        started: &Started,
        engine: Option<crate::engine::PolicyEngine>,
        writer_runtime: Option<tokio::runtime::Runtime>,
    ) -> Self {
        assert_eq!(
            started.hook(
                fx,
                "Stop",
                &json!({"session_id":started.session,"transcript_path":started.path}),
            ),
            202,
            "the first native terminal's authentic Stop verifies the completed registration"
        );
        Self::with_launch(
            fx,
            started,
            ExpectedPin::Verified,
            Arc::default(),
            (false, None),
            (engine, writer_runtime),
        )
    }
}

pub(super) async fn ready_writer(
    parts: HostParts<SourceHost>,
    output_gate: Arc<http_start::OutputGate>,
    alarms: &Alarms,
) -> Vec<ManagedWriterHandle> {
    let gate = parts.gate.clone();
    let hosts = http_start::start_writer(parts, output_gate);
    assert_eq!(hosts.len(), 1, "the fixture starts a real O writer");
    gate.acquired();
    crate::test_support::wait::poll_within(
        async || {
            host::channel_accepts(CHANNEL)
                .then_some(())
                .ok_or_else(|| format!("writer alarms: {:?}", alarms.0.lock().unwrap()))
        },
        LIMIT,
        "the O writer resumes its source",
    )
    .await
    .unwrap();
    hosts
}

#[test]
fn stale_herdr_turn_releases_only_after_the_pinned_turn_closes_pg() {
    for mode in ["ready", "unreadable", "unclassified"] {
        check_stale_release(mode, true);
    }
}

/// A closed pinned turn is released on its own proof, before its row ages past the stale window.
#[test]
fn idle_herdr_turn_releases_before_its_row_goes_stale_pg() {
    check_stale_release("ready", false);
}

fn check_stale_release(mode: &str, aged: bool) {
    use crate::services::discord::router::thread_guard_test_api;
    use std::os::unix::fs::MetadataExt;

    let fx = Fixture::with_root(
        &format!("stale-turn-release-{mode}"),
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    let channel = ChannelId::new(CHANNEL);
    let provider = ProviderKind::Claude;
    let screen = |text: &str| {
        fx.rig.answer("pane.read", json!({"type":"pane_read", "read":{
        "pane_id":PANE, "source":"recent_unwrapped", "text":text, "revision":7, "truncated":false
    }}))
    };
    let record_at = chrono::Utc::now();
    let ready = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/tui_input/claude-2.1.293-idle.txt"
    ));
    let sends = fx.rig.sends().len();
    intake.runtime.block_on(async {
        intake.install_holder(&fx, &started).await;
        let mut row = inflight::load_inflight_state_read_only(&provider, CHANNEL).unwrap();
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookup, HostedLookupKey, load_hosted_execution_pg,
        };
        let key = HostedLookupKey::SessionKey(row.session_key.as_deref().unwrap());
        let HostedLookup::Found(found) = load_hosted_execution_pg(&fx.pool, key).await else {
            panic!("hosted row");
        };
        let HostedRecord::Known(record) = &found.record else {
            panic!("bound record")
        };
        let before = std::fs::metadata(&started.path).unwrap();
        row.hosted_record_id = Some(found.session_id());
        row.hosted_execution_nonce = Some(record.execution_nonce.clone());
        row.herdr_turn_start = serde_json::from_value(json!({
            "turn_nonce":row.turn_nonce, "execution_nonce":record.execution_nonce,
            "source":started.path, "file":[before.dev(), before.ino()], "offset":before.len(),
            "submitted_at":record_at,
        }))
        .unwrap();
        inflight::save_inflight_state(&row).unwrap();
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &provider,
            CHANNEL,
        );
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let age = chrono::Duration::minutes(if aged { 6 } else { 0 });
        saved["updated_at"] = json!(
            (chrono::Local::now() - age)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        );
        std::fs::write(path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let user = json!({"type":"user","timestamp":record_at,"sessionId":started.session,
            "message":{"role":"user","content":"the already running turn"}});
        append(&started.path, &[user]);
        screen(ready);
        assert!(
            thread_guard_test_api::queue_guard_active(&intake.shared, &provider, channel).await
        );
        let terminal = json!({"type":"result","timestamp":record_at,"sessionId":started.session,
            "result":""});
        append(&started.path, &[terminal]);
        match mode {
            "ready" => screen(ready),
            "unreadable" => fx.rig.answer("pane.read", Value::Null),
            _ => screen("unrecognized screen"),
        }
        let before = fx.rig.requests().len();
        assert!(
            !thread_guard_test_api::queue_guard_active(&intake.shared, &provider, channel).await,
            "{mode}"
        );
        assert!(
            fx.rig.requests()[before..]
                .iter()
                .all(|request| request["method"] != "pane.read")
        );
        assert!(!intake.mailbox.has_active_turn().await.unwrap());
        assert!(inflight::load_inflight_state_read_only(&provider, CHANNEL).is_none());
    });
    assert_eq!(fx.rig.sends().len(), sends);
}
