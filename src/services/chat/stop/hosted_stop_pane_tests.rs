use crate::domain::provider::ProviderKind;
use crate::services::chat::actions::stop::run_slash_stop;
use crate::services::chat::make_shared_data_for_tests_with_storage as make;
use crate::services::chat::stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
use crate::services::chat::stop::codex_stop_delivery_test_support::{Case, Switch};
use crate::services::chat::stop::stop_host::tests::Fixture;
use crate::services::tui_prompt_dedupe as dedupe;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, atomic::Ordering};
fn with_pool(check: impl FnOnce(&sqlx::PgPool, &Path, &tokio::runtime::Runtime)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let db = runtime.block_on(crate::db::test_postgres_db::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    check(&pool, root.path(), &runtime);
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
}

#[test]
fn a_cancelled_turn_is_released_only_once_its_core_session_ended() {
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    with_pool(|pool, root, runtime| {
        for (n, kind) in [(955, HostKind::HerdrCore), (956, HostKind::Rex)] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Codex, n));
            let (core, mut record) = (FakeCore::start(kind), case.record.clone());
            let _hosts = runtime.block_on(core.take_over_stored(pool, &mut record, &[]));
            let (shared, provider, channel) = (&case.shared, &case.provider, case.channel);
            case.token.cancelled.store(true, Ordering::Release);
            crate::services::chat::increment_global_active(shared, "cancelled core fixture");
            for live in [true, false] {
                core.world().sessions[0].live = live;
                let released = runtime.block_on(async {
                    let reply = run_slash_stop(shared, provider, channel, 101).await;
                    reply.finish(shared, provider, channel).await;
                    shared
                        .mailbox(channel)
                        .snapshot()
                        .await
                        .cancel_token
                        .is_none()
                });
                assert_eq!(released, !live, "{kind:?}");
            }
        }
    });
}

#[test]
fn a_finished_hosted_turn_answers_a_stop_once_a_passing_transition_ends() {
    use crate::services::claude_tui::activity::FINAL_HOOK_DURING_STOP;
    use crate::services::session_host::session_fixture_tests::NODE;
    use crate::services::tui_o::turn_mode::TestConfirmation;

    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 860));
        let (shared, provider, channel) = (&case.shared, &case.provider, case.channel);
        case.append_claude_row(json!({
            "type":"system","subtype":"turn_duration","timestamp":chrono::Utc::now(),"sessionId":"parent"
        }));
        case.screen(false);
        let finish = crate::services::chat::mailbox_finish_turn;
        let finished = runtime.block_on(finish(shared, provider, channel));
        assert!(finished.removed_token.is_some());
        let _turns = TestConfirmation::new(channel.get());
        let hosts = crate::config::session_hosts::force_for_test;
        let _hosts = hosts(Some(NODE), &[(channel.get(), NODE)]);
        let _registry = case.rig.register();

        let reply = runtime.block_on(async {
            let transition = shared.session_transition_locks.acquire(channel);
            let transition = transition.await.unwrap();
            let ended = async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                drop(transition);
            };
            tokio::join!(run_slash_stop(shared, provider, channel, 101), ended).0
        });

        assert_eq!(reply.text(), "중지할 활성 턴이 없어요.");
        assert_eq!(case.escapes(), 0);

        *FINAL_HOOK_DURING_STOP.lock().unwrap() = Some(case.owner.logical_key.clone());
        let reply = runtime.block_on(run_slash_stop(shared, provider, channel, 101));
        assert_eq!(reply.text(), "중지할 활성 턴이 없어요.");
        assert_eq!(case.escapes(), 0);
    });
}

#[test]
fn n2a_foreign_provider_binding_cannot_send_a_hosted_stop_key_pg() {
    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 7_193_201));
        let _registry = case.rig.register();
        let stop = runtime.block_on(crate::services::chat::stop::begin_user_stop(
            &case.shared,
            &ProviderKind::Codex,
            case.channel,
            "!stop",
            7,
        ));
        assert!(!matches!(
            stop,
            crate::services::chat::stop::CommandStop::Stop(_)
        ));
        assert_eq!(case.escapes(), 0);
        assert!(!case.token.cancelled.load(Ordering::Acquire));
        let holder = runtime.block_on(crate::services::chat::mailbox_snapshot(
            &case.shared,
            case.channel,
        ));
        assert!(
            holder
                .cancel_token
                .is_some_and(|token| Arc::ptr_eq(&token, &case.token))
        );
    });
}

