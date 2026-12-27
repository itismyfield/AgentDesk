use super::*;
use crate::services::discord::krx_session_host_test_host::herdr_termination_rig::SINGLE_PANE_TERMINATION;
use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};

const OLD_PANE: &str = "w0-1";

#[test]
fn a_missing_idle_front_launches_a_fresh_execution_and_delivers_once_pg() {
    repaired_front_delivers_once(ProviderKind::Claude, Entry::Missing);
}

#[test]
fn lone_shell_bound_pane_retires_and_delivers_person_input_once_pg() {
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        repaired_front_delivers_once(provider, Entry::Discord);
    }
}

#[test]
fn lone_shell_imessage_delivers_once_pg() {
    for provider in [ProviderKind::Codex, ProviderKind::Claude] {
        repaired_front_delivers_once(provider, Entry::Imessage);
    }
}

#[test]
fn lone_shell_unreleased_hold_preserves_input_pg() {
    repaired_front_delivers_once(ProviderKind::Codex, Entry::BlockedHold);
}

#[test]
fn a_restarted_codex_input_receives_its_first_stop_pg() {
    repaired_front_delivers_once(ProviderKind::Codex, Entry::Restarted);
}

#[test]
fn a_restarted_codex_thread_input_receives_its_first_stop_pg() {
    repaired_front_delivers_once(ProviderKind::Codex, Entry::RestartedThread);
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Missing,
    Discord,
    Imessage,
    BlockedHold,
    Restarted,
    RestartedThread,
}

async fn stored_turn(shared: &SharedData, pool: &PgPool) -> String {
    let recorded: (Option<String>, Option<Value>) = sqlx::query_as(
        "SELECT active_turn_nonce, hosted_execution FROM sessions WHERE channel_id=$1",
    )
    .bind(CHANNEL.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let owners = shared.restart.native_channel_owners.get().unwrap();
    let owner = owners.channel(CHANNEL).await.unwrap();
    let store = owner.lock().await;
    let attempts: Vec<_> = store
        .settlement()
        .attempts()
        .map(|(_, input)| {
            let held = input.attribution.as_ref();
            let episode = held.and_then(|held| held.owning_episode.as_ref());
            (
                input.phase.name(),
                episode.map(|episode| episode.turn_nonce.clone()),
                held.map(|held| json!(held.key.attempt.target)),
            )
        })
        .collect();
    format!("session={recorded:?} attempts={attempts:?}")
}

fn stop_after_restart(fx: &Fixture, intake: Intake, original: tokio::runtime::Runtime) {
    use crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE;
    use discord::runtime_bootstrap::test_fixture::StoredRuntime;
    use discord::turn_stop::codex_stop_delivery::{HerdrDelivery, HerdrStop};
    use discord::turn_stop::codex_stop_delivery_test_support::capture_stop_events;
    use discord::turn_stop::{CommandStop, judged_stop::begin_slash_stop};

    let config = crate::config_live_reload::current().unwrap();
    let boot = cutover::boot_snapshot().unwrap();
    let events = crate::services::tui_prompt_dedupe::binding_events::test_root();
    let install = fx.rig.thread_installer(NODE, KEY, SESSION);
    let running = fx.rt.block_on(stored_turn(&intake.shared, &fx.pool));
    eprintln!("before restart: {running}");
    let previous = Arc::downgrade(&intake.shared);
    drop(intake);
    drop(original);
    let before = fx.rig.sends().len();
    let guards = move || {
        (
            test_override::force_boot(boot.clone()),
            crate::config::session_hosts::force_config_for_test(&config),
        )
    };
    let _here = guards();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            install();
            crate::services::tui_prompt_dedupe::binding_events::set_test_root(events.as_deref());
            HERDR_CANCEL_OVERRIDE.set(Some(true));
            WORKER_GUARDS.with(|held| held.borrow_mut().push(Box::new(guards())));
        })
        .on_thread_stop(|| WORKER_GUARDS.with(|held| held.borrow_mut().clear()))
        .build()
        .unwrap();
    runtime.block_on(async {
        crate::test_support::wait::poll_within(
            async || match previous.strong_count() {
                0 => Ok(()),
                held => Err(format!("{held} references")),
            },
            LIMIT,
            "the stopped server releases its state",
        )
        .await
        .unwrap();
        let root = discord::runtime_store::agentdesk_root().unwrap();
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
        let next = Arc::get_mut(&mut shared).unwrap();
        next.provider = ProviderKind::Codex;
        next.token_hash = TOKEN.into();
        StoredRuntime::at(&root).attach(&shared);
        let booting = shared.clone();
        tokio::task::spawn_blocking(move || {
            discord::recovery_engine::herdr_reader::reconnect_restarted_herdr_forced(
                &booting,
                &ProviderKind::Codex,
            );
        })
        .await
        .unwrap();
        discord::turn_finalizer::active_supply::resume_at_boot(shared.clone(), CHANNEL);
        let restored = stored_turn(&shared, &fx.pool).await;
        eprintln!("after restart: {restored}");
        let (logs, _capture) = capture_stop_events();
        let channel = ChannelId::new(CHANNEL);
        let (stop, _) = begin_slash_stop(&shared, &ProviderKind::Codex, channel).await;
        let sent = matches!(
            stop,
            CommandStop::Herdr(HerdrStop::Requested(HerdrDelivery::Sent))
        );
        let sends = fx.rig.sends()[before..].to_vec();
        let once = matches!(sends.as_slice(), [send]
            if send["keys"] == json!(["esc"]) || send["keys"] == json!(["escape"]));
        assert!(
            sent && once,
            "sends={sends:?} {restored} logs={:?}",
            logs.lock().unwrap()
        );
    });
}

