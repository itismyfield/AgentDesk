use crate::services::discord::SharedData;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_stop::codex_stop_delivery::{
    HerdrDelivery, HerdrNotSent, HerdrStop, interrupt_herdr,
};
use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::{
    AFTER_SEND, TestBindingRoot,
};
use crate::services::discord::turn_stop::codex_stop_delivery_test_support::{Case, Switch};
use crate::services::discord::turn_stop::judged_stop::CommandStop;
use crate::services::discord::turn_stop::stop_host::StopTarget;
use crate::services::discord::turn_stop::stop_host::tests::Fixture;
use crate::services::provider::ProviderKind;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE;
use crate::services::tui_prompt_dedupe::{self as dedupe};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, Command, Frame, FrameHash, SettlementEvent, Ticket,
};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn herdr_delivery_sends_once_for_both_providers() {
    with_cases(|case, fx, runtime| {
        use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::{
            after_herdr_intent, before_late_stop,
        };
        use futures::FutureExt as _;

        assert!(after_herdr_intent().now_or_never().is_some());
        assert!(before_late_stop().now_or_never().is_some());
        let state = case.token.herdr_interrupt_state().unwrap();
        if matches!(case.provider, ProviderKind::Claude) {
            use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
            let start = HerdrTurnStart {
                execution_nonce: "claude-stop-cleanup".into(),
                source: std::env::temp_dir().join("claude-stop-cleanup-absent.jsonl"),
                file: None,
                offset: 0,
                prior_turn: None,
                submitted_at: Some(chrono::Utc::now()),
            };
            assert!(state.turn_start.set(start).is_ok());
        }
        assert_eq!(
            runtime.block_on(case.delivery("/stop")),
            HerdrDelivery::Sent
        );
        assert_eq!(
            state.stop_sent.get().is_some(),
            matches!(case.provider, ProviderKind::Claude)
        );
        let next = runtime.block_on(interrupt_herdr(
            case.shared.pg_pool.as_ref().unwrap(),
            &case.token,
            &case.provider,
        ));
        assert_eq!(
            case.escapes(),
            1,
            "consumed claim must prevent another Escape"
        );
        assert_eq!(next, HerdrDelivery::NotSent(HerdrNotSent::Duplicate));
        assert_eq!(case.escapes(), 1);
        assert!(!StopTarget::for_token(&ProviderKind::Codex, &case.token).reaches_legacy_host());
        assert!(!case.token.cancelled.load(Ordering::SeqCst));
        assert!(fx.take_calls().is_empty());
    });
}

#[test]
fn a_session_core_takes_one_stop_and_an_ended_session_none() {
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        with_cases(|case, _fx, runtime| {
            let (core, mut record) = (FakeCore::start(kind), case.record.clone());
            let pool = case.shared.pg_pool.as_ref().unwrap();
            let _hosts = runtime.block_on(core.take_over_stored(pool, &mut record, &[]));
            let ended = match case.provider {
                ProviderKind::Codex => HerdrNotSent::Idle,
                _ => HerdrNotSent::Gate,
            };
            core.world().sessions[0].live = false;
            assert_eq!(
                runtime.block_on(case.delivery("/stop")),
                HerdrDelivery::NotSent(ended),
                "{kind:?}"
            );
            core.world().sessions[0].live = true;
            if case.provider == ProviderKind::Codex {
                core.world().sessions[0].report("blocked");
                assert_eq!(
                    runtime.block_on(interrupt_herdr(pool, &case.token, &case.provider)),
                    HerdrDelivery::NotSent(HerdrNotSent::Unobserved),
                    "{kind:?}"
                );
                core.world().sessions[0].report("working");
            }
            for expected in [
                HerdrDelivery::Sent,
                HerdrDelivery::NotSent(HerdrNotSent::Duplicate),
            ] {
                let stop = interrupt_herdr(pool, &case.token, &case.provider);
                assert_eq!(runtime.block_on(stop), expected, "{kind:?}");
            }
            assert_eq!(core.world().sessions[0].keys.len(), 1, "{kind:?}");
            assert_eq!(case.escapes(), 0, "Herdr took a key of {kind:?}");
        });
    }
}