#[test]
fn claude_stop_escapes_a_foreground_command_past_its_hook_lease() {
    use crate::services::claude_tui::activity;
    use crate::services::claude_tui::hook_server::HookEventKind::PreToolUse;

    with_pool(|pool, root, runtime| {
        for (n, name, background, nested, expected) in [
            (805, "Bash", false, false, 1),
            (820, "Agent", false, false, 1),
            (821, "Agent", true, false, 0),
            (822, "mcp__example__run", false, false, 1),
            (823, "REPL", false, true, 1),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":name,"input":{"run_in_background":background}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            case.screen(!background);
            if nested {
                case.append_claude_row(json!({
                    "type":"user","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"tool_result","tool_use_id":"fg","content":"started"}]}
                }));
            }
            let later = chrono::Duration::seconds(31);
            activity::advance_clock_for_tests(&case.owner.logical_key, later);
            if name == "Bash" || nested {
                case.append_claude_row(json!({
                    "type":"progress","timestamp":chrono::Utc::now() + later,"sessionId":"parent",
                    "parentToolUseID":"fg","data":{"type":"bash_progress","elapsedTimeSeconds":31}
                }));
            }
            let _registry = case.rig.register();
            let reply = runtime.block_on(run_slash_stop(
                &case.shared,
                &case.provider,
                case.channel,
                101,
            ));
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            assert_eq!(case.escapes(), expected, "{name} background={background}");
        }
    });
}

#[test]
fn claude_stop_escapes_a_turn_thinking_past_its_last_record_until_its_stop_hook() {
    use crate::services::claude_tui::activity;
    use crate::services::claude_tui::hook_server::HookEventKind::{Stop, UserPromptSubmit};

    with_pool(|pool, root, runtime| {
        for (n, hooks, idle_secs, expected) in [
            (824, &[UserPromptSubmit][..], 31, 1),
            (825, &[UserPromptSubmit, Stop][..], 31, 0),
            (827, &[][..], 0, 1),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            for hook in hooks {
                activity::deliver_hook_for_tests(&case.owner.logical_key, hook.clone(), None);
            }
            let later = chrono::Duration::seconds(idle_secs);
            activity::advance_clock_for_tests(&case.owner.logical_key, later);
            let _registry = case.rig.register();
            let reply = runtime.block_on(run_slash_stop(
                &case.shared,
                &case.provider,
                case.channel,
                101,
            ));
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            assert_eq!(case.escapes(), expected, "{hooks:?}");
        }
    });
}

#[test]
fn claude_stop_keeps_its_turn_across_records_appended_during_the_host_identity_check() {
    use crate::services::chat::stop::{
        codex_stop_delivery::{HostedDelivery, HostedStop},
        codex_stop_delivery_hook_test_support::AFTER_IDENTITY,
    };
    use crate::services::claude_tui::hook_server::HookEventKind::PreToolUse;
    use std::io::Write;

    type MakeTranscriptRow = fn() -> serde_json::Value;

    let progress = || json!({"type":"progress","timestamp":chrono::Utc::now(),"sessionId":"parent","data":{"type":"bash_progress","elapsedTimeSeconds":4}});
    let ended = || json!({"type":"system","subtype":"turn_duration","timestamp":chrono::Utc::now(),"sessionId":"parent"});
    let next = || json!({"type":"user","uuid":"turn-next","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"role":"user","content":"next"}});
    let cases: [(&str, MakeTranscriptRow, usize); 3] = [
        ("streaming", progress, 1),
        ("ended", ended, 0),
        ("next turn", next, 0),
    ];
    with_pool(|pool, root, runtime| {
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, row, escapes)) in cases.into_iter().enumerate() {
            let case = runtime.block_on(Case::new(
                make,
                pool,
                root,
                ProviderKind::Claude,
                806 + n as u64,
            ));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 15"}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            let _registry = case.rig.register();
            let path = case.path.clone();
            *AFTER_IDENTITY.lock().unwrap() = Some(Box::new(move || {
                let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                writeln!(file, "{}", row()).unwrap();
            }));
            let reply = runtime.block_on(run_slash_stop(
                &case.shared,
                &case.provider,
                case.channel,
                101,
            ));
            let sent = reply.text() == HostedStop::Requested(HostedDelivery::Sent).reply();
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            observed.push((name, case.escapes(), sent));
            expected.push((name, escapes, escapes == 1));
        }
        assert_eq!(observed, expected);
    });
}

fn text_stop(
    case: &Case,
    runtime: &tokio::runtime::Runtime,
) -> crate::services::chat::stop::codex_stop_delivery::HostedStop {
    use crate::services::chat::stop::{CommandStop, begin_user_stop};
    let _registry = case.rig.register();
    let CommandStop::Hosted(stop) = runtime.block_on(begin_user_stop(
        &case.shared,
        &case.provider,
        case.channel,
        "!stop",
        7,
    )) else {
        panic!("expected a hosted stop")
    };
    stop
}

