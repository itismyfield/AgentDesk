use super::*;

fn observed(tmux: &str, body: &str) -> ObservedTuiPrompt {
    ObservedTuiPrompt {
        hosted_source: None,
        provider: "claude".to_string(),
        tmux_session_name: tmux.to_string(),
        prompt: body.to_string(),
        source_event_id: Some(format!("{tmux}-row")),
        observed_at: chrono::Utc::now(),
        ssh_direct_observation_generation:
            crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
    }
}

fn ledger_line(channel: u64, entry: crate::services::tui_o::store::ledger::LedgerEntry) {
    use std::io::Write;
    let dir = crate::config::runtime_root()
        .unwrap()
        .join("o_store")
        .join(channel.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let mut line =
        serde_json::to_vec(&serde_json::json!({"at": chrono::Utc::now(), "entry": entry})).unwrap();
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("ledger.jsonl"))
        .unwrap();
    file.write_all(&line).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_confirmed_claude_terminal_input_leaves_its_notice_to_the_writer_once_its_cohort_is_frozen()
 {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::services::tui_o::store::ledger::{LedgerEntry, input_notices};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let api = Recorder::start().await;
    let registry = Arc::new(super::super::health::HealthRegistry::new());
    let mut shared = super::super::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
    let channel = ChannelId::new(74_190_290);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("claude".into(), shared.clone()).await;
    let _http = super::super::shared_state::test_rest::install(api.http.clone());
    let _confirmed = crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
    let human = "terminal input the writer owns";
    let post = |raw: &'static str| {
        let (shared, api) = (shared.clone(), &api);
        async move {
            let prompt = observed(&format!("writer-notice-{}", uuid::Uuid::new_v4()), raw);
            let decision = relay_observed_prompt_injected_prompt_decision(raw);
            let observation =
                task_notification_prompt::observe(&prompt, channel, decision.injected_class).await;
            tokio::time::timeout(
                Duration::from_secs(5),
                synthetic_start_wiring::post_passive_prompt_notice(
                    &shared,
                    &prompt,
                    channel,
                    &decision,
                    observation.as_ref(),
                ),
            )
            .await
            .expect("passive notice path finishes");
            api.take().len()
        }
    };
    assert_eq!(post(human).await, 1);
    ledger_line(
        channel.get(),
        LedgerEntry::Excluded {
            unit_key: crate::services::tui_o::shadow::UnitKey {
                channel_id: channel.get(),
                provider: crate::services::tui_o::shadow::ShadowProvider::Claude,
                native_key: "migration_started".into(),
                kind: crate::services::tui_o::shadow::UnitKind::InputNotice,
            },
            reason: "migration_started".into(),
            settled_coord: None,
        },
    );
    assert_eq!(
        post(human).await,
        1,
        "only a real migration entry hands over"
    );
    ledger_line(
        channel.get(),
        LedgerEntry::InputNotice {
            entry: Box::new(input_notices::NoticeEntry::MigrationStarted {
                snapshot: input_notices::MigrationSnapshot {
                    sources: Vec::new(),
                    binding_checkpoint: 0,
                    history: input_notices::MigrationHistory::Fixed { lower: 1, upper: 1 },
                },
            }),
        },
    );
    assert_eq!(post(human).await, 0);
    assert_eq!(post("/loop inspect relay").await, 1);
}

