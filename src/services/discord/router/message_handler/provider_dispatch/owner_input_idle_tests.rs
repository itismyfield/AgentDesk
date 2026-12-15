//! Owned fronts into an idle Claude pane through the drive and the provider's own observer, whose
//! transcript is found as the live path finds it: by the account's home or the pane's binding.
use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::tui_prompt_dedupe::{TuiRuntimeBinding, register_tmux_runtime_binding};
use std::io::Write;
use std::sync::mpsc::{RecvTimeoutError, Sender};

use crate::services::claude_tui::input::submission::tests::{append_turn_answer, wait};
use crate::services::discord::router::message_handler::provider_dispatch::{
    CLAUDE_LEGACY_PROBE, ClaudeLegacyProbe,
};
use crate::test_support::wait::{WAIT_CAP, join_within, poll_within};

const ASSISTANT: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"answer {n}"}]}}"#;

fn fresh() -> Arc<CancelToken> {
    Arc::new(CancelToken::new())
}

/// The thread answering each Enter. A turn read only ends on its answer, so the reads use its
/// tokens: when it ends before the test is done, it cancels them and the test raises its panic.
struct Answers {
    thread: Option<std::thread::JoinHandle<()>>,
    reads: Arc<std::sync::Mutex<Reads>>,
    done: Option<Sender<()>>,
    exited: std::sync::mpsc::Receiver<()>,
}

#[derive(Default)]
struct Reads {
    tokens: Vec<Arc<CancelToken>>,
    ended: bool,
    finished: bool,
}

/// Cancels every read still waiting on the answering thread once that thread is gone; dropping
/// its sender tells the joining test that the thread has ended.
struct CancelReadsOnExit {
    reads: Arc<std::sync::Mutex<Reads>>,
    _exit: Sender<()>,
}

impl Drop for CancelReadsOnExit {
    fn drop(&mut self) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        reads.ended = true;
        if !reads.finished {
            for token in &reads.tokens {
                token
                    .cancelled
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }
}

impl Answers {
    /// A turn's token, cancelled at once if the answering thread has already ended.
    fn token(&self) -> Arc<CancelToken> {
        let token = fresh();
        let mut reads = self.reads.lock().unwrap();
        if reads.ended && !reads.finished {
            token
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
        }
        reads.tokens.push(token.clone());
        token
    }

    /// Raises the answering thread's panic here once that thread has ended.
    fn check(&mut self) {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            self.finish();
        }
    }

    fn finish(&mut self) {
        self.reads.lock().unwrap().finished = true;
        self.done.take();
        let exited = self.exited.recv_timeout(Duration::from_secs(20));
        let stuck = exited == Err(RecvTimeoutError::Timeout);
        assert!(!stuck, "the answering thread never ended");
        if let Some(thread) = self.thread.take() {
            join_within(thread, WAIT_CAP);
        }
    }
}

/// Each Enter the pane records gets its AI turn: an answer, then the turn's end.
fn answers(rig: &Rig) -> Answers {
    let (renderer, transcript) = (rig.renderer.clone(), rig.transcript());
    let reads = Arc::new(std::sync::Mutex::new(Reads::default()));
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let (exit, exited) = std::sync::mpsc::channel();
    let release = CancelReadsOnExit {
        reads: reads.clone(),
        _exit: exit,
    };
    let thread = std::thread::spawn(move || {
        let _release = release;
        // False once the test has ended; its own assertions then say why.
        let until = |what: &str, ready: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while !ready() {
                assert!(std::time::Instant::now() < deadline, "{what} never came");
                let waited = finished.recv_timeout(Duration::from_millis(20));
                if waited != Err(RecvTimeoutError::Timeout) {
                    return false;
                }
            }
            true
        };
        for n in 1..=2 {
            if !until(&format!("Enter {n}"), &|| enters(&renderer) >= n) {
                return;
            }
            let recorded = || user_row_landed(&renderer, &transcript);
            if !until(&format!("Enter {n}'s user row"), &recorded) {
                return;
            }
            write_answer(&transcript, &n.to_string(), None);
        }
        let read = finished.recv_timeout(Duration::from_secs(60));
        assert!(
            read != Err(RecvTimeoutError::Timeout),
            "the last answer's turn read never ended"
        );
    });
    Answers {
        thread: Some(thread),
        reads,
        done: Some(done),
        exited,
    }
}

