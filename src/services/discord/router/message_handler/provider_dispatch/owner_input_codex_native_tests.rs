use super::*;

use crate::services::session_host;

/// Stamps the markers and incarnation a spawned Codex pane `name` would carry; its session id.
pub(in super::super) fn execution_proof(name: &str, channel: u64) -> String {
    use crate::services::tmux_common as tc;
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    let proof = session_host::session_temp_path(name, "proof");
    fs::create_dir_all(std::path::Path::new(&proof).parent().unwrap()).unwrap();
    tc::write_tmux_owner_marker(name).unwrap();
    session_host::record_tmux_host_marker(name);
    let kind = crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    tc::write_tmux_runtime_kind_marker(name, kind).unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    let prepared =
        PreparedIncarnation::prepare("codex", name, Some(channel), Some(&sid), false).unwrap();
    let stamped =
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(name, Some(&prepared));
    prepared.finish_spawn(stamped).unwrap();
    sid
}

/// The rollout's first record: its session and the workspace its pane runs in.
pub(in super::super) fn meta(sid: &str, workspace: &Path) -> String {
    let cwd = fs::canonicalize(workspace).unwrap();
    row(json!({"type":"session_meta","payload":{"id":sid,"cwd":cwd,"source":"cli"}}))
}

/// A persistent routine's start as the routine executor keeps it.
pub(in super::super) fn routine_context(origin: Option<&str>) -> Value {
    json!({"origin":"routine","source":"routine","is_dm":false,
        "metadata":{"human_input":{"origin_id":origin},"routine_id":"routine-7772",
            "execution_strategy":"persistent"}})
}

fn row(value: Value) -> String {
    format!("{value}\n")
}

/// A Codex turn's opening records through its prompt.
fn opening(turn: &str, text: &str) -> String {
    row(
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn,
        "root_turn_id":turn}}),
    ) + &row(json!({"type":"turn_context","payload":{"turn_id":turn}}))
        + &row(
            json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":text}]}}),
        )
}

/// A Codex turn's answer and its `task_complete`.
fn answer_for(turn: &str, text: &str) -> String {
    row(
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}}),
    ) + &row(
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,
            "last_agent_message":text}}),
    )
}

fn complete(turn: Option<&str>) -> String {
    row(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn}}))
}

fn abort(turn: Option<&str>) -> String {
    row(
        json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":turn,
        "reason":"interrupted"}}),
    )
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rollout {
    Foreign,
    /// A turn runs; an unnamed abort does not end it, its own abort does.
    Aborted,
}
async fn codex_start(id: u64, case: Rollout) {
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    const ORIGIN: &str = "G-codex-native";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let codex = ProviderKind::Codex;
    let start = Some(false);
    let rig = IntakeRig::build(
        id,
        false,
        codex.clone(),
        Some(pool.clone()),
        start,
        Some(ORIGIN),
        None,
    );
    let rig = rig.await;
    let key = discord::adk_session::build_adk_session_key(&rig.shared, rig.channel, &codex, None);
    let key = key.await.expect("channel session key");
    discord::inflight::seed_session_row_keyed(&pool, &key, rig.channel.get(), None).await;
    let append = |rows: &str| {
        // A step with no records only lets the watch read the pane again; its file may be gone.
        if rows.is_empty() {
            return;
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    append(&opening("native-turn", "native prompt"));
    match case {
        Rollout::Foreign => {
            append(&(complete(Some("other-turn")) + &abort(Some("other-turn")) + &complete(None)))
        }
        Rollout::Aborted => append(&abort(Some("native-turn"))),
    }
    let channels = [OriginChannel {
        provider: "codex".into(),
        channel_id: rig.channel.get(),
    }];
    let answer = || lookup(&pool, "agent", ORIGIN, &channels);
    assert!(matches!(
        answer().await,
        Ok(Some(InputResult::Accepted { .. }))
    ));
    let (drive, mut settled) = rig.drive();
    let bridge = bridge_probe(&rig);
    wake(drive);
    codex_runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
    drop(rig);
    pool.close().await;
    db.drop().await;
}
fn bridge_probe(rig: &IntakeRig) -> tokio::sync::oneshot::Receiver<()> {
    let (completed, bridge) = tokio::sync::oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((rig.channel, completed));
    bridge
}

#[tokio::test]
async fn a_codex_start_joins_the_busy_turn_once() {
    use crate::services::discord::queue_io::input_owner::drive;

    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::",
        "rollback::native_read::codex::a_codex_start_joins_the_busy_turn_once"
    )) {
        return;
    }
    let channel = 7_772_222;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::build(
        channel,
        false,
        ProviderKind::Codex,
        None,
        Some(false),
        None,
        None,
    )
    .await;
    let _switch = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel);
    let append = |rows: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    let (drive, mut settled) = rig.drive();
    append(&opening("native-turn", "typed directly in the pane"));
    drive::wake(drive);
    assert_eq!(next_settle(&mut settled, &rig.trace).await, Ok(()));
    let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
    assert!(body.contains(PROMPT), "{body}");
    append(&answer_for("native-turn", "the pane turn finished"));
    tokio::time::sleep(Duration::from_secs(6)).await;
    let delivered = rig.state().await;
    assert_eq!(
        (
            delivered["items"].clone(),
            delivered["retained_inputs"].clone(),
            events(&rig.renderer)
        ),
        (
            json!([]),
            json!([]),
            vec!["paste".to_string(), "Enter".to_string()]
        ),
        "{delivered}"
    );
}