fn scheduled_fire(dir: &std::path::Path, text: &str) -> ObservedTuiPrompt {
    let prompt_id = format!("writer-notice-fire-{}", uuid::Uuid::new_v4());
    let transcript = dir.join(format!("{prompt_id}.jsonl"));
    let row = serde_json::json!({"type":"user", "isMeta":true, "promptId":prompt_id,
        "uuid":format!("{prompt_id}-row"), "promptSource":"system",
        "wakeupSource":"schedule_wakeup", "scheduledTaskId":"abbf09df",
        "turnOrigin":"scheduled", "message":{"role":"user","content":text}});
    std::fs::write(&transcript, format!("{row}\n")).unwrap();
    scheduled_prompt::note_hook_transcript(
        "claude",
        Some(prompt_id.as_str()),
        &serde_json::json!({"transcript_path": transcript}),
    );
    ObservedTuiPrompt {
        hook_prompt_id: Some(prompt_id.clone()),
        ..observed(&prompt_id, text)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_scheduled_fire_is_announced_by_the_hook_path_only_until_the_writer_takes_notices_over() {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::services::tui_o::store::ledger::{LedgerEntry, input_notices};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let api = Recorder::start().await;
    let registry = Arc::new(super::super::health::HealthRegistry::new());
    let mut shared = super::super::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
    let channel = ChannelId::new(74_190_291);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("claude".into(), shared.clone()).await;
    let _http = super::super::shared_state::test_rest::install(api.http.clone());
    let _confirmed = crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
    let transcripts = tempfile::tempdir().unwrap();
    let text = "hourly briefing the schedule fired";
    let post = || {
        let (shared, api) = (shared.clone(), &api);
        let prompt = scheduled_fire(transcripts.path(), text);
        async move {
            let decision = relay_observed_prompt_injected_prompt_decision(text);
            let observation =
                task_notification_prompt::observe(&prompt, channel, decision.injected_class).await;
            tokio::time::timeout(
                Duration::from_secs(5),
                synthetic_start_wiring::post_passive_prompt_notice(
                    &shared,
                    &prompt,
                    channel,
                    &decision,
                    observation.as_ref(),
                ),
            )
            .await
            .expect("passive notice path finishes");
            api.take()
        }
    };
    let posted = post().await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(
        posted[0].contains(r#""content":"-# ⏰ scheduled prompt\n"#),
        "{posted:?}"
    );
    ledger_line(
        channel.get(),
        LedgerEntry::InputNotice {
            entry: Box::new(input_notices::NoticeEntry::MigrationStarted {
                snapshot: input_notices::MigrationSnapshot {
                    sources: Vec::new(),
                    binding_checkpoint: 0,
                    history: input_notices::MigrationHistory::Fixed { lower: 1, upper: 1 },
                },
            }),
        },
    );
    assert_eq!(post().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_finished_command_is_named_by_the_call_recorded_when_its_notice_is_sent_pg() {
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::actor::{Owing, spawn_projecting};
    use crate::services::tui_o::writer::host::{OwedView, drained, process_readiness};
    use crate::services::tui_o::writer::test_support::{
        O_CHANNEL, append, halt, row, startup_log, switched_over,
    };
    use crate::test_support::wait::WAIT_CAP;
    use serde_json::json;
    use tokio::sync::watch;

    let (harness, transcript, _) = switched_over(&row("before", "before"));
    let _root = crate::config::set_agentdesk_root_for_test(harness._runtime.path());
    let _turns = crate::services::tui_o::turn_mode::TestConfirmation::new(O_CHANNEL);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    harness.gate.acquired();
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let owing = Owing::default();
    let owed = OwedView {
        published: owing.published.subscribe(),
        demand: owing.demand.clone(),
    };
    process_readiness().track_owed_for_test(O_CHANNEL, owed);
    let (stop, stopped) = watch::channel(false);
    let actor = spawn_projecting(
        &crate::services::tui_o::writer::WriterConfig {
            enabled: true,
            ..Default::default()
        },
        None,
        writer,
        ShadowProvider::Claude,
        bindings,
        (
            stopped,
            watch::channel(false).0,
            watch::channel(None).0,
            owing,
        ),
    )
    .unwrap();
    drained(O_CHANNEL, WAIT_CAP).await.unwrap();

    let called_at = chrono::Utc::now() - chrono::TimeDelta::seconds(1);
    let call = |id: &str, name: &str, input: serde_json::Value| {
        json!({"type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
            "timestamp": called_at,
            "isVirtual": name != "REPL", "message": {"id": id, "content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}]}})
    };
    let records = [
        call("repl", "REPL", json!({"description": "저장소 점검"})),
        json!({"type": "data-flow-records", "records": [
            {"tool_use_id": "repl", "inner_call_index": 0, "tool_name": "Bash"},
            {"tool_use_id": "repl", "inner_call_index": 1, "tool_name": "Bash"}]}),
        call("inner", "Bash", json!({"command": "git status"})),
        call(
            "own",
            "Bash",
            json!({"command": "git status", "description": "작업 트리 확인"}),
        ),
    ];
    let channel = ChannelId::new(O_CHANNEL);
    let mut finished = Vec::new();
    for id in ["inner", "own", "unrecorded"] {
        let raw = format!(
            r#"<task-notification><task-id>{id}</task-id><tool-use-id>{id}</tool-use-id><status>completed</status><summary>Background command "git status" completed (exit code 0)</summary></task-notification>"#
        );
        let prompt = observed(&format!("finished-{id}"), &raw);
        let decision = relay_observed_prompt_injected_prompt_decision(&raw);
        let event =
            task_notification_prompt::observe(&prompt, channel, decision.injected_class).await;
        finished.push((prompt, decision, event));
    }
    let lines: String = records.iter().map(|record| format!("{record}\n")).collect();
    append(&transcript, lines.as_bytes());
    drained(O_CHANNEL, WAIT_CAP).await.unwrap();
    for (prompt, decision, event) in &finished {
        synthetic_start_wiring::post_passive_prompt_notice(
            &shared,
            prompt,
            channel,
            decision,
            event.as_ref(),
        )
        .await;
    }
    halt(stop, actor).await;

    let notices: Vec<String> = sqlx::query_scalar("SELECT content FROM message_outbox ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    let visible = notices.iter().map(|notice| {
        crate::domain::outbound::alert_origin::strip_operational_alert_origin(notice)
            .0
            .into_owned()
    });
    assert_eq!(
        visible.collect::<Vec<_>>(),
        [
            "-# ✅ 끝남 · 저장소 점검",
            "-# ✅ 끝남 · 작업 트리 확인",
            "-# ✅ 끝남 · 배경 명령",
        ]
    );
    pool.close().await;
    db.drop().await;
}