fn enters(renderer: &Path) -> usize {
    events(renderer).iter().filter(|e| *e == "Enter").count()
}

/// Whether the pane wrote the user row of its last paste. Enter is recorded before that row; an
/// answer ahead of it leaves the transcript ending Busy, so the turn's read never ends.
fn user_row_landed(renderer: &Path, transcript: &Path) -> bool {
    let body = fs::read_to_string(renderer.join("body")).unwrap();
    let rows = match fs::read_to_string(transcript) {
        Ok(rows) => rows,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(error) => panic!("read transcript: {error}"),
    };
    rows.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|row| row["type"] == "user" && row["message"]["content"] == body)
    })
}

/// The AI turn's answer `n`, then the turn's end.
fn write_answer(transcript: &Path, n: &str, session: Option<&str>) {
    append_turn_answer(transcript, &ASSISTANT.replace("{n}", n), session, IDLE);
}

/// The pane's runtime binding naming `session`, as the relay rehydrates it after each turn ends.
fn rehydrate(rig: &Rig, session: &str) {
    let binding = TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        output_path: rig.transcript().display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session.to_string()),
        last_offset: 0,
        relay_last_offset: None,
    };
    register_tmux_runtime_binding(&rig.name, binding);
    crate::services::claude_tui::readiness::test_support::pre_source(&rig.name, &rig.transcript());
}

/// A Discord turn on the rig's pane for `front`, resuming `session` from a dir without its transcript;
/// `driver` stands in for the provider's driver when the turn launches.
fn idle_turn(
    rig: &Rig,
    (session, dir): (&str, &Path),
    cancel: Arc<CancelToken>,
    (front, settled): (Front, Settled),
    driver: impl FnOnce(&Sender<StreamMessage>) -> Option<ClaudeLegacyProbe>,
) -> (Result<(), String>, Vec<StreamMessage>) {
    start_tmux_turn(
        rig,
        (session, dir),
        cancel,
        (front, settled),
        InputOrigin::Discord,
        driver,
    )
}

fn start_tmux_turn(
    rig: &Rig,
    (session, dir): (&str, &Path),
    cancel: Arc<CancelToken>,
    (front, settled): (Front, Settled),
    origin: InputOrigin,
    driver: impl FnOnce(&Sender<StreamMessage>) -> Option<ClaudeLegacyProbe>,
) -> (Result<(), String>, Vec<StreamMessage>) {
    let claim = rig.claim(&front).expect("granted front");
    let owner = OwnerTurn {
        mailbox: rig.mailbox.clone(),
        runtime: None,
        claim,
        settled,
        origin,
        late: Default::default(),
        recovery: Default::default(),
        refusal: Default::default(),
    };
    let (host, provider) = (TurnHost::Tmux, ProviderKind::Claude);
    let turn = StreamingTurn {
        pool: None,
        registration_origin: None,
        agy_foreground: None,
        shared: None,
        provider: &provider,
        prompt: &front.1.text,
        session_id: Some(session),
        working_dir: dir.to_str().unwrap(),
        system_prompt: None,
        allowed_tools: &[],
        cancel,
        codex_observation: None,

        tmux_session_name: Some(&rig.name),
        teardown: None,
        host: &host,
        channel_id: rig.channel,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        dispatch_type: None,
        force_fresh: false,
        submission: None,
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    if let Some(driver) = driver(&sender) {
        *CLAUDE_LEGACY_PROBE.lock().unwrap() = Some((rig.channel, driver));
    }
    let _entered = rig.runtime.enter();
    let result = execute_owned(turn, sender, owner).map_err(String::from);
    (result, receiver.try_iter().collect())
}

#[test]
fn idle_observer_delivers_the_first_input_before_its_transcript_exists() {
    for stale_exists in [false, true] {
        idle_observer_with_mismatched_restored_binding(stale_exists);
    }
}

fn idle_observer_with_mismatched_restored_binding(stale_exists: bool) {
    use crate::test_support::wait::recv_within;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let home = _root.path().join("claude-home");
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CLAUDE_CONFIG_DIR",
        &home,
    );
    let rig = rig(
        "oi-idle-no-file",
        7_272_593,
        "normal",
        view("", false),
        IDLE,
    );
    let session = uuid::Uuid::new_v4().to_string();
    let restored_dir = tempfile::tempdir().unwrap();
    let live_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        restored_dir.path(),
        &session,
        Some(&home),
    )
    .unwrap();
    fs::create_dir_all(live_path.parent().unwrap()).unwrap();
    let stale_path = rig.renderer.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    if stale_exists {
        fs::write(&stale_path, IDLE).unwrap();
    }
    fs::remove_file(rig.transcript()).unwrap();
    std::os::unix::fs::symlink(&live_path, rig.transcript()).unwrap();
    rehydrate(&rig, &session);
    let mut binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&rig.name).unwrap();
    binding.output_path = stale_path.display().to_string();
    register_tmux_runtime_binding(&rig.name, binding);
    crate::services::claude_tui::readiness::test_support::pre_source(&rig.name, &stale_path);
    assert!(!live_path.exists());

    let mut answering = answers(&rig);
    let (drive, inbox) = rig.drive();
    rig.wake(&drive);
    let front = recv_within(&inbox, WAIT_CAP);
    let cached = if stale_exists {
        uuid::Uuid::new_v4().to_string()
    } else {
        session
    };
    let at = (cached.as_str(), restored_dir.path());
    let (result, sent) = idle_turn(&rig, at, answering.token(), front, |_| None);
    answering.finish();
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);

    assert_eq!(result, Ok(()));
    assert_eq!(enters(&rig.renderer), 1);
    assert!(live_path.is_file());
    assert_eq!(
        fs::read_to_string(&stale_path).ok().as_deref(),
        stale_exists.then_some(IDLE)
    );
    assert!(sent.iter().any(|message| matches!(message,
        StreamMessage::Text { content } if content.contains("answer 1"))));
    assert!(matches!(rig.bind(), TurnBind::Settled(_)));
}

