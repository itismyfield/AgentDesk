//! A Codex start waits, unclaimed or once claimed unsent, while its pane's rollout shows no end of
//! the latest turn's own; that turn's own complete or abort runs it once.
use super::*;
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::discord::queue_io::input_owner;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Stamps the markers and incarnation a spawned Codex pane `name` would carry; its session id.
pub(in super::super) fn execution_proof(name: &str, channel: u64) -> String {
    use crate::services::tmux_common as tc;
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    let proof = tc::session_temp_path(name, "proof");
    fs::create_dir_all(std::path::Path::new(&proof).parent().unwrap()).unwrap();
    tc::write_tmux_owner_marker(name).unwrap();
    tc::host_marker::record_tmux_host_marker(name);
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
    /// No turn ever started: user and tool records and an end with no start prove no end.
    NoStart,
    /// After an ended turn a new start line is torn, then completed, then that turn ends.
    Torn,
    /// Ended at the early read; a turn opens before the late read of the claimed start.
    Late,
    /// The turn's own end, then an unnamed one, then another turn's: only its own end again ends it.
    OwnUnnamed,
    /// A turn runs in the bound rollout while a newer rollout of the same cwd shows an end.
    BindingFirst,
    /// The pane is bound to a rollout of another cwd until it is bound to its own.
    CwdMismatch,
    /// The pane's verified input is blocked until its execution context comes back.
    Verified,
}

/// The start's caller: a `turn/start`, or the routine executor's persistent routine.
#[derive(Clone, Copy, PartialEq, Debug)]
enum By {
    Http,
    Routine,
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
async fn a_held_codex_start_is_retained_when_its_rollout_becomes_unreadable_after_a_pane_turn() {
    if creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::",
        "rollback::native_read::codex::",
        "a_held_codex_start_is_retained_when_its_rollout_becomes_unreadable_after_a_pane_turn"
    )) {
        codex_start_behind_pane_turn(7_772_222, true).await;
    }
}

async fn codex_start_behind_pane_turn(channel: u64, lose_rollout: bool) {
    use crate::services::discord::queue_io::input_owner::drive;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::build(
        channel,
        false,
        ProviderKind::Codex,
        None,
        Some(false),
        None,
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
        assert_eq!(
            next_settle(&mut settled, &rig.trace).await,
            Err(START_WAITS.into())
        );
        let due = rig
            .mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().settle_due()));
        assert_eq!(due.await.unwrap(), None, "the previous deadline is spent");
        let away = rig.transcript.with_extension("away");
        fs::rename(&rig.transcript, &away).unwrap();
        append_at(&away, &answer_for("native-turn", "the pane turn finished"));
        // Two unreadable looks in a row reopen the clock.
        tokio::time::sleep(Duration::from_secs(7)).await;

        let unreadable = rig.state().await;
        let read_at = &unreadable["readiness_holds"][0]["started_at_ms"];
        let started = read_at
            .as_u64()
            .map_or_else(tokio::time::Instant::now, |ms| {
                pinned + Duration::from_millis(ms - epoch)
            });
        tokio::time::pause();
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