#[test]
fn hosted_text_stop_reaches_the_first_prompt_across_a_thread_reservation_pg() {
    use dedupe::binding_events::{self as events, CauseSource, HookSignal, Proposal};
    use std::fs;

    with_pool(|pool, root, runtime| {
        for (n, replaced) in [(834, true), (835, false)] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            let logical = &case.owner.logical_key;
            let native = uuid::Uuid::new_v4().to_string();
            let path = case.path.with_file_name(format!("{native}.jsonl"));
            fs::write(&path, "").unwrap();
            let binding = dedupe::TuiRuntimeBinding::claude(
                path.display().to_string(),
                Some(native.clone()),
                0,
            );
            let launch = Proposal::for_binding_for_test(
                Some(case.channel.get()),
                logical,
                &binding,
                None,
                CauseSource::Launch,
            )
            .unwrap();
            let payload = json!({"transcript_path":path,"source":"startup"});
            let start = HookSignal::from_payload_for_test("session_start", &payload);
            events::record_source(&Proposal {
                hook: Some(&start),
                ..launch
            })
            .unwrap();
            events::record_pending(&launch).unwrap();
            if replaced {
                fs::rename(&path, path.with_extension("old")).unwrap();
            }
            let user = json!({"type":"user","uuid":"fresh","sessionId":native,"timestamp":chrono::Utc::now(),"message":{"role":"user","content":"next"}});
            fs::write(&path, format!("{user}\n")).unwrap();
            let (dev, ino) =
                crate::services::tui_o::shadow::capture::file_identity(&path.metadata().unwrap());
            let source = events::SourceId {
                session_id: native,
                path,
                dev,
                ino,
            };
            let prompt = HookSignal::from_payload_for_test(
                "user_prompt_submit",
                &json!({"transcript_path":source.path}),
            );
            events::record_verified(
                &Proposal {
                    hook: Some(&prompt),
                    ..launch
                },
                &source,
            )
            .unwrap();
            dedupe::register_tmux_runtime_binding(logical, binding);
            let stop = text_stop(&case, runtime);
            assert_eq!(case.escapes(), usize::from(!replaced), "{stop:?}");
            assert_eq!(stop.observation().delivery == "sent", !replaced);
        }
    });
}

#[test]
fn claude_stop_waits_for_its_submitted_turn_and_never_escapes_a_successor_pg() {
    use crate::services::chat::stop::codex_stop_delivery::{
        HostedDelivery, HostedNotSent, HostedStop,
    };
    use crate::services::claude::hosted_turn::HostedTurnLines;
    use crate::services::claude_tui::hook_server::HookEventKind::PreToolUse;

    with_pool(|pool, root, runtime| {
        for (n, ended, next, keys) in [
            (841, false, false, 1),
            (842, true, false, 0),
            (843, true, true, 0),
            (844, false, false, 1),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.screen(false);
            let stop = text_stop(&case, runtime);
            assert_eq!(
                stop,
                HostedStop::Requested(HostedDelivery::NotSent(HostedNotSent::Idle))
            );
            assert_eq!(case.escapes(), 0);
            if ended {
                case.append_claude_row(json!({"type":"system","subtype":"turn_duration","sessionId":"parent","timestamp":chrono::Utc::now()}));
            }
            if next {
                case.append_claude_row(json!({"type":"user","uuid":"turn-b","sessionId":"parent","timestamp":chrono::Utc::now(),"message":{"role":"user","content":"next"}}));
            }
            let delayed_working = n == 844;
            if !delayed_working && (!ended || next) {
                case.append_claude_row(json!({
                    "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                        {"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}
                    ]}
                }));
                case.claude_tool_hook(PreToolUse, "fg");
                case.append_claude_row(json!({
                    "type":"user","uuid":"note","origin":{"kind":"task-notification"},
                    "sessionId":"parent","timestamp":chrono::Utc::now(),
                    "message":{"role":"user","content":"background result"}
                }));
            }
            let state = case.token.hosted_interrupt_state().unwrap();
            let install = case.rig.thread_installer();
            let root = root.to_owned();
            let rows = std::fs::read_to_string(&case.path).unwrap();
            let live = state.clone();
            let binding_root = root.clone();
            runtime.block_on(async move {
                tokio::task::spawn_blocking(move || {
                    let _root = TestBindingRoot::enter(Some(&root));
                    install();
                    let (sender, _rx) = std::sync::mpsc::channel();
                    let mut turn = HostedTurnLines::default();
                    for (index, line) in rows.lines().enumerate() {
                        turn.process_live(line, &sender, &state, index as u64 + 1);
                    }
                })
                .await
                .unwrap();
            });
            if delayed_working {
                assert_eq!(case.escapes(), 0);
                case.screen(true);
                let install = case.rig.thread_installer();
                runtime.block_on(async move {
                    tokio::task::spawn_blocking(move || {
                        let _root = TestBindingRoot::enter(Some(&binding_root));
                        install();
                        live.retry_on_activity(|id| id == "turn-a");
                        live.retry_on_activity(|_| true);
                    })
                    .await
                    .unwrap();
                });
            }
            assert_eq!(case.escapes(), keys, "case {n} after activity");
            let _ = text_stop(&case, runtime);
            assert_eq!(case.escapes(), keys, "case {n} after repeated stop");
        }
    });
}

