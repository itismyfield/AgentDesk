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

const TORN_START: (&str, &str) = (
    "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_sta",
    "rted\",\"turn_id\":\"t1\",\"root_turn_id\":\"t1\"}}\n",
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rollout {
    LateTorn,
    LateBusy,
    BindingFirst,
    ForeignEnds,
    OwnAbort,
    RecoveredBusy,
}

async fn codex_start(id: u64, case: Rollout) {
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    const ORIGIN: &str = "G-codex-native";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let codex = ProviderKind::Codex;
    let rig = IntakeRig::build(
        id,
        false,
        codex.clone(),
        Some(pool.clone()),
        Some(false),
        Some(("http", ORIGIN)),
        None,
    )
    .await;
    let held = matches!(case, Rollout::LateTorn | Rollout::RecoveredBusy);
    let _switch =
        held.then(|| crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(id));
    let key = discord::adk_session::build_adk_session_key(&rig.shared, rig.channel, &codex, None)
        .await
        .expect("channel session key");
    discord::inflight::seed_session_row_keyed(&pool, &key, rig.channel.get(), None).await;
    let append = |rows: &str| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&rig.transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    let native = || opening("native-turn", "native prompt");
    if matches!(case, Rollout::LateTorn | Rollout::LateBusy) {
        append(&(opening("t0", "earlier prompt") + &answer_for("t0", "earlier")));
        let shim = Shim::install(&rig);
        let row = discord::runtime_store::discord_inflight_root().unwrap();
        let inflight = row.join("codex").join(format!("{id}.json"));
        let later = native();
        let rows = if case == Rollout::LateBusy {
            later.as_str()
        } else {
            TORN_START.0
        };
        shim.rows_once_claimed(&inflight, &rig.transcript, rows);
    }
    match case {
        Rollout::BindingFirst => {
            append(&native());
            let other = uuid::Uuid::new_v4().to_string();
            let newer = rig
                .transcript
                .with_file_name(format!("rollout-2026-11-06T00-00-01-{other}.jsonl"));
            let workspace = rig._tmux.root.path().join("workspace");
            fs::write(
                newer,
                meta(&other, &workspace)
                    + &opening("t0", "another pane's prompt")
                    + &answer_for("t0", "another pane ended"),
            )
            .unwrap();
        }
        Rollout::ForeignEnds => append(
            &(native()
                + &complete(Some("other-turn"))
                + &abort(Some("other-turn"))
                + &complete(None)),
        ),
        Rollout::OwnAbort => append(&(native() + &abort(None) + &abort(Some("native-turn")))),
        Rollout::LateTorn | Rollout::LateBusy | Rollout::RecoveredBusy => {}
    }
    let channels = [OriginChannel {
        provider: "codex".into(),
        channel_id: rig.channel.get(),
    }];
    let accepted = || lookup(&pool, "agent", ORIGIN, &channels);
    assert!(matches!(
        accepted().await,
        Ok(Some(InputResult::Accepted { .. }))
    ));
    let (drive, mut settled) = rig.drive();
    let mut completions = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
    let bridge = (case == Rollout::OwnAbort).then(|| bridge_probe(&rig));
    discord::queue_io::input_owner::drive::wake(drive);
    if held {
        let result = next_settle(&mut settled, &rig.trace).await;
        assert_eq!(result, Err(TARGET_WAITS.into()), "{}", rig.trace.text());
        assert!(events(&rig.renderer).is_empty());
        assert!(origin_receipts(&pool, ORIGIN).await.is_empty());
        let state = rig.state().await;
        assert_eq!(state["items"].as_array().unwrap().len(), 1, "{state}");
        assert!(state["head_injection"].is_null(), "{state}");
        let causes = &state["readiness_holds"];
        assert_eq!(causes.as_array().unwrap().len(), 1, "{state}");
        assert_eq!(causes[0]["cause"], "start_unproven", "{state}");
        if case == Rollout::LateTorn {
            assert!(
                !rig._tmux
                    .root
                    .path()
                    .join("native-read/busy-armed")
                    .exists(),
                "no claimed read"
            );
            wait("the held attempt's row cleared", || {
                !discord::runtime_store::discord_inflight_root()
                    .unwrap()
                    .join("codex")
                    .join(format!("{id}.json"))
                    .exists()
            });
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !matches!(accepted().await, Ok(Some(InputResult::Accepted { .. }))) {
            assert!(std::time::Instant::now() < deadline, "not accepted again");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let again = tokio::time::timeout(Duration::from_secs(5), settled.recv()).await;
        assert!(again.is_err(), "handed while unreadable: {again:?}");
        assert!(events(&rig.renderer).is_empty());
    }
    match case {
        Rollout::LateTorn => {
            let bridge = bridge_probe(&rig);
            append(&format!("{}{}", TORN_START.1, answer_for("t1", "late")));
            codex_runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
            assert!(
                rig.state().await["readiness_holds"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
            );
        }
        Rollout::LateBusy => {
            assert_eq!(
                next_settle(&mut settled, &rig.trace).await,
                Err(TARGET_WAITS.into())
            );
            assert_eq!(next_settle(&mut settled, &rig.trace).await, Ok(()));
            assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
            assert!(!rig.mailbox.has_active_turn().await.unwrap());
            assert_eq!(rig.state().await["items"], json!([]));
            assert!(origin_receipts(&pool, ORIGIN).await.is_empty());
            while let Ok(event) = completions.try_recv() {
                assert!(!event.queue_is_eligible());
            }
            assert!(!rig.trace.text().contains("empty_response"));
        }
        Rollout::OwnAbort => {
            codex_runs_once(&rig, &pool, ORIGIN, &mut settled, bridge.unwrap(), append).await;
        }
        Rollout::BindingFirst | Rollout::ForeignEnds | Rollout::RecoveredBusy => {
            if case == Rollout::RecoveredBusy {
                append(&native());
            }
            assert_eq!(
                next_settle(&mut settled, &rig.trace).await,
                Ok(()),
                "{}",
                rig.trace.text()
            );
            assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
            let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
            assert!(body.contains(PROMPT), "{body}");
            let state = rig.state().await;
            assert_eq!(state["items"], json!([]));
            assert_eq!(state["retained_inputs"], json!([]));
            assert!(
                state["readiness_holds"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
            );
            assert!(
                !rig.trace
                    .text()
                    .contains(&format!("[session-strategy] channel={id}"))
            );
            let notices: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM message_outbox WHERE source='retained_input_notice'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(notices, 0);
        }
    }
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

/// The start, now on a pane whose turn ended, runs once as its own turn with no other wake: one
/// paste and Enter, one completed receipt, and an empty queue.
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
async fn a_codex_busy_start_uses_its_bound_rollout_without_waiting_for_its_end_pg() {
    codex_pg(
        "a_codex_busy_start_uses_its_bound_rollout_without_waiting_for_its_end_pg",
        7_772_213,
        Rollout::BindingFirst,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_codex_start_waits_unsent_when_its_late_read_is_torn_pg() {
    codex_pg(
        "a_claimed_codex_start_waits_unsent_when_its_late_read_is_torn_pg",
        7_772_210,
        Rollout::LateTorn,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_codex_start_unwinds_before_its_late_busy_paste_pg() {
    codex_pg(
        "a_claimed_codex_start_unwinds_before_its_late_busy_paste_pg",
        7_772_225,
        Rollout::LateBusy,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_busy_start_joins_through_other_and_unnamed_ends_pg() {
    codex_pg(
        "a_codex_busy_start_joins_through_other_and_unnamed_ends_pg",
        7_772_202,
        Rollout::ForeignEnds,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_runs_after_its_turns_own_abort_pg() {
    codex_pg(
        "a_codex_start_runs_after_its_turns_own_abort_pg",
        7_772_204,
        Rollout::OwnAbort,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_codex_start_joins_once_its_busy_rollout_is_proven_pg() {
    codex_pg(
        "a_held_codex_start_joins_once_its_busy_rollout_is_proven_pg",
        7_772_221,
        Rollout::RecoveredBusy,
    )
    .await;
}