fn stop_during_fake_paste(
    case: &Case,
    runtime: &tokio::runtime::Runtime,
    advance: bool,
) -> HerdrDelivery {
    use crate::services::claude_tui::host_input::{HostedPane, InputRun, run_herdr};
    use crate::services::claude_tui::input::TuiInputAction;
    use crate::services::codex_tui::input::try_with_composer_mutation_lock;
    use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::AFTER_IDENTITY;
    use crate::services::herdr_admission::{Admission, force_for_test};
    use crate::services::session_host::{herdr_endpoints, herdr_socket_rig_tests::HerdrRequest};
    use crate::test_support::wait::{WAIT_CAP, recv_within};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    let (entered, active) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let resume = Mutex::new(resume);
    case.rig.on_reply(move |call| {
        if matches!(&call.request, HerdrRequest::PaneSendText { .. }) {
            entered.send(()).unwrap();
            resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
    });
    let target = herdr_endpoints().target(&case.record).unwrap();
    let provider = case.provider.clone();
    let logical = case.owner.logical_key.clone();
    let stop_path = case.path.with_extension("no-admission-stop");
    std::thread::scope(|threads| {
        let (wrote, writer) = mpsc::channel();
        threads.spawn(move || {
            let _admission = force_for_test(Admission::new(true, Some(stop_path)));
            let written = if provider == ProviderKind::Codex {
                try_with_composer_mutation_lock(&logical, || {
                    target.paste(&provider, "붙여 넣는 글")
                })
                .unwrap()
            } else {
                run_herdr(
                    &target,
                    &[TuiInputAction::PasteBuffer("붙여 넣는 글".into())],
                    None,
                )
            };
            wrote.send(written).unwrap();
        });
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        let (starting, started) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        *AFTER_IDENTITY.lock().unwrap() = Some(Box::new(move || starting.send(()).unwrap()));
        let next = case.next_codex_turn();
        let (observed, controller) = mpsc::channel();
        threads.spawn(move || {
            let reached = started.recv_timeout(Duration::from_secs(5));
            let early = done.recv_timeout(Duration::from_millis(250));
            if advance {
                next();
            }
            release.send(()).unwrap();
            observed.send((reached, early)).unwrap();
        });
        let stop = runtime.block_on(case.delivery("/stop"));
        let _ = finished.send(());
        let (reached, early) = recv_within(&controller, WAIT_CAP);
        assert_eq!(recv_within(&writer, WAIT_CAP), InputRun::Applied);
        assert!(reached.is_ok());
        assert_eq!(early, Err(mpsc::RecvTimeoutError::Timeout));
        stop
    })
}

#[test]
fn a_stop_waits_for_a_herdr_paste_and_codex_composer() {
    with_cases(|case, _, runtime| {
        assert_eq!(
            stop_during_fake_paste(case, runtime, false),
            HerdrDelivery::Sent
        );
        let writes = case.rig.sends();
        assert_eq!(
            writes
                .iter()
                .filter(|write| write["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("붙여 넣는 글")))
                .count(),
            1
        );
        assert_eq!(
            writes
                .iter()
                .filter(|write| write["keys"] == json!(["esc"]))
                .count(),
            1
        );
    });
}

#[test]
fn waiting_behind_codex_paste_never_stops_the_next_turn() {
    with_cases(|case, _, runtime| {
        if case.provider == ProviderKind::Codex {
            assert_eq!(
                stop_during_fake_paste(case, runtime, true),
                HerdrDelivery::NotSent(HerdrNotSent::Identity)
            );
            assert!(
                !case
                    .rig
                    .sends()
                    .iter()
                    .any(|write| write["keys"] == json!(["esc"]))
            );
        }
    });
}

#[test]
fn composer_timeout_refuses_without_a_late_write() {
    use crate::services::codex_tui::input::{
        try_with_composer_mutation_lock, wait_with_composer_mutation_lock,
    };
    use std::sync::mpsc;
    use std::time::Duration;

    let logical = format!("timed-composer-{}", uuid::Uuid::new_v4());
    let (sent, received) = mpsc::channel();
    let result = std::thread::scope(|threads| {
        try_with_composer_mutation_lock(&logical, || {
            let logical = logical.clone();
            let _ = threads.spawn(move || {
                let _ = sent.send(wait_with_composer_mutation_lock(
                    &logical,
                    Duration::from_millis(25),
                    || 7,
                ));
            });
            received.recv_timeout(Duration::from_secs(2))
        })
        .unwrap()
    });
    assert_eq!(result, Ok(None));
    assert_eq!(try_with_composer_mutation_lock(&logical, || 9), Some(9));
}

fn with_cases(mut check: impl FnMut(&Case, &Fixture, &tokio::runtime::Runtime)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(|| HERDR_CANCEL_OVERRIDE.set(Some(true)))
        .build()
        .unwrap();
    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let db = runtime.block_on(crate::db::test_postgres_db::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    static NEXT_CASE: AtomicU64 = AtomicU64::new(10);
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let n = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
        let case = runtime.block_on(Case::new(make, &pool, root.path(), provider, n));
        if case.provider == ProviderKind::Claude {
            case.append_claude_row(json!({
                "type":"assistant","uuid":"tool-a","timestamp":chrono::Utc::now(),"sessionId":"parent",
                "apiBlockIndex":0,"message":{"id":"reply","role":"assistant","content":[
                    {"type":"tool_use","id":"bash","name":"Bash","input":{}}
                ]}
            }));
            case.claude_tool_hook(
                crate::services::claude_tui::hook_server::HookEventKind::PreToolUse,
                "bash",
            );
        }
        let _registry = case.rig.registry_on_this_thread();
        check(&case, &fx, &runtime);
    }
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
}

#[test]
fn a_codex_stop_after_compact_ends_only_the_new_turn() {
    use crate::services::codex::herdr_turn::capture_codex_start;
    use crate::services::provider::{CancelToken, cancel_token_claude_interrupt::HerdrSubmission};
    use crate::services::turn_orchestrator::TokenFinish;
    use poise::serenity_prelude::{MessageId, UserId};

    for (ended, early) in [
        ("compact", false),
        ("compact", true),
        ("foreign", false),
        ("foreign", true),
    ] {
        with_cases(|case, _, runtime| {
            if case.provider != ProviderKind::Codex {
                return;
            }
            let persistence = crate::services::discord::queue_persistence_context(
                &case.shared,
                &case.provider,
                case.channel,
            );
            let previous = runtime.block_on(
                case.shared
                    .mailbox(case.channel)
                    .finish_turn_if_token(Some(case.token.clone()), persistence),
            );
            assert!(matches!(previous, TokenFinish::Finished(_)));

            let started = json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":"task_started","turn_id":"compact","root_turn_id":"compact"}});
            let compacted = json!({"type":"compacted","payload":{"turn_id":"compact"}});
            std::fs::write(&case.path, format!("{started}\n{compacted}\n")).unwrap();
            let start = capture_codex_start(&case.record.execution_nonce, &case.path).unwrap();
            assert_eq!(start.prior_turn.as_deref(), Some("compact"));
            let offset = start.offset;
            let token = std::sync::Arc::new(CancelToken::new());
            let state = token.prepare_herdr_interrupt(case.provider.clone(), &case.owner);
            state.submission.lock().unwrap().submission = HerdrSubmission::Submitted;
            assert!(state.record_turn_start(start));
            assert!(
                runtime.block_on(crate::services::discord::mailbox_try_start_turn(
                    &case.shared,
                    case.channel,
                    token.clone(),
                    UserId::new(7),
                    MessageId::new(case.channel.get() + 2),
                ))
            );
            let during_compact = early.then(|| user_stop(case, runtime, "/stop"));
            assert_eq!(case.escapes(), 0);
            case.append_claude_row(json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":"task_complete","turn_id":ended}}));
            case.append_claude_row(json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":"task_started","turn_id":"new","root_turn_id":"new"}}));

            if let Some(delivery) = during_compact {
                tail_to_the_end(case, runtime, token, offset);
                assert_eq!(case.escapes(), usize::from(ended == "compact"));
                assert_eq!(
                    delivery,
                    HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Pending))
                );
                assert_eq!(
                    user_stop(case, runtime, "/stop"),
                    HerdrStop::AlreadyRequested
                );
                assert_eq!(case.escapes(), usize::from(ended == "compact"));
                return;
            }
            let delivery = user_stop(case, runtime, "/stop");
            if ended == "compact" {
                assert_eq!(delivery, HerdrStop::Requested(HerdrDelivery::Sent));
                assert_eq!(case.escapes(), 1);
                assert_eq!(
                    runtime.block_on(interrupt_herdr(
                        case.shared.pg_pool.as_ref().unwrap(),
                        &token,
                        &case.provider,
                    )),
                    HerdrDelivery::NotSent(HerdrNotSent::Duplicate)
                );
                assert_eq!(case.escapes(), 1);
            } else {
                assert_eq!(
                    delivery,
                    HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Identity))
                );
                assert_eq!(case.escapes(), 0);
            }
            assert_eq!(case.screen_reads(), 0);
        });
    }
}

fn tail_to_the_end(
    case: &Case,
    runtime: &tokio::runtime::Runtime,
    token: std::sync::Arc<crate::services::provider::CancelToken>,
    offset: u64,
) {
    use crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset;
    use crate::services::session_host::herdr_socket_rig_tests::{KEY, NODE, SESSION};
    let install = case.rig.thread_installer(NODE, KEY, SESSION);
    let (path, root) = (case.path.clone(), case.path.parent().unwrap().to_owned());
    let tail = runtime.block_on(async {
        tokio::task::spawn_blocking(move || {
            let _root = TestBindingRoot::enter(Some(&root));
            install();
            let (sender, _frames) = std::sync::mpsc::channel();
            tail_rollout_file_from_offset(&path, offset, None, sender, Some(token), || false, None)
        })
        .await
    });
    tail.unwrap().unwrap();
}

fn user_stop(case: &Case, runtime: &tokio::runtime::Runtime, reason: &str) -> HerdrStop {
    use crate::services::discord::turn_stop::judged_stop::begin_user_stop;
    let stop = begin_user_stop(&case.shared, &case.provider, case.channel, reason);
    match runtime.block_on(stop) {
        CommandStop::Herdr(stop) => stop,
        CommandStop::HostRefused => panic!("host refused"),
        _ => panic!("a Herdr turn took another stop path"),
    }
}

#[test]
fn herdr_writer_unwinding_after_its_escape_keeps_the_claim_spent() {
    with_cases(|case, _fx, runtime| {
        *AFTER_SEND.lock().unwrap() = Some(Box::new(|| panic!("writer unwinds after its Escape")));
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::Indeterminate)
        );
        assert_eq!(case.escapes(), 1);
        let pool = case.shared.pg_pool.as_ref().unwrap();
        assert_eq!(
            runtime.block_on(interrupt_herdr(pool, &case.token, &case.provider)),
            HerdrDelivery::NotSent(HerdrNotSent::Duplicate),
            "an uncertain Escape is never sent again"
        );
        assert_eq!(case.escapes(), 1);
    });
}