fn admit_second_question(rig: &Rig) {
    let second: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":rig.original.message_id + 1,"channel_id":rig.channel,
        "source_message_ids":[rig.original.message_id + 1],"queued_generation":1,
        "text":"second question"}))
    .unwrap();
    let admitted = admit(&rig.mailbox, &second, AdmissionTicket::new());
    rig.runtime.block_on(admitted);
}

/// After a person's turn ends, one wake hands two queued inputs to an idle pane whose transcript only
/// its binding names: in order, each pasted, entered and answered once, then nothing more.
#[test]
fn an_idle_pane_takes_each_queued_front_once_through_its_own_observer() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("oi-idle-d2", 7_272_595, "normal", view("", false), BUSY);
    admit_second_question(&rig);
    let session = uuid::Uuid::new_v4().to_string();
    let elsewhere = tempfile::tempdir().unwrap();
    let (idle, inbox) = handoff_inbox();
    let (drive, passes) = metadata_hold::observe_pass(owner_drive(
        (rig.mailbox.clone(), None),
        (ProviderKind::Claude, rig.channel),
        idle,
        None,
    ));
    // The person's turn ends; the supervisor's boundary wake is the one event.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(rig.transcript())
        .unwrap();
    writeln!(file, "{}", IDLE.trim_end()).unwrap();
    let mut answering = answers(&rig);
    {
        let _entered = rig.runtime.enter();
        crate::services::discord::queue_io::input_owner::drive::wake(drive);
    }
    let mut handed = Vec::new();
    let mut said = Vec::new();
    while let Ok((front, settled)) = inbox.recv_timeout(Duration::from_secs(15)) {
        handed.push(front.1.text.clone());
        rehydrate(&rig, &session);
        let at = (session.as_str(), elsewhere.path());
        let cancel = answering.token();
        let (result, sent) = idle_turn(&rig, at, cancel, (front, settled), |_| None);
        answering.check();
        assert_eq!(result, Ok(()), "{handed:?}");
        said.extend(sent.into_iter().filter_map(|m| match m {
            StreamMessage::Text { content } => Some(content),
            _ => None,
        }));
        if handed.len() == 2 {
            break;
        }
    }
    answering.finish();
    assert_eq!(handed, [PROMPT, "second question"], "in order, each once");
    let events = rig.events();
    let count = |key: &str| events.iter().filter(|e| *e == key).count();
    assert_eq!((count("paste"), count("Enter")), (2, 2), "{events:?}");
    let answered = |n: &str| said.iter().filter(|text| text.contains(n)).count();
    assert_eq!(
        (answered("answer 1"), answered("answer 2")),
        (1, 1),
        "{said:?}"
    );
    metadata_hold::assert_finished_pass(&passes, &inbox);
    let snapshot = rig.snapshot();
    assert!(
        snapshot["items"].as_array().unwrap().is_empty(),
        "{snapshot}"
    );
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);
}

