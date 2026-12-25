use super::*;
use crate::services::discord::admin_host_guard::tests::Recorder;

#[tokio::test(flavor = "current_thread")]
async fn codex_notice_after_admission_creates_no_second_turn() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _writer = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let api = Recorder::start().await;
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
    let channel = ChannelId::new(5_704_111);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("codex".into(), shared.clone()).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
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
        crate::services::discord::mailbox_snapshot(&shared, channel)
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
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool));
    let _rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());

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
    let rollout = root.path().join("rollout.jsonl");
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
    for shown in ["cargo test", "종료 코드 3", "a <b> & c", "BG_DONE", "7s"] {
        assert!(card.contains(shown), "{shown}: {card}");
    }

    cards.relay(&shared).await;
    BackgroundCards::new().relay(&shared).await;
    assert_eq!(posts(), Vec::<String>::new());
}
