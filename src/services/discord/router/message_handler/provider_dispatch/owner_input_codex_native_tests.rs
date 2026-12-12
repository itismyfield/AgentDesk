//! Codex source fixtures and hold deadlines for scheduled inputs.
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

fn append(path: &Path, records: &str) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    std::io::Write::write_all(&mut file, records.as_bytes()).unwrap();
}

fn answer(text: &str) -> String {
    row(
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}}),
    )
}

fn turn_event(kind: &str, turn: &str, text: Option<&str>) -> String {
    row(
        json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn,"root_turn_id":turn,
        "last_agent_message":text}}),
    )
}

/// An HTTP start joins the running native turn; `after_enter` writes, `quiet` after Enter, the rollout
/// records that follow the pasted input. Returns every delivered text, directly or through the outbox.
async fn join_native_turn(
    (test, channel, origin): (&str, u64, &str),
    (quiet, after_enter): (Duration, impl FnOnce(&str) -> String),
) -> Option<Vec<String>> {
    let path =
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::";
    if !creator_child(&format!("{path}rollback::native_read::codex::{test}")) {
        return None;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = IntakeRig::build(
        channel,
        true,
        ProviderKind::Codex,
        Some(pool.clone()),
        Some(false),
        Some(origin),
        None,
    )
    .await;
    let key = discord::adk_session::build_adk_session_key(
        &rig.shared,
        rig.channel,
        &ProviderKind::Codex,
        None,
    )
    .await
    .unwrap();
    discord::inflight::seed_session_row_keyed(&pool, &key, rig.channel.get(), None).await;
    append(
        &rig.transcript,
        &turn_event("task_started", "native-turn", None),
    );
    assert_eq!(rig.mailbox.has_active_turn().await, Ok(false));
    let session = || async {
        let core = rig.shared.core.lock().await;
        core.sessions[&rig.channel].session_id.clone()
    };
    let before = session().await;
    assert!(before.is_some());
    let (completed, bridge) = tokio::sync::oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((rig.channel, completed));
    let (drive, mut settled) = rig.drive();
    input_owner::drive::wake(drive);
    assert_eq!(
        next_settle(&mut settled, &rig.trace).await,
        Ok(()),
        "{}",
        rig.trace.text()
    );
    assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
    let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
    assert!(body.contains(PROMPT), "{body}");
    assert_eq!(rig.state().await["retained_inputs"], json!([]));
    let outbox = pool.clone();
    let worker = tokio::spawn(async move {
        loop {
            let sent = "UPDATE message_outbox SET status = 'sent' WHERE status = 'pending'";
            let _ = sqlx::query(sent).execute(&outbox).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    tokio::time::sleep(quiet).await;
    append(&rig.transcript, &after_enter(&body));
    tokio::time::timeout(Duration::from_secs(90), bridge)
        .await
        .unwrap_or_else(|_| panic!("the joined turn's bridge never ended: {}", rig.trace.text()))
        .unwrap();
    worker.abort();
    // No stale-resume reset, no second attempt and no empty-answer notice.
    assert_eq!(session().await, before, "{}", rig.trace.text());
    assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
    let mut written = rig.mock.written_texts();
    let queued = "SELECT content FROM message_outbox";
    written.extend(
        sqlx::query_scalar::<_, String>(queued)
            .fetch_all(&pool)
            .await
            .unwrap(),
    );
    assert!(
        !rig.trace
            .text()
            .contains("auto-retrying with fresh session"),
        "{}",
        rig.trace.text()
    );
    assert_eq!(origin_receipts(&pool, origin).await, ["completed"]);
    drop(rig);
    pool.close().await;
    db.drop().await;
    Some(written)
}

fn count(written: &[String], answer: &str) -> usize {
    written.iter().filter(|text| text.contains(answer)).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_start_joins_a_native_codex_turn_without_a_mailbox_turn_pg() {
    const ANSWER: &str = "joined native turn answer";
    let test = "http_start_joins_a_native_codex_turn_without_a_mailbox_turn_pg";
    let tail = |_: &str| answer(ANSWER) + &turn_event("task_complete", "native-turn", Some(ANSWER));
    let Some(written) = join_native_turn(
        (test, 7_772_221, "codex-native-origin"),
        (Duration::ZERO, tail),
    )
    .await
    else {
        return;
    };
    // The answer is delivered once, directly or through the outbox, and never a second time.
    assert_eq!(count(&written, ANSWER), 1, "{written:?}");
}

/// The joined turn ends between paste and Enter, so Enter opens a new turn with the input.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_join_whose_turn_ends_before_enter_answers_from_the_new_turn_pg() {
    let test = "a_codex_join_whose_turn_ends_before_enter_answers_from_the_new_turn_pg";
    answers_from_the_new_turn((test, 7_772_222, "codex-race-origin"), Duration::ZERO).await;
}

/// The same race written only after a quiet stretch longer than the old 15 s wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_join_answers_from_the_new_turn_written_after_a_quiet_stretch_pg() {
    let test = "a_codex_join_answers_from_the_new_turn_written_after_a_quiet_stretch_pg";
    let quiet = Duration::from_secs(17);
    answers_from_the_new_turn((test, 7_772_224, "codex-quiet-origin"), quiet).await;
}

async fn answers_from_the_new_turn(at: (&str, u64, &str), quiet: Duration) {
    const OLD: &str = "the ended turn's own answer";
    const NEW: &str = "the new turn's answer to the input";
    let tail = |body: &str| {
        let user = row(
            json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":body}]}}),
        );
        [
            answer(OLD),
            turn_event("task_complete", "native-turn", Some(OLD)),
            turn_event("task_started", "input-turn", None),
            user,
            answer(NEW),
            turn_event("task_complete", "input-turn", Some(NEW)),
        ]
        .concat()
    };
    let Some(written) = join_native_turn(at, (quiet, tail)).await else {
        return;
    };
    assert_eq!(count(&written, OLD), 0, "{written:?}");
    assert_eq!(count(&written, NEW), 1, "{written:?}");
}

/// A Herdr pane has no same-name tmux session: its joined turn ends on its one Done, with no tmux
/// readiness wait reporting that session dead.
#[test]
fn a_herdr_codex_join_ends_on_one_done_without_a_tmux_death_report() {
    use crate::services::agent_protocol::StreamMessage;
    const ANSWER: &str = "herdr joined turn answer";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::after_shared_test_env_lock();
    let workspace = f.root.path().join("herdr-workspace");
    fs::create_dir(&workspace).unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    let rollout = workspace.join(format!("rollout-2026-12-09T00-00-00-{sid}.jsonl"));
    fs::write(&rollout, meta(&sid, &workspace)).unwrap();
    append(&rollout, &turn_event("task_started", "native-turn", None));
    let pane = "AgentDesk-codex-herdr-join-8818";
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        pane,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
            output_path: rollout.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(sid.clone()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let (sender, received) = std::sync::mpsc::channel();
    let cancel = Arc::new(crate::services::provider::CancelToken::new());
    let observe = crate::services::codex_tui::warm_followup::busy_owner_observer(
        (pane, "[User: herdr (ID: 7) · 0a1b2c3d] hi", 7_772_223),
        (&rollout, &sid, Some("native-turn".into())),
        crate::services::session_host::HostKind::Herdr,
        sender,
        cancel,
    )
    .unwrap();
    let tail = answer(ANSWER) + &turn_event("task_complete", "native-turn", Some(ANSWER));
    append(&rollout, &tail);
    let trace = Trace::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(trace.clone())
        .finish();
    let ended = tracing::subscriber::with_default(subscriber, observe);
    assert_eq!(ended, Ok(()), "{}", trace.text());
    let done = |message| match message {
        StreamMessage::Done { result, .. } => Some(result),
        _ => None,
    };
    let dones: Vec<String> = received.try_iter().filter_map(done).collect();
    assert_eq!(dones.len(), 1, "{dones:?}: {}", trace.text());
    assert!(dones[0].contains(ANSWER), "{dones:?}");
    assert!(
        !trace.text().contains("before becoming input-ready"),
        "{}",
        trace.text()
    );
}

/// `await_landing_within` on `records` with no stop, or `None` when it has not returned in 5s.
fn landing_of(
    records: &str,
    own: Option<&str>,
    limits: (Duration, Duration),
) -> Option<(Option<String>, u64)> {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    fs::write(&rollout, records).unwrap();
    let own = own.map(str::to_owned);
    let (sent, landed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let wait = crate::services::codex_tui::busy_inject::await_landing_within;
        let _ = sent.send(wait(
            &rollout,
            (own, 0),
            "[User: x (ID: 7) · 0a1b2c3d]",
            || false,
            limits,
        ));
    });
    landed.recv_timeout(Duration::from_secs(5)).ok()
}

/// A Herdr pane never reads dead: a turn that writes neither the input nor its end still frees the read.
#[test]
fn a_landing_wait_with_no_record_and_no_end_returns_by_its_overall_limit() {
    let limits = (Duration::from_secs(60), Duration::from_millis(300));
    let records = turn_event("task_started", "native-turn", None);
    let landing = landing_of(&records, Some("native-turn"), limits);
    assert_eq!(landing, Some((Some("native-turn".into()), 0)));
}

/// Unrelated records that keep growing the rollout never stretch the wait past its overall limit.
#[test]
fn a_landing_wait_returns_by_its_overall_limit_while_the_rollout_keeps_growing() {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    fs::write(&rollout, turn_event("task_started", "native-turn", None)).unwrap();
    let (writer, done) = (rollout.clone(), Arc::new(AtomicBool::new(false)));
    let stop_writes = done.clone();
    let (finished, stopped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while !stop_writes.load(Ordering::Acquire) {
            append(
                &writer,
                &row(json!({"type":"event_msg","payload":{"type":"token_count"}})),
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = finished.send(());
    });
    let wait = crate::services::codex_tui::busy_inject::await_landing_within;
    let limits = (Duration::from_secs(60), Duration::from_millis(500));
    let (sent, landed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let own = (Some("native-turn".to_owned()), 0);
        let _ = sent.send(wait(
            &rollout,
            own,
            "[User: x (ID: 7) · 0a1b2c3d]",
            || false,
            limits,
        ));
    });
    let landing = landed.recv_timeout(Duration::from_secs(5)).ok();
    done.store(true, Ordering::Release);
    stopped.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(landing, Some((Some("native-turn".into()), 0)));
}

/// A joined turn that ends just before the overall limit keeps its grace for the next turn's input.
#[test]
fn a_landing_wait_keeps_the_grace_of_a_turn_end_seen_just_before_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    let started = turn_event("task_started", "native-turn", None);
    let ended = turn_event("task_complete", "native-turn", Some("old"));
    fs::write(&rollout, &started).unwrap();
    let next = (started.len() + ended.len()) as u64;
    use crate::services::codex_tui::busy_inject::await_landing_within as wait;
    let limits = (Duration::from_millis(1500), Duration::from_millis(400));
    let (sent, landed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let own = (Some("native-turn".to_owned()), 0);
        let header = "[User: x (ID: 7) · 0a1b2c3d]";
        let mut records = [
            ended,
            turn_event("task_started", "input-turn", None),
            row(
                json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":format!("{header} hi")}]}}),
            ),
        ]
        .into_iter();
        let after_read = || {
            if let Some(record) = records.next() {
                append(&rollout, &record);
            }
            false
        };
        let _ = sent.send(wait(&rollout, own, header, after_read, limits));
    });
    let landing = landed.recv_timeout(Duration::from_secs(5)).ok();
    assert_eq!(landing, Some((Some("input-turn".into()), next)));
}

/// With no joined turn known, a named turn's end still starts the grace.
#[test]
fn a_landing_wait_with_no_own_turn_ends_on_a_named_turn_end() {
    let limits = (Duration::from_millis(100), Duration::from_secs(60));
    let records = turn_event("task_complete", "A", Some("done"));
    assert_eq!(landing_of(&records, None, limits), Some((None, 0)));
}

const SCHEDULED_START: u64 = 1_800_000_000_000;

fn scheduled_queue(channel: u64) -> (std::path::PathBuf, String) {
    use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_queue};
    let persistence = QueuePersistenceContext::new(&ProviderKind::Codex, "scheduled-codex", None);
    v2_queue(&persistence, ChannelId::new(channel)).unwrap()
}

fn scheduled_message(channel: u64) -> u64 {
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
    let message = scheduled_message(channel);
    let (mut item, ticket) =
        input_owner::routine::synthetic_original(&message.to_string(), channel, "scheduled", 7)
            .unwrap();
    item.queued_generation = 1;
    let context = json!({"origin":"routine","metadata":{
        "scheduled_message_id":"schedule", "human_input":{"origin_id":"scheduled-origin"}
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
    assert_eq!(owed[0].message_id, scheduled_message(channel));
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