/// A boot re-adopts a channel's kept V2 queue and wakes its owner drive, which grants the kept front
/// and hands it to the idle start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_boot_recovery_hands_the_kept_front_to_the_owner_drive() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = poise::serenity_prelude::ChannelId::new(7_272_596);
    let persistence = crate::services::discord::queue_dispatch::persistence_context;
    let persisted = persistence(&shared, &shared.provider, channel);
    let queue = crate::services::turn_orchestrator::v2_queue(&persisted, channel).unwrap();
    let kept: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":72_725_961,"channel_id":channel.get(),"source_message_ids":[72_725_961],
        "queued_generation":1,"text":"kept"}))
    .unwrap();
    {
        let before = ChannelMailboxRegistry::default();
        let handle = before.handle(channel);
        handle.v2_adopt(queue.0, queue.1).await.unwrap();
        let _ = admit(&handle, &kept, AdmissionTicket::new()).await;
    }
    let wakes = crate::services::discord::queue_io::cancel_backstop_test_support::owner_wakes;
    let before = wakes(channel);
    recover(&shared, channel).await;
    assert!(wakes(channel) > before, "recovery did not wake the drive");
    let mailbox = shared.mailbox(channel);
    let granted = || {
        mailbox.v2_request(|s| {
            Ok(s.as_ref()
                .is_some_and(|o| o.last_grant_number_for_test() != 0))
        })
    };
    let sample = async || {
        let handed = granted().await.unwrap();
        handed.then_some(()).ok_or_else(|| "front pending".into())
    };
    poll_within(sample, Duration::from_secs(5), "kept front grant")
        .await
        .unwrap();
}

/// Stands in for the live path's driver after it replaced the stale pane: the pane runs again under
/// the channel's account, and the owner's hook writes the created execution's first prompt.
fn relaunch(
    rig: &Rig,
    (session, dir): (&str, &Path),
    sender: &Sender<StreamMessage>,
    cancel: Arc<CancelToken>,
) -> ClaudeLegacyProbe {
    let (name, channel, transcript) = (rig.name.clone(), rig.channel, rig.transcript());
    let (real, socket) = (rig.f.real.clone(), rig.f.socket.clone());
    let (ready, events) = (rig.renderer.join("ready"), rig.renderer.join("events"));
    let (sender, session, dir) = (sender.clone(), session.to_string(), dir.to_path_buf());
    Box::new(move || {
        if events.exists() {
            return Err("a key reached the other account's pane".into());
        }
        let default = crate::services::provider_auth_profile::DEFAULT_PROFILE_ID;
        crate::services::tmux_common::write_tmux_session_auth_profile(&name, default)?;
        fs::remove_file(&ready).map_err(|e| e.to_string())?;
        let pane = format!("={name}:");
        let respawn = [
            "-L",
            &socket,
            "-f",
            "/dev/null",
            "respawn-pane",
            "-k",
            "-t",
            &pane,
        ];
        let status = std::process::Command::new(&real).args(respawn).status();
        status
            .map_err(|e| e.to_string())?
            .success()
            .then_some(())
            .ok_or("respawn failed")?;
        wait("relaunched", || ready.exists());
        let replies = format!("{ASSISTANT}\n{IDLE}");
        fs::write(ready.with_file_name("answer-turns"), replies).map_err(|e| e.to_string())?;
        let hook = scope::launch_hook().ok_or("no owner hook")?;
        let target = scope::created_tmux_target("claude", &name)?;
        let source = json!({"kind":"pre_source","expected_session_id":null,
            "expected_transcript":null,"binding_watermark":null});
        let observe = crate::services::claude_tui::hosting::owner_observer;
        let at = (name.as_str(), PROMPT, channel);
        let until_done = observe(at, (Some(&session), &dir), sender, cancel).ok_or("unobserved")?;
        let path = transcript.display().to_string();
        let submit: scope::CreatedSubmit = Box::new(move |frame| {
            crate::services::claude::first_input::submit_created(&path, 0, &name, &frame).map(drop)
        });
        hook(scope::Lineage::Created, target, source, None, submit)?;
        until_done()
    })
}

