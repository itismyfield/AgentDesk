//! Codex starts on the pane's own rollout and refuses when the execution cannot be proven.
use super::*;
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::discord::queue_io::input_owner;
use crate::services::session_host;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// A start line Codex has not finished writing, and the rest it writes next.
const TORN_START: (&str, &str) = (
    "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_sta",
    "rted\",\"turn_id\":\"t1\",\"root_turn_id\":\"t1\"}}\n",
);

/// What the start's pane's rollout shows when the start meets it, and how it goes on.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Rollout {
    NoStart,
    Torn,
    LateTorn,
    /// The turn's own end, then an unnamed one, then another turn's: only its own end again ends it.
    OwnUnnamed,
    /// A turn runs in the bound rollout while a newer rollout of the same cwd shows an end.
    BindingFirst,
    /// The pane is bound to a rollout of another cwd until it is bound to its own.
    CwdMismatch,
    /// The pane's verified input is blocked until its execution context comes back.
    Verified,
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
        Some(ORIGIN),
        None,
    );
    let rig = rig.await;
    let clock = matches!(case, Rollout::NoStart | Rollout::LateTorn);
    let _switch =
        clock.then(|| crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(id));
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
        Rollout::LateTorn => (
            earlier + &ended,
            vec![],
            format!("{}{}", TORN_START.1, answer_for("t1", "late")),
        ),
        Rollout::NoStart => (
            String::new(),
            vec![
                (
                    "user and tool records",
                    row(json!({"type":"response_item","payload":{"type":"message",
                        "role":"user","content":[{"type":"input_text","text":"typed"}]}}))
                        + &row(json!({"type":"response_item","payload":{
                            "type":"function_call","name":"shell","arguments":"{}"}})),
                ),
                ("an end with no start", complete(Some("ghost"))),
            ],
            opening("t2", "native prompt") + &answer_for("t2", "native answer"),
        ),
        Rollout::Torn => (
            earlier + &ended + TORN_START.0,
            vec![],
            TORN_START.1.to_string() + &answer_for("t1", "native answer"),
        ),
        Rollout::OwnUnnamed => (
            earlier + &ended + &complete(None),
            vec![("another turn's end", complete(Some("other-turn")))],
            complete(Some("t0")),
        ),
        Rollout::BindingFirst => (
            opening("native-turn", "native prompt"),
            vec![],
            answer_for("native-turn", "native answer"),
        ),
        Rollout::CwdMismatch | Rollout::Verified => (earlier + &ended, vec![], String::new()),
    };
    append(&begin);
    let restore = bend(&rig, id, case);
    let shim = Shim::install(&rig);
    if case == Rollout::LateTorn {
        let row = discord::runtime_store::discord_inflight_root().unwrap();
        let row = row.join("codex").join(format!("{id}.json"));
        shim.rows_once_claimed(&row, &rig.transcript, TORN_START.0);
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
    crate::services::discord::queue_io::input_owner::drive::wake(drive);
    if case == Rollout::BindingFirst {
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
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    let held = next_settle(&mut settled, &rig.trace).await;
    let waits = (
        held,
        events(&rig.renderer),
        origin_receipts(&pool, ORIGIN).await,
    );
    let expected = (Err(TARGET_WAITS.to_string()), vec![], vec![]);
    assert_eq!(waits, expected, "{}", rig.trace.text());
    if clock {
        let state = rig.state().await;
        assert_eq!(
            held_causes(&state),
            vec![json!("start_unproven")],
            "{state}"
        );
    }
    let headless = format!("[session-strategy] channel={id}");
    if case == Rollout::LateTorn {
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
        if case != Rollout::LateTorn {
            assert!(
                !rig.trace.text().contains(&headless),
                "claimed after {step}"
            );
        }
    }
    let bridge = bridge_probe(&rig);
    restore();
    append(&end);
    codex_runs_once(&rig, &pool, ORIGIN, &mut settled, bridge, append).await;
    if clock {
        let state = rig.state().await;
        assert!(held_causes(&state).is_empty(), "delivered: {state}");
    }
    drop(rig);
    pool.close().await;
    db.drop().await;
}

/// Binds Codex pane `name` to the rollout at `path`.
fn bind(name: &str, path: &Path, sid: &str) {
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        name,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(sid.into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
}

/// Bends the pane's source as `case` names, before the start meets it; the returned step puts it
/// back as a person or the runtime would.
fn bend(rig: &IntakeRig, id: u64, case: Rollout) -> Box<dyn FnOnce()> {
    let name = ProviderKind::Codex.build_tmux_session_name(&format!("a1-rollback-{id}"));
    let bound = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&name);
    let sid = bound.and_then(|bound| bound.session_id).unwrap();
    let (path, workspace) = (
        rig.transcript.clone(),
        rig._tmux.root.path().join("workspace"),
    );
    let earlier = opening("t0", "earlier prompt") + &answer_for("t0", "earlier");
    match case {
        Rollout::BindingFirst => {
            let other = uuid::Uuid::new_v4().to_string();
            let newer = path.with_file_name(format!("rollout-2026-11-06T00-00-01-{other}.jsonl"));
            fs::write(newer, meta(&other, &workspace) + &earlier).unwrap();
            Box::new(|| {})
        }
        Rollout::CwdMismatch => {
            let elsewhere = path.with_file_name("rollout-2026-11-06T00-00-02-elsewhere.jsonl");
            fs::write(&elsewhere, meta(&sid, rig._tmux.root.path()) + &earlier).unwrap();
            bind(&name, &elsewhere, &sid);
            Box::new(move || bind(&name, &path, &sid))
        }
        Rollout::Verified => {
            // A rollout marker that claims Codex ownership, with no canonical execution context.
            let crate::services::tui_prompt_dedupe::binding_context::SpawnNonceMarker::Known(nonce) =
                crate::services::tui_prompt_dedupe::binding_context::observe_spawn_nonce_marker(
                    &name,
                )
            else {
                panic!("no spawn nonce");
            };
            let root = crate::config::runtime_root().unwrap();
            let context = root.join(format!("runtime/binding_contexts/codex/{nonce}.json"));
            let parked = context.with_extension("parked");
            fs::rename(&context, &parked).unwrap();
            let marker = session_host::session_temp_path(
                &name,
                session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
            );
            let kept = fs::read(&marker).ok();
            fs::write(&marker, "{\"codex_ownership\":{}}").unwrap();
            let blocked = crate::services::tui_prompt_dedupe::codex_verified_input_blocked;
            assert!(blocked(&name), "the pane's verified input is not blocked");
            Box::new(move || {
                fs::rename(parked, context).unwrap();
                match kept {
                    Some(kept) => fs::write(&marker, kept).unwrap(),
                    None => fs::remove_file(&marker).unwrap(),
                }
                assert!(!blocked(&name), "the pane's verified input stays blocked");
            })
        }
        _ => Box::new(|| {}),
    }
}

/// A start bound for another, label-named pane does not read the channel's session id: with no
/// binding of its own that pane waits, though the channel's rollout shows an end; bound, it goes.
async fn label_pane_reads(id: u64) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let codex = ProviderKind::Codex;
    let rig = IntakeRig::build(
        id,
        false,
        codex.clone(),
        None,
        Some(false),
        Some("G-label"),
        None,
    );
    let rig = rig.await;
    let channel = codex.build_tmux_session_name(&format!("a1-rollback-{id}"));
    let bound = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&channel);
    let sid = bound.and_then(|bound| bound.session_id).unwrap();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&rig.transcript)
        .unwrap();
    let ended = opening("t0", "earlier prompt") + &answer_for("t0", "earlier");
    std::io::Write::write_all(&mut file, ended.as_bytes()).unwrap();
    let label = format!("a1-label-{id}");
    let pane = codex.build_tmux_session_name(&label);
    let workspace = rig._tmux.root.path().join("workspace");
    super::super::super::codex_tests::codex_renderer_in(&rig._tmux, &pane, true, Some(&workspace));
    execution_proof(&pane, id);
    let context = json!({"origin":"headless","synthetic_label":label});
    let waits = super::super::super::super::start_waits;
    let read = waits(&rig.shared, rig.channel, &context, true).await;
    let watched = matches!(read, super::super::super::super::Wait::Watch(..));
    assert!(watched, "the label pane went on by the channel's session");
    bind(&pane, &rig.transcript, &sid);
    let read = waits(&rig.shared, rig.channel, &context, true).await;
    assert!(
        matches!(read, super::super::super::super::Wait::Go),
        "a bound ended pane waits"
    );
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
async fn a_codex_start_on_a_rollout_with_no_start_waits_pg() {
    let name = "a_codex_start_on_a_rollout_with_no_start_waits_pg";
    codex_pg(name, 7_772_206, Rollout::NoStart).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_waits_while_a_new_start_line_is_torn_pg() {
    let name = "a_codex_start_waits_while_a_new_start_line_is_torn_pg";
    codex_pg(name, 7_772_208, Rollout::Torn).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_waits_through_an_unnamed_end_after_its_turns_own_pg() {
    let name = "a_codex_start_waits_through_an_unnamed_end_after_its_turns_own_pg";
    codex_pg(name, 7_772_211, Rollout::OwnUnnamed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_busy_start_uses_its_bound_rollout_without_waiting_for_its_end_pg() {
    let name = "a_codex_busy_start_uses_its_bound_rollout_without_waiting_for_its_end_pg";
    codex_pg(name, 7_772_213, Rollout::BindingFirst).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_waits_while_its_pane_is_bound_to_another_cwd_pg() {
    let name = "a_codex_start_waits_while_its_pane_is_bound_to_another_cwd_pg";
    codex_pg(name, 7_772_215, Rollout::CwdMismatch).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_start_waits_while_its_verified_input_is_blocked_pg() {
    let name = "a_codex_start_waits_while_its_verified_input_is_blocked_pg";
    codex_pg(name, 7_772_216, Rollout::Verified).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_for_a_label_pane_reads_no_channel_session_rollout() {
    let test =
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::";
    let name = "a_start_for_a_label_pane_reads_no_channel_session_rollout";
    if creator_child(&format!("{test}rollback::native_read::codex::{name}")) {
        label_pane_reads(7_772_218).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_codex_start_waits_unsent_when_its_late_read_is_torn_pg() {
    let name = "a_claimed_codex_start_waits_unsent_when_its_late_read_is_torn_pg";
    codex_pg(name, 7_772_210, Rollout::LateTorn).await;
}

const SCHEDULED_START: u64 = 1_800_000_000_000;

fn scheduled_queue(channel: u64) -> (std::path::PathBuf, String) {
    use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_queue};
    let persistence = QueuePersistenceContext::new(&ProviderKind::Codex, "scheduled-codex", None);
    v2_queue(&persistence, ChannelId::new(channel)).unwrap()
}

fn routine_message(channel: u64) -> u64 {
    8_000_000_000_000_000_000 + channel
}

async fn scheduled_at(started: tokio::time::Instant, ms: u64) {
    tokio::time::sleep_until(started + Duration::from_millis(ms)).await;
}

async fn scheduled_snapshot(mailbox: &ChannelMailboxHandle) -> Value {
    mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap()
}

async fn admit_scheduled(mailbox: &ChannelMailboxHandle, channel: u64) {
    let message = routine_message(channel);
    let (mut item, ticket) =
        input_owner::routine::synthetic_original(&message.to_string(), channel, "scheduled", 7)
            .unwrap();
    item.queued_generation = 1;
    let context = json!({"origin":"routine","metadata":{
        "routine_id":"schedule", "human_input":{"origin_id":"scheduled-origin"}
    }});
    mailbox
        .v2_admit_ticket_with_context(item, ticket.as_str().to_owned(), context)
        .await
        .expect("admit scheduled original");
}

fn scheduled_hold_drive(
    mailbox: ChannelMailboxHandle,
    channel: u64,
    reads: [Screen; 3],
    pane_gone: Arc<AtomicBool>,
) -> Arc<input_owner::drive::Drive> {
    use input_owner::held_watch::{arm, readiness::start_clock};
    let actor = mailbox.clone();
    Arc::new(input_owner::drive::Drive {
        notice: None,
        mailbox,
        channel,
        handoff: Arc::new(move |front| {
            let mailbox = actor.clone();
            let pane_gone = pane_gone.clone();
            Box::pin(async move {
                // Model an outstanding first pane read while any boot deadline could fire.
                tokio::time::sleep(Duration::from_millis(500)).await;
                if pane_gone.load(Ordering::Acquire) {
                    return Err("no pane available for the start".into());
                }
                start_clock(&mailbox, channel, &front, Screen::Unknown).await;
                let mut rest = reads.into_iter();
                arm(
                    channel,
                    Box::new(move || {
                        let read = rest.next().unwrap_or(reads[2]);
                        if read == Screen::Gone {
                            pane_gone.store(true, Ordering::Release);
                        }
                        read
                    }),
                );
                mailbox
                    .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                    .await?;
                Err("pane read held the start".into())
            })
        }),
        settled: None,
    })
}

async fn assert_scheduled_retained(mailbox: &ChannelMailboxHandle, channel: u64) {
    let after = scheduled_snapshot(mailbox).await;
    assert_eq!(after["items"], json!([]), "{after}");
    let kept = after["retained_inputs"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{after}");
    assert_eq!(kept[0]["input"]["original"]["text"], "scheduled");
    assert_eq!(kept[0]["disposition"], "known_not_sent");
    let owed = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().owed_drops()))
        .await
        .unwrap();
    assert_eq!(owed.len(), 1, "{after}");
    assert_eq!(owed[0].message_id, routine_message(channel));
    assert_eq!(owed[0].outcome, crate::db::turns::TerminalOutcome::Failed);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_scheduled_start_keeps_its_cap_through_boot_when_the_pane_stays_unreadable() {
    use crate::services::tui_input::human_frame::history::v2::Registry;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_272_805;
    let _on = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel);
    let queue = scheduled_queue(channel);
    input_owner::drive::test_clock::pin(channel, SCHEDULED_START);
    let started = tokio::time::Instant::now();
    {
        let registry = ChannelMailboxRegistry::default();
        let mailbox = registry.handle(ChannelId::new(channel));
        mailbox
            .v2_adopt(queue.0.clone(), queue.1.clone())
            .await
            .unwrap();
        admit_scheduled(&mailbox, channel).await;
        mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                owner.keep_episode(&owner.front().unwrap(), SCHEDULED_START)
            })
            .await
            .unwrap();
        scheduled_at(started, 540_000).await;
    }

    scheduled_at(started, 610_000).await;
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(ChannelId::new(channel));
    input_owner::recovery::recover(
        &mailbox,
        queue,
        Registry::runtime().unwrap(),
        None,
        ("codex", channel, SCHEDULED_START + 610_000),
    )
    .await
    .unwrap();
    // A preclaim failure can end the first drive pass without reading the pane.
    input_owner::drive::wake(Arc::new(input_owner::drive::Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(|_| Box::pin(async { Err("root recovery held".into()) })),
        settled: None,
        notice: None,
    }));
    scheduled_at(started, 610_250).await;
    let after_failure = scheduled_snapshot(&mailbox).await;
    assert_eq!(
        after_failure["items"].as_array().map(Vec::len),
        Some(1),
        "{after_failure}"
    );
    assert_eq!(
        after_failure["retained_inputs"],
        json!([]),
        "{after_failure}"
    );
    // A tick for another due obeys the same guard while no pane read has run.
    mailbox
        .v2_request(|slot| slot.as_mut().unwrap().tick(SCHEDULED_START + 610_250))
        .await
        .unwrap();

    input_owner::drive::wake(scheduled_hold_drive(
        mailbox.clone(),
        channel,
        [Screen::Unknown; 3],
        Arc::default(),
    ));
    scheduled_at(started, 610_500).await;
    let before = scheduled_snapshot(&mailbox).await;
    assert_eq!(
        before["items"].as_array().map(Vec::len),
        Some(1),
        "{before}"
    );
    assert_eq!(before["retained_inputs"], json!([]), "{before}");
    scheduled_at(started, 611_000).await;
    assert_scheduled_retained(&mailbox, channel).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_scheduled_start_reaches_its_cap_when_one_unreadable_look_precedes_pane_loss() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_272_806;
    let _on = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(ChannelId::new(channel));
    let (path, namespace) = scheduled_queue(channel);
    mailbox.v2_adopt(path, namespace).await.unwrap();
    admit_scheduled(&mailbox, channel).await;
    input_owner::drive::test_clock::pin(channel, SCHEDULED_START);
    // Let the blocking probes complete on real time before advancing the cap clock.
    tokio::time::resume();
    let pane_gone = Arc::new(AtomicBool::new(false));
    input_owner::drive::wake(scheduled_hold_drive(
        mailbox.clone(),
        channel,
        [Screen::ActiveTurn, Screen::Unknown, Screen::Gone],
        pane_gone.clone(),
    ));
    use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
    poll_within(
        async || {
            if pane_gone.load(Ordering::Acquire) && !input_owner::held_watch::has_watch(channel) {
                Ok(())
            } else {
                Err("pane loss has not ended the watch".to_owned())
            }
        },
        WAIT_CAP,
        "pane loss",
    )
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(601)).await;
    assert_scheduled_retained(&mailbox, channel).await;
}
