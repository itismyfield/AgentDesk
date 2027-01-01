use super::*;
use crate::services::chat::admin_host_guard::tests::Recorder;

#[tokio::test(flavor = "current_thread")]
async fn codex_steer_echo_stops_when_the_channel_registry_expires() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let api = Recorder::start().await;
    let _rest = crate::services::chat::state::test_rest::install(api.http.clone());
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    let runtime = Arc::get_mut(&mut shared).unwrap();
    runtime.provider = crate::domain::provider::ProviderKind::Codex;
    runtime.health_registry = Arc::downgrade(&registry);
    let channel = ChannelId::new(5_704_119);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    let mut prompt = local_control_prompt("codex-5704-echo", "first echo", "echo-5704");
    prompt.provider = "codex".into();
    synthetic_start_wiring::post_steer_echo(&shared, &prompt, channel).await;
    assert!(!api.take().iter().any(|call| call.starts_with("POST ")));
    registry.register("codex".into(), shared.clone()).await;
    synthetic_start_wiring::post_steer_echo(&shared, &prompt, channel).await;
    assert!(
        api.take()
            .iter()
            .any(|call| call.starts_with("POST ") && call.contains("first echo"))
    );
    drop(registry);
    prompt.prompt = "later echo".into();
    synthetic_start_wiring::post_steer_echo(&shared, &prompt, channel).await;
    assert!(!api.take().iter().any(|call| call.starts_with("POST ")));
}