#[test]
fn a_codex_stop_never_takes_a_later_native_turn_for_its_own() {
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        case.next_codex_turn()();
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Identity))
        );
        assert_eq!(case.escapes(), 0);
        let intent = case.token.herdr_interrupt_state().unwrap();
        assert!(intent.user_stop.load(Ordering::SeqCst), "the intent stays");
    });
}

#[test]
fn codex_stop_uses_a_live_turn_without_working_text_or_readable_screen() {
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        case.screen(false);
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::Sent)
        );
        assert_eq!(case.escapes(), 1);
    });
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        case.show_approval_text();
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::Sent)
        );
        assert_eq!(case.escapes(), 1);
        assert_eq!(case.screen_reads(), 0);
    });
}

#[test]
fn codex_stop_hook_matches_only_this_execution_and_turn() {
    use crate::services::codex_tui::readiness::stop_hook_for_tests;
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        stop_hook_for_tests(
            &case.path,
            &case.record.execution_nonce,
            "turn-other",
            chrono::Utc::now(),
        );
        stop_hook_for_tests(
            &case.path,
            "foreign-execution",
            "turn-a",
            chrono::Utc::now(),
        );
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::Sent)
        );
        assert_eq!(case.escapes(), 1);
    });
}

#[test]
fn codex_stop_hook_vetoes_working_text_via_canonical_source_and_at_pin() {
    use crate::services::codex_tui::readiness::stop_hook_for_tests;
    use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::AFTER_CODEX_PIN;
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let link = case.path.with_extension("link");
        std::os::unix::fs::symlink(&case.path, &link).unwrap();
        stop_hook_for_tests(
            &link,
            &case.record.execution_nonce,
            "turn-a",
            chrono::Utc::now(),
        );
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved))
        );
        assert_eq!(case.escapes(), 0);
    });
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let (path, nonce) = (case.path.clone(), case.record.execution_nonce.clone());
        *AFTER_CODEX_PIN.lock().unwrap() = Some(Box::new(move || {
            stop_hook_for_tests(&path, &nonce, "turn-a", chrono::Utc::now());
        }));
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved))
        );
        assert_eq!(case.escapes(), 0);
    });
}

