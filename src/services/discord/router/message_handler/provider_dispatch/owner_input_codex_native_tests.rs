//! A Codex start waits, unclaimed or once claimed unsent, while its pane's rollout shows no end of
//! the latest turn's own; that turn's own complete or abort runs it once.
use super::*;
use crate::services::claude_tui::busy_inject::Screen;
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

/// What the start's pane's rollout shows when the start meets it, and how it goes on.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Rollout {
    /// The last turn ended with its own complete: the start runs at once.
    Ended,
    /// A turn runs; another turn's complete and abort and an unnamed complete do not end it.
    Foreign,
    /// A turn runs; an unnamed abort does not end it, its own abort does.
    Aborted,
    /// Ended at the early read; a turn opens before the late read of the claimed start.
    Late,
}

/// The start's caller: a `turn/start`, or the routine executor's persistent routine.
#[derive(Clone, Copy, PartialEq, Debug)]
enum By {
    Http,
    Routine,
}

async fn codex_start(id: u64, by: By, case: Rollout) {
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    const ORIGIN: &str = "G-codex-native";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let codex = ProviderKind::Codex;
    let start = Some(by == By::Routine);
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
    // The staged policy judges a start's delay clock by its read: unread keeps it, a live turn stops it.
    let clock = match (by, case) {
        (By::Http, Rollout::Foreign | Rollout::Late) => Some(false),
        _ => None,
    };
    let _switch =
        clock.map(|_| crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(id));
    let held_causes = |state: &Value| -> Vec<Value> {
        let holds = state["readiness_holds"].as_array().into_iter().flatten();
        holds.map(|hold| hold["cause"].clone()).collect()
    };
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
    let (earlier, ended) = (opening("t0", "earlier prompt"), answer_for("t0", "earlier"));
    // Each step keeps the start waiting; the last record ends the turn it waits on.
    let (begin, steps, end): (String, Vec<(&str, String)>, String) = match case {
        Rollout::Ended => (earlier + &ended, vec![], String::new()),
        Rollout::Late => (earlier + &ended, vec![], answer_for("t2", "late")),
        Rollout::Foreign => (
            opening("native-turn", "native prompt"),
            vec![
                ("another turn's complete", complete(Some("other-turn"))),
                ("another turn's abort", abort(Some("other-turn"))),
                ("an unnamed complete", complete(None)),
            ],
            answer_for("native-turn", "native answer"),
        ),
        Rollout::Aborted => (
            opening("native-turn", "native prompt"),
            vec![("an unnamed abort", abort(None))],
            abort(Some("native-turn")),
        ),
    };
    let mut steps = steps;
    // The routine meets the unnamed end first, so each kind of end is the first one a run reads.
    if (by, case) == (By::Routine, Rollout::Foreign) {
        steps.reverse();
    }
    append(&begin);
    let shim = Shim::install(&rig);
    if case == Rollout::Late {
        let row = discord::runtime_store::discord_inflight_root().unwrap();
        let row = row.join("codex").join(format!("{id}.json"));
        shim.busy_once_claimed(&row, &rig.transcript);
        fs::write(shim.dir.join("busy-rows"), opening("t2", "native prompt")).unwrap();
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
    if case == Rollout::Ended {
        let bridge = bridge_probe(&rig);
        crate::services::discord::queue_io::input_owner::drive::wake(drive);
        codex_runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    crate::services::discord::queue_io::input_owner::drive::wake(drive);
    let held = next_settle(&mut settled, &rig.trace).await;
    let waits = (
        held,
        events(&rig.renderer),
        origin_receipts(&pool, ORIGIN).await,
    );
    let expected = (Err(START_WAITS.to_string()), vec![], vec![]);
    assert_eq!(waits, expected, "{}", rig.trace.text());
    if let Some(timed) = clock {
        let state = rig.state().await;
        let kept: Vec<Value> = timed.then(|| json!("start_unproven")).into_iter().collect();
        assert_eq!(held_causes(&state), kept, "{state}");
    }
    let headless = format!("[session-strategy] channel={id}");
    if case == Rollout::Late {
        assert!(!shim.dir.join("busy-armed").exists(), "no claimed read");
        wait("the held attempt's row cleared", || {
            !discord::runtime_store::discord_inflight_root()
                .unwrap()
                .join("codex")
                .join(format!("{id}.json"))
                .exists()
        });
    } else {
        // Held before its claim: no headless turn began and nothing was posted.
        let started = rig.trace.text().contains(&headless);
        let posted = (rig.mock.written_texts().len(), rig.mock.deleted().len());
        assert_eq!((started, posted), (false, (0, 0)), "{}", rig.trace.text());
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !matches!(answer().await, Ok(Some(InputResult::Accepted { .. }))) {
        assert!(std::time::Instant::now() < deadline, "not accepted again");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for (step, rows) in std::iter::once(("the first read", String::new())).chain(steps) {
        append(&rows);
        // The watch reads the pane twice in this window and hands nothing.
        let again = tokio::time::timeout(Duration::from_secs(5), settled.recv()).await;
        assert!(again.is_err(), "handed after {step}: {again:?}");
        let state = rig.state().await;
        let left = (
            events(&rig.renderer),
            origin_receipts(&pool, ORIGIN).await,
            state["items"].as_array().unwrap().len(),
            state["head_injection"].is_null(),
        );
        assert_eq!(left, (vec![], vec![], 1, true), "after {step}: {state}");
        if case != Rollout::Late {
            assert!(
                !rig.trace.text().contains(&headless),
                "claimed after {step}"
            );
        }
    }
    let bridge = bridge_probe(&rig);
    append(&end);
    codex_runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
    if clock.is_some() {
        let state = rig.state().await;
        assert!(held_causes(&state).is_empty(), "delivered: {state}");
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

#[tokio::test]
async fn a_held_codex_start_waits_twenty_minutes_behind_a_pane_turn() {
    if creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::",
        "rollback::native_read::codex::a_held_codex_start_waits_twenty_minutes_behind_a_pane_turn"
    )) {
        codex_start_behind_pane_turn(7_772_221, false).await;
    }
}

#[tokio::test]
async fn a_held_codex_start_owing_nothing_joins_the_proven_busy_turn_once() {
    use crate::services::discord::queue_io::input_owner::drive;

    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::",
        "rollback::native_read::codex::a_held_codex_start_owing_nothing_joins_the_proven_busy_turn_once"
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
    drive::wake(drive);
    assert_eq!(
        next_settle(&mut settled, &rig.trace).await,
        Err(START_WAITS.into())
    );
    assert!(events(&rig.renderer).is_empty());

    append(&opening("native-turn", "typed directly in the pane"));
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

async fn codex_start_behind_pane_turn(channel: u64, lose_rollout: bool) {
    use crate::services::discord::queue_io::input_owner::{drive, held_watch};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::build(
        channel,
        false,
        ProviderKind::Codex,
        None,
        Some(false),
        Some("G-codex-behind-pane-turn"),
        None,
    );
    let rig = rig.await;
    let _switch = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel);
    let epoch = 1_800_000_000_000;
    let pinned = tokio::time::Instant::now();
    drive::test_clock::pin(channel, epoch);

    let append_at = |path: &Path, rows: &str| {
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    };
    let append = |rows: &str| append_at(&rig.transcript, rows);
    let delay_notices = || {
        rig.mock
            .written_texts()
            .into_iter()
            .filter(|text| text.contains("⏳ 이 입력은"))
            .collect::<Vec<_>>()
    };
    let (drive, mut settled) = rig.drive();
    assert!(drive.notice.is_some());
    drive::wake(drive);
    assert_eq!(
        next_settle(&mut settled, &rig.trace).await,
        Err(START_WAITS.into())
    );
    let held = rig.state().await;
    assert_eq!(
        held["readiness_holds"][0]["cause"], "start_unproven",
        "{held}"
    );

    // The real held watch sees the pane's own turn, which began after the abnormal hold.
    append(&opening("native-turn", "typed directly in the pane"));
    tokio::time::sleep(Duration::from_secs(4)).await;
    tokio::time::pause();
    for elapsed in [
        Duration::from_secs(31),
        Duration::from_secs(91),
        Duration::from_secs(1_078),
    ] {
        tokio::time::advance(elapsed).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tokio::time::resume();
    let waiting = rig.state().await;
    assert_eq!(
        (
            waiting["items"].clone(),
            waiting["retained_inputs"].clone(),
            delay_notices(),
            events(&rig.renderer)
        ),
        (held["items"].clone(), json!([]), vec![], vec![]),
        "the active pane turn keeps the input queued: {waiting}"
    );

    if lose_rollout {
        tokio::time::pause();
        let active = held_watch::advance_to_next_look(channel).await;
        assert_eq!(active.read, Some(Screen::ActiveTurn));
        let due = rig
            .mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().settle_due()));
        assert_eq!(due.await.unwrap(), None, "the previous deadline is spent");
        let away = rig.transcript.with_extension("away");
        fs::rename(&rig.transcript, &away).unwrap();
        append_at(&away, &answer_for("native-turn", "the pane turn finished"));
        // Two unreadable looks in a row reopen the clock.
        let first = held_watch::advance_to_next_look(channel).await;
        let has_hold = rig
            .mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front_hold().is_some()))
            .await
            .unwrap();
        assert!(!has_hold, "one unreadable look does not start a hold");
        let second = held_watch::advance_to_next_look(channel).await;
        for observation in [first, second] {
            assert_eq!(observation.generation, active.generation);
            assert_eq!(json!(observation.message), held["items"][0]["message_id"]);
            assert_eq!(observation.read, Some(Screen::Unknown));
            assert_eq!(observation.verdict, held_watch::Verdict::Keep);
        }

        let unreadable = rig.state().await;
        let read_at = &unreadable["readiness_holds"][0]["started_at_ms"];
        let started_ms = read_at
            .as_u64()
            .expect("two unreadable looks start a new hold");
        assert!(
            started_ms
                > held["readiness_holds"][0]["started_at_ms"]
                    .as_u64()
                    .unwrap()
        );
        let started = pinned + Duration::from_millis(started_ms - epoch);
        let advance_to = |seconds| async move {
            let target = started + Duration::from_secs(seconds);
            tokio::time::advance(target.saturating_duration_since(tokio::time::Instant::now()))
                .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        advance_to(599).await;
        let before_cap = rig.state().await;
        assert_eq!(before_cap["items"], held["items"], "{before_cap}");
        assert_eq!(before_cap["retained_inputs"], json!([]), "{before_cap}");
        assert_eq!(&before_cap["readiness_holds"][0]["started_at_ms"], read_at);
        advance_to(600).await;
        let capped = rig.state().await;
        assert_eq!(
            capped["retained_inputs"].as_array().unwrap().len(),
            1,
            "{capped}"
        );
        assert_eq!(capped["items"], json!([]), "{capped}");
        assert_eq!(
            capped["retained_inputs"][0]["input"]["original"]["message_id"],
            held["items"][0]["message_id"]
        );
        assert!(events(&rig.renderer).is_empty());
        return;
    }

    while settled.try_recv().is_ok() {}
    let bridge = bridge_probe(&rig);
    append(&answer_for("native-turn", "the pane turn finished"));
    assert_eq!(next_settle(&mut settled, &rig.trace).await, Ok(()));
    let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
    assert!(body.contains(PROMPT), "{body}");
    append(&(opening("own-turn", &body) + &answer_for("own-turn", "machine turn finished")));
    tokio::time::timeout(Duration::from_secs(30), bridge)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
    let delivered = rig.state().await;
    assert_eq!(delivered["items"], json!([]), "{delivered}");
    assert_eq!(delivered["retained_inputs"], json!([]), "{delivered}");
    assert!(delay_notices().is_empty());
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
async fn codex_pg(name: &str, id: u64, by: By, case: Rollout) {
    let test =
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::";
    if creator_child(&format!("{test}rollback::native_read::codex::{name}")) {
        codex_start(id, by, case).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_waits_through_other_and_unnamed_ends_pg() {
    let name = "a_codex_start_waits_through_other_and_unnamed_ends_pg";
    codex_pg(name, 7_772_202, By::Http, Rollout::Foreign).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_runs_after_its_turns_own_abort_pg() {
    let name = "a_codex_start_runs_after_its_turns_own_abort_pg";
    codex_pg(name, 7_772_204, By::Http, Rollout::Aborted).await;
}