async fn codex_runs_once(
    rig: &IntakeRig,
    pool: &sqlx::PgPool,
    origin: &str,
    settled: &mut tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>,
    bridge: tokio::sync::oneshot::Receiver<()>,
    append: impl Fn(&str),
) {
    let outbox = pool.clone();
    let worker = tokio::spawn(async move {
        loop {
            let sent = "UPDATE message_outbox SET status = 'sent' WHERE status = 'pending'";
            let _ = sqlx::query(sent).execute(&outbox).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let ran = next_settle(settled, &rig.trace).await;
    assert_eq!(ran, Ok(()), "{}", rig.trace.text());
    assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
    // Codex records the submitted prompt, answers it and ends the start's own turn.
    let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
    append(&(opening("own-turn", &body) + &answer_for("own-turn", "own turn answer")));
    tokio::time::timeout(Duration::from_secs(90), bridge)
        .await
        .unwrap_or_else(|_| panic!("{}", rig.trace.text()))
        .unwrap();
    let again = tokio::time::timeout(Duration::from_secs(6), settled.recv()).await;
    worker.abort();
    let after = (events(&rig.renderer), origin_receipts(pool, origin).await);
    let expected = (
        vec!["paste".to_string(), "Enter".to_string()],
        vec!["completed".to_string()],
    );
    assert_eq!(after, expected, "{}", rig.trace.text());
    assert!(!matches!(again, Ok(Some(_))), "a second handoff: {again:?}");
    assert!(rig.state().await["items"].as_array().unwrap().is_empty());
}

/// Runs `codex_start` in its own child process, as its tmux and Postgres fixtures need.
async fn codex_pg(name: &str, id: u64, case: Rollout) {
    let test =
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::";
    if creator_child(&format!("{test}rollback::native_read::codex::{name}")) {
        codex_start(id, case).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_delivers_during_a_named_turn_pg() {
    let name = "a_codex_start_delivers_during_a_named_turn_pg";
    codex_pg(name, 7_772_202, Rollout::Foreign).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_runs_after_its_turns_own_abort_pg() {
    let name = "a_codex_start_runs_after_its_turns_own_abort_pg";
    codex_pg(name, 7_772_204, Rollout::Aborted).await;
}

#[tokio::test]
async fn codex_lost_selector_recovers_only_the_live_parent() {
    use crate::services::discord::router::message_handler::provider_isolation::restore_live_tui_provider_session_from_binding as restore;
    if !creator_child(concat!(
        module_path!(),
        "::codex_lost_selector_recovers_only_the_live_parent"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let id = 7_772_223;
    let provider = ProviderKind::Codex;
    let rig = IntakeRig::build(id, false, provider.clone(), None, Some(false), None, None).await;
    let name = provider.build_tmux_session_name(&format!("a1-rollback-{id}"));
    let recover = || restore(&rig.shared, rig.channel, &provider, Some(&name), None, None);
    let mut core = rig.shared.core.lock().await;
    let session = core.sessions.get_mut(&rig.channel).unwrap();
    let sid = session.session_id.take().unwrap();
    drop(core);
    assert_eq!(recover().await.map(|v| v.0), Some(sid.clone()));
    assert_eq!(
        rig.shared.core.lock().await.sessions[&rig.channel]
            .session_id
            .as_ref(),
        Some(&sid)
    );
    let parent = fs::read_to_string(&rig.transcript).unwrap();
    fs::write(
        &rig.transcript,
        parent.replace(r#""cli""#, r#"{"subagent":"review"}"#),
    )
    .unwrap();
    assert!(recover().await.is_none());
    fs::write(&rig.transcript, parent).unwrap();
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&name);
    assert!(recover().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_owned_stop_requires_the_receiving_turn() {
    if !creator_child(concat!(
        module_path!(),
        "::codex_owned_stop_requires_the_receiving_turn"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_772_224;
    let rig = IntakeRig::with_bot(channel, true, ProviderKind::Codex).await;
    let _mode = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let _gate = crate::services::discord::router::busy_inject_support::open_gate(channel);
    let append = |rows: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    let (drive, mut settled) = rig.drive();
    append(&opening("native-turn", "typed directly in the pane"));
    wake(drive);
    assert_eq!(next_settle(&mut settled, &rig.trace).await, Ok(()));
    let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
    assert!(body.contains(PROMPT), "{body}");
    use discord::turn_stop::{CommandStop, begin_user_stop};
    let stop = || {
        begin_user_stop(
            &rig.shared,
            &ProviderKind::Codex,
            rig.channel,
            true,
            "/stop",
        )
    };
    assert!(!rig.mailbox.has_active_turn().await.unwrap());
    assert!(matches!(stop().await, CommandStop::NoActiveTurn));
    append(&row(
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"native-turn",
        "item":{"id":"received9636","type":"UserMessage","content":[{"type":"input_text","text":body}]}}}),
    ));
    assert!(
        matches!(stop().await, CommandStop::Observed(true)),
        "absorbed input must authorize Escape"
    );
    append(&answer_for("native-turn", "the pane turn finished"));
    append(&opening("successor", "another direct input"));
    assert!(matches!(stop().await, CommandStop::NoActiveTurn));
    append(&answer_for("successor", "done"));
}