#[tokio::test(flavor = "current_thread")]
async fn codex_notice_after_admission_creates_no_second_turn() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _writer = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let api = Recorder::start().await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().health_registry = std::sync::Arc::downgrade(&registry);
    let channel = ChannelId::new(5_704_111);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("codex".into(), shared.clone()).await;
    let _rest = crate::services::chat::state::test_rest::install(api.http.clone());
    let mut prompt = local_control_prompt("codex-5704-notice", "notice-only prompt", "row-5704");
    prompt.provider = "codex".into();
    let decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
    let observation = task_notification_prompt::observe(&prompt, channel, decision.injected_class);
    synthetic_start_wiring::post_passive_prompt_notice(
        &shared,
        &prompt,
        channel,
        &decision,
        observation.as_ref(),
    )
    .await;
    let writes: Vec<_> = api
        .take()
        .into_iter()
        .filter(|call| !call.starts_with("GET "))
        .collect();
    let [post] = writes.as_slice() else {
        panic!("expected exactly one Codex notice: {writes:?}");
    };
    assert!(post.starts_with(&format!("POST /api/v10/channels/{channel}/messages ")));
    assert!(post.contains("notice-only prompt"));
    assert!(
        crate::services::chat::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn codex_command_finished_after_its_turn_posts_one_card_pg() {
    use super::codex_idle_rollout::BackgroundCards;
    use crate::services::tui_prompt_dedupe as dedupe;
    use dedupe::binding_context::PreparedIncarnation;
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;

    const CHANNEL: u64 = 10_907_026;
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _writer = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let _hosts = crate::config::session_hosts::force_for_test(None, &[(CHANNEL, "test-node")]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let api = Recorder::start().await;
    let shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool));
    let _rest = crate::services::chat::state::test_rest::install(api.http.clone());

    let now = chrono::Utc::now().timestamp_millis();
    let turn = |kind: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":"one"}});
    let command = |id: &str, script: &str, completed: i64, code: i64, output: &str| {
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one",
            "started_at_ms":completed - 7_000,"completed_at_ms":completed,
            "item":{"type":"CommandExecution","id":id,"command":["/bin/bash","-lc",script],
                "status":"completed","exit_code":code,"aggregated_output":output}}})
    };
    let mut rows = vec![
        turn("task_started"),
        command("call_inside", "cargo check", now, 0, "INSIDE_DONE\n"),
        turn("task_complete"),
        command("call_prior", "cargo doc", now, 0, "PRIOR_DONE\n"),
    ];
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout.jsonl");
    let write = |rows: &[serde_json::Value]| {
        let lines: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(&rollout, lines).unwrap();
    };
    write(&rows);
    let name = "codex-10907-background-card";
    let nonce = format!("{CHANNEL:032x}");
    let resumed_at = std::fs::metadata(&rollout).unwrap();
    let launch = json!({"schema":1,"provider":"codex","created_at":chrono::Utc::now(),
        "execution_nonce":nonce,"tmux_session":name,"channel_id":CHANNEL,
        "owner_runtime_root":crate::services::session_host::current_tmux_owner_marker(),
        "expected_native_session_id":"codex-10907","launch_mode":"resume",
        "resume_start":{"operation":"resume-10907","path":rollout,"dev":resumed_at.dev(),
            "ino":resumed_at.ino(),"offset":resumed_at.len()}});
    PreparedIncarnation::create(serde_json::from_value(launch).unwrap()).unwrap();
    let marker = crate::services::session_host::session_temp_path(name, "spawn_nonce");
    std::fs::write(marker, &nonce).unwrap();
    rows.push(command(
        "call_old",
        "cargo fmt",
        now - 86_400_000,
        0,
        "OLD\n",
    ));
    write(&rows);
    dedupe::register_tmux_channel(name, CHANNEL);
    dedupe::register_tmux_runtime_binding(
        name,
        dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: rollout.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("codex-10907".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let posts = || -> Vec<String> {
        let calls = api.take().into_iter();
        calls.filter(|call| !call.starts_with("GET ")).collect()
    };

    let mut cards = BackgroundCards::new();
    cards.relay(&shared).await;
    let early = posts();

    let private = [
        ["ghp", "REVIEWONLY"].join("_"),
        "user@example.invalid".into(),
    ];
    let output = format!("a <b> & c\nBG_DONE\n{}\n", private.join("\n"));
    rows.push(command("call_late", "cargo test", now, 3, &output));
    write(&rows);
    cards.relay(&shared).await;
    let sent = posts();
    let leaked: Vec<_> = private
        .iter()
        .filter(|raw| sent.concat().contains(*raw))
        .collect();
    assert!(
        early.is_empty() && leaked.is_empty(),
        "{early:?} {leaked:?}"
    );
    let [card] = sent.as_slice() else {
        panic!("expected exactly one background completion card: {sent:?}");
    };
    assert!(card.starts_with(&format!("POST /api/v10/channels/{CHANNEL}/messages ")));
    for shown in ["실패 · cargo (종료 코드 3)", "a <b> & c", "BG_DONE", "7s"] {
        assert!(card.contains(shown), "{shown}: {card}");
    }
    assert_eq!(card.matches("코드 3").count(), 1, "{card}");

    cards.relay(&shared).await;
    BackgroundCards::new().relay(&shared).await;
    assert_eq!(posts(), Vec::<String>::new());

    for case in [
        "normal", "stopped", "failed", "draft", "foreign", "old", "unknown", "early", "late",
        "followup", "message", "carried",
    ] {
        let completed = if case == "old" {
            now - 660_000
        } else {
            chrono::Utc::now().timestamp_millis()
        };
        let parent = if case == "foreign" {
            "other"
        } else {
            "codex-10907"
        };
        let child = format!("worker-{case}");
        let task = format!("work-{case}");
        let activity = |kind: &str, id: &str| {
            json!({"type":"event_msg","payload":{
            "type":"item_completed","thread_id":"codex-10907","turn_id":case,
            "completed_at_ms":completed,"item":{"type":"SubAgentActivity",
            "agent_thread_id":child,"agent_path":"/root/worker","kind":kind,"id":id}}})
        };
        if matches!(case, "followup" | "message") {
            rows.push(
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"before"}}),
            );
            for kind in ["started", "completed"] {
                let mut prior = activity(kind, "before-call");
                prior["payload"]["turn_id"] = json!("before");
                rows.push(prior);
            }
            rows.push(
                json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"before"}}),
            );
        }
        rows.push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":case}}));
        if case == "late" {
            rows.push(
                json!({"type":"event_msg","payload":{"type":"sub_agent_activity",
                "agent_thread_id":child,"agent_path":"/root/worker","kind":"started"}}),
            );
        } else if matches!(case, "followup" | "message") {
            let name = if case == "followup" {
                "followup_task"
            } else {
                "send_message"
            };
            rows.push(
                json!({"type":"response_item","payload":{"type":"function_call",
                "name":name,"call_id":"next","arguments":"{}"}}),
            );
            rows.push(activity("interacted", "next"));
        } else if case != "unknown" {
            rows.push(activity("started", "spawn"));
        }
        if case == "early" {
            rows.push(activity("completed", &format!("subagent-completed-{task}")));
        }
        let stop = if case == "normal" {
            json!({"type":"task_complete","turn_id":case})
        } else if case == "carried" {
            rows.push(
                json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":case}}),
            );
            rows.push(
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"later"}}),
            );
            json!({"type":"turn_aborted","turn_id":"later","reason":"interrupted"})
        } else {
            json!({"type":"turn_aborted","turn_id":case,"reason":"interrupted"})
        };
        rows.push(json!({"type":"event_msg","payload":stop}));
        write(&rows);
        cards.relay(&shared).await;
        assert!(posts().is_empty());
        if case == "late" {
            rows.push(
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}}),
            );
        }
        let mut worker = vec![
            json!({"type":"session_meta","payload":{"id":child,
                "source":{"subagent":{"thread_spawn":{"parent_thread_id":parent,"depth":1}}}}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":task}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant",
                "phase":"commentary","content":[{"type":"output_text","text":"PRIVATE_DRAFT"}]}}),
        ];
        let answer = if case == "late" {
            "FINAL_late `users` 표에 primary key를 추가했습니다. @everyone\ntoken=fixture0001abc"
                .to_owned()
        } else {
            format!("FINAL_{case}")
        };
        let terminal = match case {
            "stopped" => json!({"type":"turn_aborted","turn_id":task,"reason":"interrupted"}),
            "draft" => {
                json!({"type":"task_complete","turn_id":task,"last_agent_message":"PRIVATE_DRAFT"})
            }
            _ => {
                worker.push(
                    json!({"type":"response_item","payload":{"type":"message","role":"assistant",
                    "phase":"final_answer","content":[{"type":"output_text","text":answer}]}}),
                );
                let mut complete =
                    json!({"type":"task_complete","turn_id":task,"last_agent_message":answer});
                if case == "failed" {
                    complete["error"] = json!({"message":"failed"});
                }
                complete
            }
        };
        worker.push(json!({"type":"event_msg","payload":terminal}));
        worker
            .push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"other"}}));
        worker.push(
            json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "phase":"final_answer","content":[{"type":"output_text","text":"OTHER_TURN"}]}}),
        );
        worker.push(
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"other",
            "last_agent_message":"OTHER_TURN"}}),
        );
        std::fs::write(
            sessions.join(format!("rollout-now-{child}.jsonl")),
            worker
                .iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let end = activity("completed", &format!("subagent-completed-{task}"));
        rows.extend([end.clone(), end]);
        write(&rows);
        cards.relay(&shared).await;
        let sent = posts();
        if matches!(case, "late" | "followup" | "carried") {
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].starts_with(&format!("POST /api/v10/channels/{CHANNEL}/messages ")));
            assert!(sent[0].contains(&format!("FINAL_{case}")));
            if case == "late" {
                assert!(sent[0].contains("`users` 표에 primary key를 추가했습니다."));
                assert!(sent[0].contains("***") && !sent[0].contains("fixture0001abc"));
                assert!(sent[0].contains("@\u{200b}everyone"));
            }
            assert!(!sent[0].contains("PRIVATE_DRAFT") && !sent[0].contains("OTHER_TURN"));
        } else {
            assert!(sent.is_empty(), "{sent:?}");
        }
    }
    BackgroundCards::new().relay(&shared).await;
    assert!(posts().is_empty());
}