async fn imessage_front(intake: &Intake) -> OwnerFront {
    use discord::queue_io::input_owner::{admission, start};
    let turn = format!("discord:{CHANNEL}:{MESSAGE}");
    let mut context = start::HeadlessProvenance {
        owner: (7, "imessage"),
        source: Some("imessage"),
        metadata: Some(json!({"human_input":{"origin_id":"lone-shell"}})),
        channel_hint: None,
        dm: None,
    }
    .json(&turn);
    let mailbox = &intake.mailbox;
    let (item, ticket) = start::original(mailbox, (&turn, CHANNEL, INPUT), &mut context)
        .await
        .unwrap();
    assert!(matches!(
        admission::admit_with_context(mailbox, &item, ticket, context).await,
        OwnerAdmission::Accepted(_)
    ));
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap()
}

fn bound_source(fx: &mut Fixture, codex: bool) -> (PathBuf, Option<[Guard; 3]>, String, Started) {
    let codex_home = fx.cwd.path().canonicalize().unwrap().join("codex-home");
    let codex_env = codex.then(|| fx.codex_env(&codex_home));
    let (old_nonce, previous) = if codex {
        codex_bound(fx, &codex_home)
    } else {
        reconnect::launch(fx, &Arc::new(Launcher::default()))
    };
    (codex_home, codex_env, old_nonce, previous)
}