/// A live idle pane under another account than the channel's takes no key: the first front goes to
/// the driver's replacement under the channel's account, the second into that pane, each answered once.
#[test]
fn a_pane_under_another_account_is_replaced_before_any_front_is_written() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("oi-idle-acct", 7_272_597, "normal", view("", false), BUSY);
    admit_second_question(&rig);
    crate::services::tmux_common::write_tmux_session_auth_profile(&rig.name, "account-a").unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let elsewhere = tempfile::tempdir().unwrap();
    let (idle, inbox) = handoff_inbox();
    let drive = owner_drive(
        (rig.mailbox.clone(), None),
        (ProviderKind::Claude, rig.channel),
        idle,
        None,
    );
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(rig.transcript())
        .unwrap();
    writeln!(file, "{}", IDLE.trim_end()).unwrap();
    {
        let _entered = rig.runtime.enter();
        crate::services::discord::queue_io::input_owner::drive::wake(drive);
    }
    let (mut handed, mut said) = (Vec::new(), Vec::new());
    while let Ok((front, settled)) = inbox.recv_timeout(Duration::from_secs(15)) {
        handed.push(front.1.text.clone());
        rehydrate(&rig, &session);
        let at = (session.as_str(), elsewhere.path());
        let driver = |sender: &Sender<StreamMessage>| {
            (handed.len() == 1).then(|| relaunch(&rig, at, sender, fresh()))
        };
        let (result, sent) = idle_turn(&rig, at, fresh(), (front, settled), driver);
        assert_eq!(result, Ok(()), "{handed:?}");
        assert!(
            CLAUDE_LEGACY_PROBE.lock().unwrap().is_none(),
            "the driver ran"
        );
        said.extend(sent.into_iter().filter_map(|m| match m {
            StreamMessage::Text { content } => Some(content),
            _ => None,
        }));
        if handed.len() == 2 {
            break;
        }
    }
    assert_eq!(handed, [PROMPT, "second question"], "in order, each once");
    let events = events(&rig.renderer);
    let count = |key: &str| events.iter().filter(|e| *e == key).count();
    assert_eq!((count("paste"), count("Enter")), (2, 2), "{events:?}");
    assert_eq!(count("answer-and-end"), 2, "{events:?}");
    let answered = |n: &str| said.iter().filter(|text| text.contains(n)).count();
    assert_eq!(
        (answered("answer 1"), answered("answer 2")),
        (1, 1),
        "{said:?}"
    );
    let snapshot = rig.snapshot();
    assert!(
        snapshot["items"].as_array().unwrap().is_empty(),
        "{snapshot}"
    );
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);
}

/// Carries the real turn claim into the normal launch hook and its input settlement.
pub(crate) fn claimed_root_recovery_launch(
    owner: OwnerTurn,
    text: &str,
    expected_origin: InputOrigin,
) -> scope::LaunchHook {
    let OwnerTurn {
        mailbox,
        runtime: _,
        claim,
        settled,
        origin,
        ..
    } = owner;
    assert_eq!(
        origin, expected_origin,
        "the real idle claim keeps its input origin"
    );
    let original = &claim.front().1;
    let sources = match original.source_message_ids.as_slice() {
        [] => vec![original.message_id.to_string()],
        ids => ids.iter().map(u64::to_string).collect(),
    };
    let registration = Registration {
        native: None,
        mailbox,
        execution: Execution::LocalTui,
        origin,
        phase: target::Phase::Absent,
        attempt: json!({"nonce":busy_inject::fresh_nonce(),"provider":"claude",
            "target":null,"source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}}),
        sources,
        transcript: std::path::PathBuf::new(),
        program: "tmux".into(),
        herdr: None,
        author: original.author_id.to_string(),
        name: "recovery fixture".into(),
        clock: Arc::new(|| chrono::Utc::now().timestamp_millis().max(0) as u64),
        timing: &busy_inject::TIMING,
        until_done: None,
        native_pin_submitted: None,
        observation: None,
        recovery: Default::default(),
    };
    created(
        registration,
        text.into(),
        (scope::Lineage::Created, None),
        (
            Some(claim),
            reply_once(Some(settled)),
            LaunchAttempt::default(),
        ),
    )
}

#[path = "owner_input_idle_tests/metadata_hold.rs"]
mod metadata_hold;