#[test]
fn hosted_text_stop_escapes_streaming_without_recognizable_foreground_chrome() {
    use crate::services::chat::stop::codex_stop_delivery::{
        HostedDelivery, HostedNotSent, HostedStop,
    };
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::{PreToolUse, Stop};
    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

    with_pool(|pool, root, runtime| {
        for (n, state, keys) in [
            (826, TuiTurnState::Streaming, 1),
            (829, TuiTurnState::Idle, 0),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            activity::advance_clock_for_tests(
                &case.owner.logical_key,
                chrono::Duration::seconds(31),
            );
            let snapshot = activity::observe_for_stop(&case.owner.logical_key, None);
            assert_eq!(snapshot.foreground, Foreground::Tool);
            if state == TuiTurnState::Idle {
                case.append_claude_row(json!({
                    "type":"system","subtype":"turn_duration","sessionId":"parent"
                }));
                activity::deliver_hook_for_tests(&case.owner.logical_key, Stop, None);
                assert_eq!(
                    activity::observe_for_stop(&case.owner.logical_key, None).foreground,
                    Foreground::Idle
                );
            }
            assert_eq!(observe_claude_jsonl_turn_state(&case.path), state);
            let stop = text_stop(&case, runtime);
            assert_eq!(
                stop.reply(),
                if keys == 1 {
                    HostedStop::Requested(HostedDelivery::Sent).reply()
                } else {
                    HostedStop::Requested(HostedDelivery::NotSent(HostedNotSent::Idle)).reply()
                },
                "case {n}"
            );
            assert_eq!(case.escapes(), keys, "case {n}");
        }
    });
}

#[test]
fn hosted_text_stop_rejects_finished_or_unwitnessed_foreground() {
    use crate::services::chat::stop::codex_stop_delivery::{
        HostedDelivery, HostedNotSent, HostedStop,
    };
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::{
        PostToolUse, PreToolUse, Stop, UserPromptSubmit,
    };

    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

    with_pool(|pool, root, runtime| {
        for (n, mode) in [
            (830, "post-before-result"),
            (831, "orphan"),
            (832, "stop-recent"),
            (833, "stop-expired"),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.screen(false);
            let session = &case.owner.logical_key;
            if matches!(mode, "stop-recent" | "stop-expired") {
                activity::deliver_hook_for_tests(session, UserPromptSubmit, None);
                case.append_claude_row(json!({
                    "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"text","text":"Still drafting"}]}
                }));
                assert_eq!(
                    activity::observe(session).foreground,
                    Foreground::Generating
                );
                activity::deliver_hook_for_tests(session, Stop, None);
                case.append_claude_row(json!({"type":"mode","sessionId":"parent"}));
                if mode == "stop-expired" {
                    activity::advance_clock_for_tests(session, chrono::Duration::seconds(3));
                }
            } else {
                case.append_claude_row(json!({
                    "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}]}
                }));
                if mode == "post-before-result" {
                    case.claude_tool_hook(PreToolUse, "fg");
                    assert_eq!(
                        activity::observe_for_stop(session, None).foreground,
                        Foreground::Tool
                    );
                }
                activity::advance_clock_for_tests(session, chrono::Duration::seconds(31));
                if mode == "post-before-result" {
                    case.claude_tool_hook(PostToolUse, "fg");
                }
            }
            assert_eq!(
                observe_claude_jsonl_turn_state(&case.path),
                TuiTurnState::Streaming,
                "{mode}"
            );
            assert_eq!(
                activity::observe_for_stop(session, None).foreground,
                Foreground::Unknown,
                "{mode}"
            );
            let mut events = case.shared.turn_completion_events.subscribe();
            let stop = text_stop(&case, runtime);
            assert_eq!(
                stop.reply(),
                HostedStop::Requested(HostedDelivery::NotSent(HostedNotSent::Idle)).reply(),
                "{mode}"
            );
            assert_ne!(text_stop(&case, runtime).observation().delivery, "sent");
            assert_eq!(case.escapes(), 0, "{mode}");
            assert!(!case.token.cancelled.load(Ordering::Acquire));
            assert!(events.try_recv().is_err());
            let holder = runtime.block_on(crate::services::chat::mailbox_snapshot(
                &case.shared,
                case.channel,
            ));
            assert!(
                holder
                    .cancel_token
                    .is_some_and(|token| Arc::ptr_eq(&token, &case.token))
            );
        }
    });
}