async fn reserve_busy_input(shared: &Arc<SharedData>, channel: ChannelId, pane: &str, frame: &str) {
    use crate::services::tui_input::human_frame::history::v2::native::Intent;
    use crate::services::turn_orchestrator::test_support::queue_item;
    use crate::services::turn_orchestrator::{
        PendingQueueItem, queued_head::v2_types::PreparedPayload,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;

    let rollout = crate::config::runtime_root()
        .unwrap()
        .join(format!("{channel}.jsonl"));
    std::fs::write(&rollout, "").unwrap();
    let file = std::fs::metadata(&rollout).unwrap();
    let message = channel.get() + 1;
    let item: PendingQueueItem = queue_item(channel.get(), message, 7, 1, "continue");
    let attempt = serde_json::from_value(json!({
        "nonce": "abcdef12", "provider": shared.provider.as_str(),
        "target": {"host": "herdr_core", "owner": pane, "root": "/fixture",
            "execution_nonce": "execution-7651"},
        "source": {"kind": "existing", "session_id": "native-7651", "transcript": rollout,
            "file": [file.dev(), file.ino()], "offset": 0}
    }))
    .unwrap();
    let mailbox = shared.mailbox(channel);
    let persistence = crate::services::chat::queue_dispatch::persistence_context(
        shared,
        &shared.provider,
        channel,
    );
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let (original, frame) = (item.clone(), frame.to_owned());
    let key = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            assert!(owner.enqueue(&item)?);
            let payload = PreparedPayload {
                digest: hex::encode(Sha256::digest(frame.as_bytes())),
                frame,
                attribution: Intent::Follower.attribution(&[]),
                followers: Vec::new(),
            };
            owner.reserve(attempt, payload)
        })
        .await
        .unwrap();
    let owners = shared.restart.native_channel_owners.get().unwrap();
    let owner = owners.channel(channel.get()).await.unwrap();
    let mut store = owner.lock().await;
    let (id, permit) = store
        .prepare_first_key(&mailbox, &key, &original, 10_000)
        .await
        .unwrap();
    drop(permit.consume(&key).unwrap());
    drop(store);
    if shared.provider == ProviderKind::Claude {
        use crate::services::chat::finish::test_support::native_turn::r3_authorized;
        r3_authorized(shared, channel.get(), &id, &key).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_restarted_codex_channel_announces_typed_input_but_not_its_recorded_discord_input() {
    use crate::services::chat::input::test_fixture::StoredRuntime;
    use crate::services::tui_input::human_frame::plain_inject;
    use crate::services::tui_prompt_dedupe as dedupe;

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _writer = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let api = Recorder::start().await;
    let _rest = crate::services::chat::state::test_rest::install(api.http.clone());
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let channel = ChannelId::new(7_651_000_100);
    let pane = "codex-7651-restarted";
    let sent = plain_inject("discord", "7", "ann", "abcdef12", "continue");
    let stored = StoredRuntime::at(root.path());
    let mut before =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut before).unwrap().provider = ProviderKind::Codex;
    stored.attach(&before);
    reserve_busy_input(&before, channel, pane, &sent).await;

    let mut shared = stored.restart(before).await;
    Arc::get_mut(&mut shared).unwrap().health_registry = std::sync::Arc::downgrade(&registry);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("codex".into(), shared.clone()).await;
    let mut observed = dedupe::subscribe_observed_prompts();
    let at = (channel.get(), "current");
    assert!(dedupe::register_discord_frame(
        ("codex", pane),
        at,
        "choice",
        "Blue"
    ));
    for (turn, text, notices) in [
        ("t1", sent.as_str(), 0),
        ("t2", "typed by a person", 1),
        ("t3", "Blue", 0),
        ("t4", "Blue", 1),
    ] {
        dedupe::observe_codex_prompt_in_turn_at(pane, text, None, Some(turn), chrono::Utc::now());
        while let Ok(prompt) = observed.try_recv() {
            if prompt.tmux_session_name != pane {
                continue;
            }
            let decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
            synthetic_start_wiring::post_passive_prompt_notice(
                &shared, &prompt, channel, &decision, None,
            )
            .await;
        }
        let posts = api.take();
        let posts = posts.iter().filter(|call| call.starts_with("POST "));
        assert_eq!(posts.count(), notices, "{text}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn claude_hook_announces_only_typed_input_on_either_side_of_registration() {
    use crate::services::chat::input::test_fixture::StoredRuntime;
    use crate::services::tui_input::human_frame::plain_inject;
    use crate::services::tui_prompt_dedupe as dedupe;

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let api = Recorder::start().await;
    let _rest = crate::services::chat::state::test_rest::install(api.http.clone());
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let stored = StoredRuntime::at(root.path());
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    let runtime = Arc::get_mut(&mut shared).unwrap();
    runtime.provider = ProviderKind::Claude;
    runtime.health_registry = Arc::downgrade(&registry);
    stored.attach(&shared);
    registry.register("claude".into(), shared.clone()).await;
    let mut observed = dedupe::subscribe_observed_prompts();
    let mut counts = Vec::new();
    for late in [false, true] {
        let channel = ChannelId::new(7_651_000_110 + u64::from(late));
        shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
        let pane = format!("claude-hook-{}", uuid::Uuid::new_v4());
        let sent = plain_inject("discord", "7", "ann", "abcdef12", "continue");
        if !late {
            reserve_busy_input(&shared, channel, &pane, &sent).await;
        }
        for text in [sent.as_str(), "continue"] {
            dedupe::observe_prompt_by_tmux("claude", &pane, text);
            if late && text == sent {
                reserve_busy_input(&shared, channel, &pane, &sent).await;
            }
            while let Ok(prompt) = observed.try_recv() {
                if prompt.tmux_session_name == pane {
                    let decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
                    synthetic_start_wiring::post_passive_prompt_notice(
                        &shared, &prompt, channel, &decision, None,
                    )
                    .await;
                }
            }
            counts.push(
                api.take()
                    .iter()
                    .filter(|call| call.starts_with("POST ") && call.contains("tui direct input"))
                    .count(),
            );
        }
    }
    assert_eq!(counts, [0, 1, 0, 1]);
}