#[test]
fn codex_stop_hook_is_superseded_only_by_own_activity() {
    use crate::services::codex_tui::readiness::stop_hook_for_tests;
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let at = chrono::Utc::now();
        stop_hook_for_tests(&case.path, &case.record.execution_nonce, "turn-a", at);
        case.append_claude_row(json!({"timestamp":at + chrono::Duration::seconds(1),"type":"response_item","payload":{"type":"function_call"}}));
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::Sent)
        );
        assert_eq!(case.escapes(), 1);
    });
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let at = chrono::Utc::now();
        stop_hook_for_tests(&case.path, &case.record.execution_nonce, "turn-a", at);
        case.append_claude_row(json!({"timestamp":at + chrono::Duration::seconds(1),"type":"event_msg","payload":{"type":"agent_message","turn_id":"turn-foreign"}}));
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved))
        );
        assert_eq!(case.escapes(), 0);
    });
}

#[test]
fn codex_stop_retains_modal_guard() {
    use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::AFTER_CODEX_PIN;
    const ASKS: Option<&str> = Some("[ ! ] Action Required | work");
    for mode in ["asks", "asks after pin", "unread", "replaced after pin"] {
        with_cases(|case, _fx, runtime| {
            if case.provider != ProviderKind::Codex {
                return;
            }
            let refusal = match mode {
                "asks" => {
                    case.rig.show_titles(&[ASKS]);
                    HerdrNotSent::Unobserved
                }
                "asks after pin" => {
                    case.rig.show_titles(&[Some("work"), ASKS]);
                    HerdrNotSent::Unobserved
                }
                "unread" => {
                    case.rig.answer("pane.get", json!({"type":"unknown"}));
                    HerdrNotSent::Unobserved
                }
                _ => {
                    *AFTER_CODEX_PIN.lock().unwrap() = Some(case.next_codex_turn());
                    HerdrNotSent::Identity
                }
            };
            assert_eq!(
                user_stop(case, runtime, "!stop"),
                HerdrStop::Requested(HerdrDelivery::NotSent(refusal)),
                "{mode}"
            );
            assert_eq!(case.escapes(), 0, "{mode}");
            assert_eq!(case.screen_reads(), 0, "{mode}");
        });
    }
}