fn repaired_front_delivers_once(provider: ProviderKind, entry: Entry) {
    let lone_shell = entry != Entry::Missing;
    let codex = provider == ProviderKind::Codex;
    let restarts = matches!(entry, Entry::Restarted | Entry::RestartedThread);
    let thread = (entry == Entry::RestartedThread).then_some((CHANNEL + 100, true));
    let mut fx = Fixture::new("missing-fresh-delivery", None);
    let (codex_home, _codex_env, old_nonce, previous) = bound_source(&mut fx, codex);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = discord::router::intake_gate::busy_inject::test_support::open_gate(CHANNEL);
    let original_runtime;
    let mut intake = if codex {
        Intake::with_launch(
            &fx,
            &previous,
            ExpectedPin::Verified,
            Arc::default(),
            (false, thread),
            Default::default(),
        )
    } else {
        Intake::new(&fx, &previous)
    };
    if !codex {
        let path = crate::config::resolved_config_path();
        assert!(path.starts_with(fx.cwd.path()));
        let mut yaml: serde_yaml::Value =
            serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let channel = &mut yaml["agents"][0]["channels"]["claude"];
        channel["reasoning_effort"] = "low".into();
        channel["model"] = "haiku".into();
        std::fs::write(&path, serde_yaml::to_string(&yaml).unwrap()).unwrap();
        let reload = crate::config_live_reload::reload_from_path(&path);
        assert!(
            matches!(
                reload,
                crate::config_live_reload::ReloadOutcome::Applied { .. }
            ),
            "{reload:?}"
        );
    }
    let _writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
    original_runtime = recording_runtime(&mut intake, &fx, true);
    let _turns = restarts.then(|| {
        use crate::krx_session_host_tests::herdr_terminate_real_tests::serve_api;
        let registry = Arc::new(discord::health::HealthRegistry::new());
        let api = serve_api(registry, fx.pool.clone());
        let port = intake.runtime.block_on(api).port();
        discord::internal_api::init(port, Some(fx.pool.clone()));
        crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL)
    });
    let _hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(
        "http://127.0.0.1:1".into(),
    );
    fx.rig.answer(
        "ping",
        json!({"type":"pong","version":"0.9.3","protocol":22}),
    );
    fx.rig.answer("workspace.create",json!({"type":"workspace_created","root_pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":0,"cwd":fx.cwd.path()}}));
    if lone_shell {
        set_lone_shell(&fx);
    } else {
        fx.rig.show_panes(&[]);
        fx.rig.answer("pane.process_info", json!({"type":"ok"}));
    }
    let front = intake.runtime.block_on(async {
        intake
            .shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&ChannelId::new(CHANNEL))
            .unwrap()
            .session_id = None;
        if entry == Entry::Imessage {
            imessage_front(&intake).await
        } else {
            intake.front().await
        }
    });
    if !codex {
        seed_resume_cursor(fx._root.path(), &previous);
    }
    let before = fx.rig.sends().len();
    if entry == Entry::BlockedHold {
        let path = crate::services::herdr_launch::retired_durability_tests::hold_path(&old_nonce);
        std::fs::create_dir_all(&path).unwrap();
        let original = front.1.clone();
        let state = intake.runtime.block_on(async {
            let _rest = test_rest::install(intake._api.http.clone());
            let start = dispatch::start_idle_for_test(
                intake.shared.clone(),
                ChannelId::new(CHANNEL),
                front,
            );
            let _ = tokio::time::timeout(LIMIT, start).await.unwrap();
            intake
                .mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap()
        });
        assert_eq!(fx.row(), Some(HostedState::Retired));
        assert_eq!(fx.rig.sends().len(), before);
        assert!(
            state["items"] == json!([original])
                || state["retained_inputs"][0]["input"]["original"] == json!(original),
            "{state}"
        );
        assert!(
            !intake
                ._api
                .take()
                .iter()
                .any(|call| call.contains("이 입력을 폐기했습니다"))
        );
        drop(intake);
        drop(original_runtime);
        return;
    }
    let (command_sent, command_seen) = std::sync::mpsc::channel();
    let (continue_create, create_ready) = std::sync::mpsc::channel();
    let mut captured = false;
    fx.rig.on_send(move |_| {
        if !captured {
            captured = true;
            command_sent.send(()).unwrap();
            crate::test_support::wait::recv_within(&create_ready, LIMIT);
        }
    });
    let mut events = fx.ingress.state.subscribe();
    let handle = intake.runtime.handle().clone();
    let shared = intake.shared.clone();
    let install = fx.rig.thread_installer_with_launch(NODE, KEY, SESSION);
    let config = crate::config_live_reload::current().unwrap();
    let boot = cutover::boot_snapshot().expect("the managed writer's adopted boot snapshot");
    let root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    let http = intake._api.http.clone();
    {
        let caller = std::thread::spawn(move || {
            install();
            crate::services::tui_prompt_dedupe::binding_events::set_test_root(root.as_deref());
            let _boot = test_override::force_boot(boot);
            let _config = crate::config::session_hosts::force_config_for_test(&config);
            let _admission = open_admission();
            let _writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
            handle.block_on(async {
                if entry == Entry::Imessage {
                    let _rest = test_rest::install(http);
                    let start =
                        dispatch::start_idle_for_test(shared, ChannelId::new(CHANNEL), front);
                    return tokio::time::timeout(LIMIT, start).await.unwrap();
                }
                let (entered, resume) =
                    discord::router::intake_dispatch::after_upload_take(ChannelId::new(CHANNEL))
                        .await
                        .pause();
                let start = dispatch::start_idle_for_test(shared, ChannelId::new(CHANNEL), front);
                let recording = async {
                    tokio::time::timeout(LIMIT, entered).await.unwrap().unwrap();
                    let guard = test_rest::install(http);
                    resume.send(()).unwrap();
                    guard
                };
                let (result, _rest) = tokio::join!(tokio::time::timeout(LIMIT, start), recording);
                result.unwrap()
            })
        });
        let pending = fx
            .rt
            .block_on(async {
                tokio::time::timeout(LIMIT, async {
                    loop {
                        let raw: Value = sqlx::query_scalar(
                            "SELECT hosted_execution FROM sessions WHERE channel_id=$1",
                        )
                        .bind(CHANNEL.to_string())
                        .fetch_one(&fx.pool)
                        .await
                        .unwrap();
                        if let HostedRecord::Known(record) = HostedRecord::decode(Some(&raw))
                            && record.state == HostedState::Pending
                            && record.execution_nonce != old_nonce
                        {
                            break record;
                        }
                        assert!(
                            !caller.is_finished(),
                            "fresh launch ended before Pending placement"
                        );
                        tokio::task::yield_now().await;
                    }
                })
                .await
            })
            .expect("the repaired input reaches production create");
        let context = crate::services::tui_prompt_dedupe::binding_context::execution_context(
            provider.as_str(),
            &pending.execution_nonce,
        )
        .unwrap();
        let context_path = crate::services::tui_prompt_dedupe::binding_context::context_path(
            provider.as_str(),
            &pending.execution_nonce,
        )
        .unwrap();
        crate::test_support::wait::recv_within(&command_seen, LIMIT);
        fx.rig.run_provider(&context_path, false);
        fx.rig.exists(PROVIDER, true);
        fx.rig.foreground(&[PROVIDER]);
        fx.rig.show_panes(if lone_shell {
            &[OLD_PANE, PANE]
        } else {
            &[PANE]
        });
        continue_create.send(()).unwrap();
        fx.rt.block_on(async {
            tokio::time::timeout(LIMIT, async {
                loop {
                    let raw: Value = sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
                        .bind(CHANNEL.to_string()).fetch_one(&fx.pool).await.unwrap();
                    if matches!(HostedRecord::decode(Some(&raw)), HostedRecord::Known(record)
                        if record.execution_nonce == pending.execution_nonce && record.location.is_some()) {
                        break;
                    }
                    assert!(!caller.is_finished(), "create ended before its location was recorded");
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
        });
        if codex {
            assert!(context.expected_native_session_id.is_none());
            assert!(context.resume_start.is_none());
            assert_prompt_reached_new_pane(&fx, &caller, before);
            answer_codex(&fx, &codex_home, &context_path, !restarts);
        } else {
            let session = context.expected_native_session_id.unwrap();
            let ext = crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT;
            let launch = session_host::session_temp_path(&context.tmux_session, ext);
            let script = std::fs::read_to_string(launch).unwrap();
            assert!(script.contains("'--model' 'haiku'"));
            assert!(script.contains("'--effort' 'low'"));
            let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
                fx.cwd.path(),
                &session,
                fx.home().as_deref(),
            )
            .unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if !path.exists() {
                std::fs::write(&path, b"").unwrap();
            }
            let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
                (name == "AGENTDESK_BINDING_CONTEXT").then(|| context_path.clone().into_os_string())
            })
            .encode()
            .unwrap();
            let started = Started {
                session,
                path,
                envelope,
            };
            let source = if started.session == previous.session {
                "resume"
            } else {
                "startup"
            };
            assert_eq!(started.hook(&fx,"SessionStart",&json!({"session_id":started.session,"transcript_path":started.path,"source":source})),202);
            while let Ok(event) = events.try_recv() {
                crate::services::claude_tui::hook_server::publish_hook_event_for_tests(event);
            }
            assert_prompt_reached_new_pane(&fx, &caller, before);
            fx.finished.store(false, Ordering::SeqCst);
            fx.answer_after(&started, before + 1);
            while let Ok(event) = events.try_recv() {
                crate::services::claude_tui::hook_server::publish_hook_event_for_tests(event);
            }
        }
        assert_eq!(
            crate::test_support::wait::join_within(caller, LIMIT),
            Ok(())
        );
        fx.rt.block_on(crate::test_support::wait::await_within(
            async {
                loop {
                    let raw: Value = sqlx::query_scalar(
                        "SELECT hosted_execution FROM sessions WHERE channel_id=$1",
                    )
                    .bind(CHANNEL.to_string())
                    .fetch_one(&fx.pool)
                    .await
                    .unwrap();
                    if matches!(HostedRecord::decode(Some(&raw)), HostedRecord::Known(record)
                        if record.state == HostedState::Bound
                            && record.execution_nonce == pending.execution_nonce
                            && record.location.as_ref().is_some_and(|location| location.pane_id == PANE))
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                if restarts {
                    return;
                }
                loop {
                    let state = intake.mailbox.v2_request(|slot| slot.as_ref().unwrap().json()).await.unwrap();
                    if state["retained_inputs"] == json!([]) {
                        assert_eq!(state["items"], json!([]));
                        assert!(state["head_injection"].is_null());
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            },
            LIMIT,
        ));
    }
    if restarts {
        return stop_after_restart(&fx, intake, original_runtime);
    }
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), before + 3, "{provider:?}");
    assert!(sends[before..].iter().all(|send| send["pane_id"] == PANE));
    assert!(
        !fx.rig
            .requests()
            .iter()
            .any(|request| request["method"] == SINGLE_PANE_TERMINATION
                && request["params"]["pane_id"] == OLD_PANE)
    );
    assert!(sends[before + 1]["text"].as_str().unwrap().contains(INPUT));
    assert_eq!(sends[before + 2]["keys"], json!(["enter"]));
    assert!(
        !intake
            ._api
            .take()
            .iter()
            .any(|call| call.contains("이 입력을 폐기했습니다")
                || call.contains("owner_start_failed"))
    );
    drop(intake);
    drop(original_runtime);
}

fn set_lone_shell(fx: &Fixture) {
    fx.rt.block_on(async {
        sqlx::query(
            "UPDATE sessions SET hosted_execution=jsonb_set(hosted_execution,
                    '{location,pane_id}', to_jsonb($1::text)) WHERE channel_id=$2",
        )
        .bind(OLD_PANE)
        .bind(CHANNEL.to_string())
        .execute(&fx.pool)
        .await
        .unwrap();
    });
    fx.rig.show_panes(&[OLD_PANE]);
    fx.rig.exists(PROVIDER, false);
    fx.rig.answer(
        "pane.process_info",
        json!({
            "type":"pane_process_info", "process_info":{
                "pane_id":OLD_PANE,"shell_pid":SHELL,"foreground_process_group_id":SHELL,
                "foreground_processes":[{"pid":SHELL}]
            }
        }),
    );
    let HostedRecord::Known(record) = fx.record() else {
        panic!("the old execution must still be recorded");
    };
    assert_eq!(record.state, HostedState::Bound);
    let view = herdr_endpoints().view(&record).unwrap();
    assert!(matches!(view.read_execution(), PaneReading::Present {
        root, provider: PaneProvider::Exited
    } if &root == &record.expected.as_ref().unwrap().root));
}

fn codex_bound(fx: &mut Fixture, home: &Path) -> (String, Started) {
    fx.owner.provider = "codex".into();
    fx.owner.logical_key =
        ProviderKind::Codex.build_tmux_session_name("p9b3b-missing-fresh-delivery");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let location = HostedLocation {
        host: "herdr".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: fx.rig.socket().display().to_string(),
        named_session: SESSION.into(),
        pane_id: PANE.into(),
    };
    let mut expected = fx.rig.expected(&nonce);
    expected.binding_provider = "codex".into();
    let mut record = pending_on(&fx.owner, &nonce, Some(location), Some(expected));
    record.state = HostedState::Bound;
    record.source_ref.provider = "codex".into();
    let (session, path) = codex_rollout(fx, home);
    record.source_ref.initial_source = Some(format!("{session}:{}", path.display()));
    fx.rt.block_on(async {
        sqlx::query("UPDATE sessions SET provider='codex', session_key=$1, hosted_execution=$2 WHERE channel_id=$3")
            .bind(format!("codex/{TOKEN}/{NODE}:{}", fx.logical()))
            .bind(serde_json::to_value(record).unwrap())
            .bind(CHANNEL.to_string())
            .execute(&fx.pool)
            .await
            .unwrap();
    });
    std::fs::write(
        session_host::session_temp_path(fx.logical(), "host_kind"),
        "herdr",
    )
    .unwrap();
    fx.rig.run_provider(&fx.rig.context(&nonce), false);
    fx.rig.show_panes(&[PANE]);
    fx.rig.answer("pane.read", json!({"type":"pane_read","read":{
        "pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped",
        "format":"text","text":"earlier output\n\n›\n\n  gpt-5.5 xhigh · /fixture/workspace","revision":3,"truncated":false
    }}));
    (
        nonce,
        Started {
            session,
            path,
            envelope: String::new(),
        },
    )
}