#[test]
fn codex_unobserved_stop_retries_when_its_reader_observes_new_records() {
    use crate::services::codex_tui::readiness::stop_hook_for_tests;
    use crate::services::session_host::herdr_socket_rig_tests::{KEY, NODE, SESSION};
    for mode in 0..3 {
        with_cases(|case, _fx, runtime| {
            if case.provider != ProviderKind::Codex {
                return;
            }
            let at = chrono::Utc::now();
            let state = case.token.herdr_interrupt_state().unwrap();
            let before = std::fs::metadata(&case.path).unwrap().len();
            let line = json!({"timestamp":at + chrono::Duration::seconds(1),"type":"response_item","payload":{"type":"function_call"}});
            if mode == 2 {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&case.path)
                    .unwrap();
                write!(file, "{line}").unwrap();
            } else {
                stop_hook_for_tests(&case.path, &case.record.execution_nonce, "turn-a", at);
            }
            state.own_start_observed_for_test(before, "turn-a");
            assert_eq!(
                user_stop(case, runtime, "!stop"),
                HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved))
            );
            assert_eq!(case.escapes(), 0);
            match mode {
                0 => case.append_claude_row(line),
                1 => case.append_claude_row(json!({"timestamp":at + chrono::Duration::seconds(1),"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-a"}})),
                _ => {
                    use std::io::Write;
                    let mut file = std::fs::OpenOptions::new().append(true).open(&case.path).unwrap();
                    writeln!(file).unwrap();
                }
            }
            let progress = std::fs::metadata(&case.path).unwrap().len();
            let install = case.rig.thread_installer(NODE, KEY, SESSION);
            let root = case.path.parent().unwrap().to_owned();
            let token = case.token.clone();
            runtime.block_on(async move {
                tokio::task::spawn_blocking(move || {
                    let _root = TestBindingRoot::enter(Some(&root));
                    install();
                    token
                        .herdr_interrupt_state()
                        .unwrap()
                        .own_start_observed_for_test(progress, "turn-a");
                })
                .await
                .unwrap();
            });
            assert_eq!(case.escapes(), usize::from(mode != 1));
            assert_eq!(
                user_stop(case, runtime, "!stop"),
                HerdrStop::AlreadyRequested
            );
            assert_eq!(case.escapes(), usize::from(mode != 1));
        });
    }
}

#[test]
fn restarted_codex_stop_rechecks_hook_and_execution_floor() {
    use crate::services::codex_tui::readiness::stop_hook_for_tests;
    use crate::services::discord::runtime_bootstrap::test_fixture::StoredRuntime;
    use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::AFTER_CODEX_PIN;
    use crate::services::session_host::herdr_socket_rig_tests::NODE;
    use crate::services::tui_o::turn_mode::TestConfirmation;
    for mode in 0..6 {
        with_cases(|case, _fx, runtime| {
            if case.provider != ProviderKind::Codex {
                return;
            }
            match mode {
                0 => case.show_approval_text(),
                1 => stop_hook_for_tests(&case.path, &case.record.execution_nonce, "turn-a", chrono::Utc::now()),
                2 => std::fs::write(&case.path, format!("{}\n", json!({"timestamp":"2000-01-01T00:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}))).unwrap(),
                4 => case.rig.show_titles(&[Some("work"), Some("[ ! ] Action Required | work")]),
                5 => *AFTER_CODEX_PIN.lock().unwrap() = Some(case.next_codex_turn()),
                _ => {
                    let (path, nonce) = (case.path.clone(), case.record.execution_nonce.clone());
                    *AFTER_CODEX_PIN.lock().unwrap() = Some(Box::new(move || {
                        stop_hook_for_tests(&path, &nonce, "turn-a", chrono::Utc::now());
                    }));
                }
            }
            let finished = runtime.block_on(crate::services::discord::mailbox_finish_turn(
                &case.shared,
                &case.provider,
                case.channel,
            ));
            assert!(finished.removed_token.is_some());
            let settlement = tempfile::tempdir().unwrap();
            let stored = StoredRuntime::at(settlement.path());
            stored.attach(&case.shared);
            runtime.block_on(async {
                sqlx::query(
                    "UPDATE sessions SET active_turn_nonce = 'turn-nonce' WHERE channel_id = $1",
                )
                .bind(case.channel.to_string())
                .execute(case.shared.pg_pool.as_ref().unwrap())
                .await
                .unwrap();
                record_running_turn(case, &case.shared, "turn-nonce").await;
            });
            let _turns = TestConfirmation::new(case.channel.get());
            let _hosts = crate::config::session_hosts::force_for_test(
                Some(NODE),
                &[(case.channel.get(), NODE)],
            );
            let stop = runtime.block_on(
                crate::services::discord::turn_stop::judged_stop::begin_user_stop(
                    &case.shared,
                    &case.provider,
                    case.channel,
                    "!stop",
                ),
            );
            assert!(
                match mode {
                    0 => !matches!(stop, CommandStop::HostRefused | CommandStop::NoActiveTurn),
                    2 | 4 | 5 => matches!(stop, CommandStop::HostRefused),
                    _ => matches!(stop, CommandStop::NoActiveTurn),
                },
                "mode {mode}"
            );
            assert_eq!(case.escapes(), usize::from(mode == 0));
            assert_eq!(case.screen_reads(), 0, "mode {mode}");
        });
    }
}

#[test]
fn a_restarted_herdr_turn_takes_one_stop_key_and_keeps_its_session_pg() {
    stop_restarted_turns(&["cancel", "agent", "stale", "idle"]);
}

#[test]
fn a_restarted_herdr_turn_without_a_judged_holder_refuses_its_cancel_pg() {
    stop_restarted_turns(&["held", "unserved", "unreadable", "unrecorded", "previous"]);
}

async fn record_running_turn(case: &Case, shared: &SharedData, turn_nonce: &str) {
    let owners = shared.restart.native_channel_owners.get().unwrap();
    let owner = owners.channel(case.channel.get()).await.unwrap();
    let mut store = owner.lock().await;
    let attempt = AttemptId {
        namespace: format!("{}/{}", case.provider.as_str(), shared.token_hash),
        key: "running".into(),
    };
    let attribution = serde_json::from_value(json!({
        "key": {
            "identity": {"primary": 7, "queued_generation": 1,
                "sources": [{"message_id": 7, "queued_generation": 1}]},
            "attempt": {"nonce": "running", "provider": case.provider.as_str(),
                "source": {"kind": "pre_source"},
                "target": {"host": "herdr", "owner": case.record.owner.logical_key,
                    "root": case.record.location.as_ref().unwrap().socket_addr,
                    "execution_nonce": case.record.execution_nonce}},
        },
        "owning_episode": {"user_message_id": 7, "turn_nonce": turn_nonce, "generation": 1},
    }))
    .unwrap();
    let plan = SettlementEvent::Plan {
        attempt: attempt.clone(),
        ticket: Ticket {
            input: 7,
            generation: 1,
        },
        frame: Frame {
            hash: FrameHash::Sha256([1; 32]),
            offset: 0,
        },
        attribution: Some(attribution),
    };
    let keyed = SettlementEvent::Attempt {
        attempt,
        command: Command::MarkKeyed,
    };
    for event in [plan, keyed] {
        let epoch = store.settlement().epoch();
        store.apply(epoch, event).unwrap();
        store.wait_commit().unwrap();
    }
}

fn stop_restarted_turns(surfaces: &[&str]) {
    use crate::server::routes::{cancel_route_test_app, cancel_route_test_post};
    use crate::services::discord::health::HealthRegistry;
    use crate::services::discord::run_herdr_agent_stop;
    use crate::services::discord::runtime_bootstrap::test_fixture::StoredRuntime;
    use crate::services::session_host::herdr_socket_rig_tests::NODE;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use std::io::Write as _;
    use std::sync::Arc;

    const AUTH: &str = "restarted-stop";
    for &surface in surfaces {
        with_cases(|case, _fx, runtime| {
            if surface == "idle" {
                if case.provider != ProviderKind::Codex {
                    return;
                }
                let done = json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-a"}});
                let mut rollout = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&case.path)
                    .unwrap();
                writeln!(rollout, "{done}").unwrap();
            }
            let settlement = tempfile::tempdir().unwrap();
            let _turns = TestConfirmation::new(case.channel.get());
            let configured = [(
                case.channel.get() + u64::from(surface == "held") * 1_000_000,
                NODE,
            )];
            let configured = if surface == "unreadable" {
                &[][..]
            } else {
                &configured[..]
            };
            let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), configured);
            let _relation = match surface {
                "held" => Some(Relation::Unresolved),
                "unreadable" => Some(Relation::NotChild),
                _ => None,
            }
            .map(|relation| force_relation_for_test(case.channel.get(), relation));
            let pool = case.shared.pg_pool.clone().unwrap();
            let channel = case.channel.to_string();
            let agent = format!("agent-{}", case.provider.as_str());
            runtime.block_on(async {
                sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
                    .bind(&agent)
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE sessions SET status = 'turn_active', agent_id = $2, claude_session_id = 'parent', active_turn_nonce = 'turn-nonce', last_heartbeat = NOW() WHERE channel_id = $1")
                    .bind(&channel)
                    .bind(&agent)
                    .execute(&pool)
                    .await
                    .unwrap();
                let stored_field = match surface {
                    "agent" => Some(json!({"ownership": "managed"})),
                    "unreadable" => Some(json!({"future": true})),
                    _ => None,
                };
                if let Some(field) = stored_field {
                    sqlx::query("UPDATE sessions SET hosted_execution = hosted_execution || $2 WHERE channel_id = $1")
                        .bind(&channel)
                        .bind(field)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                let stored = StoredRuntime::at(settlement.path());
                let mut before = stored.restart(case.shared.clone()).await;
                if case.provider == ProviderKind::Claude && matches!(surface, "cancel" | "agent") {
                    use crate::services::discord::dl_turn_finalizer_unix_test_host::native_input_tests::native_receipt_tests::restarted_stop_tests::record_reply;
                    Arc::get_mut(&mut before).unwrap().restart.current_generation = 1;
                    record_reply(&before, case, settlement.path(), &case.record, 0).await;
                } else if surface != "unrecorded" {
                    let recorded = if surface == "previous" { "previous-turn" } else { "turn-nonce" };
                    record_running_turn(case, &before, recorded).await;
                }
                let shared = stored.restart(before).await;
                let registry = Arc::new(HealthRegistry::new());
                if surface != "unserved" {
                    registry
                        .register(case.provider.as_str().into(), shared)
                        .await;
                }
                let find = crate::services::agents::turn::find_agent_turn_session_pg;
                if surface == "unrecorded" {
                    let expected = find(&pool, &agent).await.unwrap().unwrap();
                    let expected = expected.herdr_stop.unwrap();
                    let answer = run_herdr_agent_stop(&registry, &expected).await.unwrap();
                    assert_eq!(answer["outcome"], "host_refused", "{answer}");
                }
                if surface == "stale" {
                    let expected = find(&pool, &agent).await.unwrap().unwrap();
                    let expected = expected.herdr_stop.unwrap();
                    let mut other_execution = expected.clone();
                    other_execution.execution.execution_nonce = "other".into();
                    let mut other_turn = expected;
                    other_turn.turn_nonce = Some("other".into());
                    for expected in [other_execution, other_turn] {
                        let answer = run_herdr_agent_stop(&registry, &expected).await.unwrap();
                        assert_eq!(answer["outcome"], "host_refused", "{answer}");
                    }
                } else {
                    let mut config = crate::config::Config::default();
                    config.server.auth_token = Some(AUTH.into());
                    let app =
                        cancel_route_test_app(config, Some(pool.clone()), Some(registry), "h1");
                    let bearer = format!("Bearer {AUTH}");
                    let headers = [("authorization", bearer.as_str())];
                    let stops = matches!(surface, "cancel" | "agent");
                    let requests = match surface {
                        "cancel" | "unrecorded" | "previous" => vec!["cancel", "agent"],
                        "agent" => vec!["agent", "cancel"],
                        _ => vec!["cancel"],
                    };
                    for request in requests {
                        let (uri, field) = match request {
                            "agent" => (format!("/agents/{agent}/turn/stop"), "status"),
                            _ => (format!("/turns/{channel}/cancel"), "turn_status"),
                        };
                        let (status, answer) =
                            cancel_route_test_post(&app, &uri, &headers, r#"{"force":false}"#)
                                .await;
                        let at = format!("{surface}/{request}: {status} {answer}");
                        if matches!(surface, "unserved" | "unreadable") {
                            assert_eq!(status, axum::http::StatusCode::CONFLICT, "{at}");
                            continue;
                        }
                        let expected = if request == "agent" && !stops {
                            axum::http::StatusCode::CONFLICT
                        } else {
                            axum::http::StatusCode::OK
                        };
                        assert_eq!(status, expected, "{at}");
                        assert_eq!(answer["ok"], stops, "{at}");
                        let state = if stops { "stopping" } else { "refused" };
                        assert_eq!(answer[field], state, "{at}");
                    }
                }
                let row: (String, Option<String>) = sqlx::query_as(
                    "SELECT status, claude_session_id FROM sessions WHERE channel_id = $1",
                )
                .bind(&channel)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(
                    row,
                    ("turn_active".into(), Some("parent".into())),
                    "{surface}"
                );
            });
            let sent = usize::from(matches!(surface, "cancel" | "agent"));
            assert_eq!(case.escapes(), sent, "{surface}");
        });
    }
}