fn codex_rollout(fx: &Fixture, home: &Path) -> (String, PathBuf) {
    let session = uuid::Uuid::new_v4().to_string();
    let path = home.join(format!(
        "sessions/2026/10/07/rollout-2026-10-07T07-00-00-{session}.jsonl"
    ));
    append(
        &path,
        &[
            json!({"timestamp":"2026-10-07T07:00:00.000Z","type":"session_meta",
        "payload":{"id":session,"session_id":session,"cwd":fx.cwd.path().canonicalize().unwrap(),
        "originator":"codex-tui","cli_version":"0.160.0","source":"cli"}}),
        ],
    );
    (session, path)
}

fn assert_prompt_reached_new_pane<T>(
    fx: &Fixture,
    caller: &std::thread::JoinHandle<T>,
    before: usize,
) {
    fx.rt.block_on(async {
        tokio::time::timeout(LIMIT, async {
            while fx.rig.sends().len() < before + 3 {
                assert!(
                    !caller.is_finished(),
                    "input ended before the new pane received it"
                );
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    });
}

fn answer_codex(fx: &Fixture, home: &Path, context: &Path, finish: bool) {
    let (session, path) = codex_rollout(fx, home);
    let envelope = HookBindingEnvelope::capture_from_env("codex", |name| {
        (name == "AGENTDESK_BINDING_CONTEXT").then(|| context.as_os_str().to_owned())
    })
    .encode()
    .unwrap();
    let payload = json!({"session_id":session, "source":"startup", "hook_event_name":"SessionStart",
        "cwd":fx.cwd.path().canonicalize().unwrap(), "transcript_path":path});
    let uri = format!("/hooks/codex/SessionStart?session_id={session}");
    assert_eq!(
        fx.ingress
            .send_envelope(&uri, &payload, None, Some(&envelope))
            .0,
        202
    );
    let pasted = fx
        .rig
        .sends()
        .iter()
        .rev()
        .find_map(|send| send["text"].as_str().map(str::to_owned))
        .expect("the prompt was pasted into the new pane");
    let prompt = pasted
        .strip_prefix("\u{1b}[200~")
        .and_then(|text| text.strip_suffix("\u{1b}[201~"))
        .unwrap_or(&pasted);
    append(
        &path,
        &[
            json!({"type":"event_msg","timestamp":chrono::Utc::now(),
            "payload":{"type":"task_started","turn_id":"t1"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":prompt}],
            "internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ],
    );
    if !finish {
        return;
    }
    append(
        &path,
        &[
            json!({"type":"response_item","timestamp":"2026-10-07T07:00:01.000Z","payload":{
            "type":"message","role":"assistant","id":"msg_t1","content":[{"type":"output_text","text":"done"}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"done"}}),
        ],
    );
}

#[test]
fn rowless_writer_health_distinguishes_active_idle_and_stopped_pg() {
    use discord::health::{HealthRegistry, build_health_snapshot};

    async fn detail(registry: &HealthRegistry) -> Value {
        let snapshot = serde_json::to_value(build_health_snapshot(registry).await).unwrap();
        snapshot["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["channel_id"] == CHANNEL)
            .unwrap()
            .clone()
    }

    let mut observed = Vec::new();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let mut fx = Fixture::new("missing-fresh-delivery", None);
        let codex = provider == ProviderKind::Codex;
        let (_, _env, _, started) = bound_source(&mut fx, codex);
        let _registry = fx.rig.registry_on_this_thread();
        let _admission = open_admission();
        let intake = if codex {
            Intake::with_expected_pin(&fx, &started, ExpectedPin::Verified)
        } else {
            Intake::new(&fx, &started)
        };
        intake.runtime.block_on(async {
            let registry = HealthRegistry::new();
            registry
                .register(provider.as_str().into(), intake.shared.clone())
                .await;
            assert!(cutover::owns_output(CHANNEL) && host::channel_accepts(CHANNEL));
            let idle = detail(&registry).await;
            assert_eq!(idle["relay_health"]["delivery_active"], false);
            discord::host_teardown_gate::test_support::nameless_turn(
                &intake.shared,
                ChannelId::new(CHANNEL),
            )
            .await;
            let active = detail(&registry).await;
            intake.writer_gate.uncertain_for_test();
            let stopped = detail(&registry).await;
            intake.writer_gate.acquired();
            assert_eq!(stopped["relay_stall_state"], "orphan_pending_token");
            observed.push((provider, active["relay_stall_state"].clone()));
        });
    }
    assert_eq!(
        observed,
        [
            (ProviderKind::Claude, json!("active_foreground_stream")),
            (ProviderKind::Codex, json!("active_foreground_stream")),
        ]
    );
}
