//! Owned fronts into an idle Claude pane through the drive and the provider's own observer, whose
//! transcript is found as the live path finds it: by the account's home or the pane's binding.
use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::tui_prompt_dedupe::{TuiRuntimeBinding, register_tmux_runtime_binding};
use std::io::Write;
use std::sync::mpsc::{RecvTimeoutError, Sender};

use crate::services::claude_tui::input::submission::tests::wait;
use crate::services::discord::router::message_handler::provider_dispatch::{
    CLAUDE_LEGACY_PROBE, ClaudeLegacyProbe,
};
use crate::test_support::wait::{WAIT_CAP, join_within};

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
            write_answer(&transcript, &n.to_string());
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
    let rows = fs::read_to_string(transcript).unwrap();
    rows.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|row| row["type"] == "user" && row["message"]["content"] == body)
    })
}

/// The AI turn's answer `n`, then the turn's end.
fn write_answer(transcript: &Path, n: &str) {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(transcript)
        .unwrap();
    let answer = ASSISTANT.replace("{n}", n);
    writeln!(file, "{answer}\n{}", IDLE.trim_end()).unwrap();
}

/// An idle turn read on a scoped thread under the test's token, handing back its result or panic.
/// An unfinished turn is cancelled; a reader that does not end in time ends the test process.
struct ScopedTurn<'scope, T> {
    reader: Option<std::thread::ScopedJoinHandle<'scope, ()>>,
    cancel: Arc<CancelToken>,
    ended: std::sync::mpsc::Receiver<std::thread::Result<T>>,
    result: Option<std::thread::Result<T>>,
    renderer: std::path::PathBuf,
    enter: usize,
}

impl<'scope, T: Send + 'scope> ScopedTurn<'scope, T> {
    fn spawn<'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        rig: &Rig,
        turn: impl FnOnce(Arc<CancelToken>) -> T + Send + 'scope,
    ) -> Self {
        let (cancel, (done, ended)) = (fresh(), std::sync::mpsc::channel());
        // Counted before the reader can send this turn's Enter.
        let renderer = rig.renderer.clone();
        let enter = enters(&renderer) + 1;
        let token = cancel.clone();
        let reader = scope.spawn(move || {
            let turn = std::panic::AssertUnwindSafe(|| turn(token));
            let _ = done.send(std::panic::catch_unwind(turn));
        });
        Self {
            reader: Some(reader),
            cancel,
            ended,
            result: None,
            renderer,
            enter,
        }
    }

    fn is_finished(&self) -> bool {
        self.reader
            .as_ref()
            .is_some_and(|reader| reader.is_finished())
    }

    fn recorded(&self, transcript: &Path) -> bool {
        enters(&self.renderer) >= self.enter && user_row_landed(&self.renderer, transcript)
    }

    /// Answers `n` once the pane recorded this turn's Enter and the user row of its last paste. A
    /// turn that ended first gets no answer: its panic, or this one, fails the test.
    fn answer(&mut self, n: &str) {
        let transcript = self.renderer.join("transcript");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !self.recorded(&transcript) {
            assert!(
                std::time::Instant::now() < deadline,
                "Enter {}'s user row never came",
                self.enter
            );
            if self.ended_within(Duration::from_millis(20)) && !self.recorded(&transcript) {
                if let Err(panic) = self.collect(WAIT_CAP) {
                    std::panic::resume_unwind(panic);
                }
                panic!("the turn ended before Enter {}'s user row", self.enter);
            }
        }
        write_answer(&transcript, n);
    }

    fn finish(mut self) -> T {
        let ended = self.ended_within(Duration::from_secs(60));
        assert!(ended, "the answered turn's read never ended");
        match self.collect(WAIT_CAP) {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

impl<T> ScopedTurn<'_, T> {
    /// Whether the reader handed back its result within `wait`; the result is kept for `collect`.
    fn ended_within(&mut self, wait: Duration) -> bool {
        if self.result.is_none() {
            match self.ended.recv_timeout(wait) {
                Ok(result) => self.result = Some(result),
                Err(RecvTimeoutError::Timeout) => return false,
                Err(RecvTimeoutError::Disconnected) => {}
            }
        }
        true
    }

    /// The reader's result once its body has returned, which drops its sender. The scope joins the
    /// reader, so one still running `cap` after it ended ends the test process.
    fn collect(&mut self, cap: Duration) -> std::thread::Result<T> {
        self.reader = None;
        if matches!(self.ended.recv_timeout(cap), Err(RecvTimeoutError::Timeout)) {
            end_process(&format!(
                "an idle turn's reader still ran {cap:?} after its turn ended"
            ));
        }
        self.result
            .take()
            .unwrap_or_else(|| Err(Box::new("an idle turn's reader ended without a result")))
    }
}

impl<T> Drop for ScopedTurn<'_, T> {
    fn drop(&mut self) {
        if self.reader.is_some() {
            self.cancel
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
            if !self.ended_within(Duration::from_secs(20)) {
                end_process("an idle turn's reader ignored its cancel for 20s");
            }
            if let Err(panic) = self.collect(WAIT_CAP)
                && !std::thread::panicking()
            {
                std::panic::resume_unwind(panic);
            }
        }
    }
}

/// Fails the test from a scoped reader that will not end: it can be neither detached nor killed,
/// and the scope would join it forever. Output capture is bypassed.
fn end_process(why: &str) -> ! {
    let _ = writeln!(std::io::stderr(), "{why}; ending the test process");
    std::process::exit(101);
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

#[test]
fn queued_and_new_busy_arrivals_merge_once_before_the_idle_turns_row_handoff() {
    busy_arrival_before_row_handoff(true, false);
}

fn busy_arrival_before_row_handoff(merge: bool, missing: bool) {
    use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};
    use poise::serenity_prelude::{MessageId, UserId};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    fs::create_dir_all(generation.parent().unwrap()).unwrap();
    fs::write(generation, "1").unwrap();
    let rig = rig(
        "oi-busy-arrival",
        7_272_797,
        "normal",
        view("", false),
        IDLE,
    );
    let session = uuid::Uuid::new_v4().to_string();
    rehydrate(&rig, &session);
    let elsewhere = tempfile::tempdir().unwrap();
    let (asks, asked) = std::sync::mpsc::channel::<(Front, Settled)>();
    let mailbox = rig.mailbox.clone();
    let idle: Handoff = Arc::new(move |front| {
        let (mailbox, asks) = (mailbox.clone(), asks.clone());
        Box::pin(async move {
            mailbox
                .restore_active_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(front.1.author_id),
                    MessageId::new(front.1.message_id),
                )
                .await;
            let (settled, answer) = tokio::sync::oneshot::channel();
            asks.send((front, settled)).map_err(|e| e.to_string())?;
            answer.await.map_err(|e| e.to_string())?
        })
    });
    let mut drive = owner_drive(
        (rig.mailbox.clone(), None),
        (ProviderKind::Claude, rig.channel),
        idle,
        None,
    );
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (release_claim, claim_gate) = tokio::sync::oneshot::channel();
    let claim_gate = Arc::new(std::sync::Mutex::new(Some(claim_gate)));
    let (claim_entered, on_claim) = std::sync::mpsc::channel();
    let (record, handoff) = (seen.clone(), drive.handoff.clone());
    Arc::get_mut(&mut drive).unwrap().handoff = Arc::new(move |front| {
        let (record, handoff) = (record.clone(), handoff.clone());
        let gate = if merge && front.1.message_id == 1_567_441_638_974_947_377 {
            claim_gate.lock().unwrap().take()
        } else {
            None
        };
        let entered = claim_entered.clone();
        Box::pin(async move {
            let id = front.1.message_id;
            if let Some(gate) = gate {
                let _ = entered.send(());
                let _ = gate.await;
            }
            let result = handoff(front).await;
            record.lock().unwrap().push((id, result.clone()));
            result
        })
    });
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().mailboxes = rig._registry.clone();
    let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &ProviderKind::Claude,
        &shared.token_hash,
        None,
    );
    let queue = crate::services::turn_orchestrator::v2_queue(
        &persistence,
        poise::serenity_prelude::ChannelId::new(rig.channel),
    )
    .unwrap();
    rig.runtime.block_on(async {
        rig.mailbox.v2_adopt(queue.0, queue.1).await.unwrap();
        assert!(matches!(
            admit(&rig.mailbox, &rig.original, rig.ticket.clone()).await,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
    });
    shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (release_pass, first_pass) = tokio::sync::oneshot::channel();
    let first_pass = std::sync::Mutex::new(Some(first_pass));
    let (settled, on_settled) = std::sync::mpsc::channel();
    Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
        let settled = settled.clone();
        let first_pass = first_pass.lock().unwrap().take();
        Box::pin(async move {
            let _ = settled.send(());
            if let Some(first_pass) = first_pass {
                let _ = first_pass.await;
            }
        })
    }));
    {
        let _entered = rig.runtime.enter();
        crate::services::discord::queue_io::input_owner::drive::wake(drive.clone());
    }
    let first = asked
        .recv_timeout(Duration::from_secs(20))
        .expect("A's idle handoff");
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        rig.channel,
        None,
        7,
        rig.original.message_id,
        1,
        PROMPT.into(),
        Some(session.clone()),
        Some(rig.name.clone()),
        None,
        None,
        0,
    );
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    save_inflight_state(&row).unwrap();
    let at = (session.as_str(), elsewhere.path());
    std::thread::scope(|scope| {
        let mut first = ScopedTurn::spawn(scope, &rig, |cancel| {
            idle_turn(&rig, at, cancel, first, |_| None)
        });
        struct CloseOnUnwind(std::path::PathBuf);
        impl Drop for CloseOnUnwind {
            fn drop(&mut self) {
                if let Ok(mut file) = fs::OpenOptions::new().append(true).open(&self.0) {
                    let _ = writeln!(file, "{}", IDLE.trim_end());
                }
            }
        }
        let _close = CloseOnUnwind(rig.transcript());
        on_settled
            .recv_timeout(Duration::from_secs(20))
            .expect("A settled before turn end");
        assert!(
            !first.is_finished(),
            "A's observer still owns its running AI turn"
        );
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(rig.transcript())
            .unwrap();
        writeln!(file, "{}", BUSY.trim_end()).unwrap();
        if missing {
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);
        }
        let id = 1_567_441_638_974_947_378;
        let channel = poise::serenity_prelude::ChannelId::new(rig.channel);
        let mut release_pass = Some(release_pass);
        if merge {
            let older =
                crate::services::discord::router::response_format::build_race_requeued_intervention(
                    UserId::new(7),
                    MessageId::new(id - 1),
                    "older queued input",
                    true,
                    None,
                    false,
                    true,
                    vec![],
                );
            let intake = crate::services::discord::queue_io::input_ingress::ADOPTS.scope(
                true,
                crate::services::discord::queue_io::mailbox_enqueue_observed_intervention(
                    &shared,
                    &ProviderKind::Claude,
                    channel,
                    older,
                    None,
                ),
            );
            assert!(rig.runtime.block_on(intake).enqueued);
            release_pass.take().unwrap().send(()).unwrap();
            on_claim
                .recv_timeout(Duration::from_secs(20))
                .expect("older front's handoff in flight");
            assert!(
                rig.runtime
                    .block_on(
                        rig.mailbox
                            .v2_request(|slot| Ok(slot.as_ref().unwrap().front_outstanding()))
                    )
                    .unwrap()
            );
            assert!(
                rig.snapshot()["head_injection"].is_null(),
                "no attempt before the claim"
            );
        }
        let second =
            crate::services::discord::router::response_format::build_race_requeued_intervention(
                UserId::new(7),
                MessageId::new(id),
                "B arrived during A",
                true,
                None,
                false,
                true,
                vec![],
            );
        let intake = crate::services::discord::queue_io::input_ingress::ADOPTS.scope(
            true,
            crate::services::discord::queue_io::mailbox_enqueue_observed_intervention(
                &shared,
                &ProviderKind::Claude,
                channel,
                second,
                None,
            ),
        );
        let intake = rig.runtime.block_on(intake);
        assert!(
            intake.enqueued,
            "B committed through the real ingress: {intake:?}"
        );
        if merge {
            release_claim.send(()).unwrap();
        } else {
            release_pass.take().unwrap().send(()).unwrap();
        }
        let busy_settled = on_settled.recv_timeout(Duration::from_secs(20));
        let before_end = rig.events();
        let kept = rig.snapshot();
        first.answer("A");
        let (result, _) = first.finish();
        assert_eq!(result, Ok(()), "A's observer completes once");
        println!(
            "BUSY_ARRIVAL merge={merge} B_settled={busy_settled:?} handoffs={:?}",
            seen.lock().unwrap()
        );
        assert!(
            busy_settled.is_ok(),
            "the arrival wake must service B before A ends"
        );
        if missing {
            assert_eq!(
                before_end.iter().filter(|e| *e == "paste").count(),
                1,
                "no key for an unobserved pane"
            );
            assert_eq!(kept["items"].as_array().unwrap().len(), 1);
            assert!(kept["head_injection"].is_null());
            assert!(
                seen.lock().unwrap()[1]
                    .1
                    .as_ref()
                    .unwrap_err()
                    .contains("TranscriptUnavailable")
            );
            rehydrate(&rig, &session);
            rig.runtime.block_on(rig.mailbox.finish_turn(
                crate::services::turn_orchestrator::QueuePersistenceContext::new(
                    &ProviderKind::Claude,
                    "input-owner-dispatch",
                    None,
                ),
            ));
            {
                let _entered = rig.runtime.enter();
                crate::services::discord::queue_io::input_owner::drive::wake(drive.clone());
            }
            let next = asked
                .recv_timeout(Duration::from_secs(20))
                .expect("B's one idle start after A ends");
            std::thread::scope(|scope| {
                let mut next = ScopedTurn::spawn(scope, &rig, |cancel| {
                    idle_turn(&rig, at, cancel, next, |_| None)
                });
                let _close = CloseOnUnwind(rig.transcript());
                let settled = on_settled.recv_timeout(Duration::from_secs(20));
                next.answer("B");
                assert_eq!(next.finish().0, Ok(()));
                assert!(settled.is_ok(), "B's idle submit settled once");
            });
            rig.runtime.block_on(rig.mailbox.finish_turn(
                crate::services::turn_orchestrator::QueuePersistenceContext::new(
                    &ProviderKind::Claude,
                    "input-owner-dispatch",
                    None,
                ),
            ));
            {
                let _entered = rig.runtime.enter();
                crate::services::discord::queue_io::input_owner::drive::wake(drive.clone());
            }
            on_settled.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(
                seen.lock().unwrap().len(),
                3,
                "A, B refused busy, B's one idle start"
            );
            assert!(asked.try_recv().is_err(), "B never starts a second time");
            assert_eq!(rig.events().iter().filter(|e| *e == "paste").count(), 2);
            assert!(rig.snapshot()["items"].as_array().unwrap().is_empty());
            return;
        }
        let handed = seen.lock().unwrap();
        assert_eq!(handed.len(), 2, "exactly one handoff for A and the B unit");
        assert!(
            handed.iter().all(|(_, result)| result.is_ok()),
            "{handed:?}"
        );
        let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
        assert!(body.contains("B arrived during A"), "{body}");
        if merge {
            assert!(
                body.find("older queued input").unwrap() < body.find("B arrived during A").unwrap(),
                "{body}"
            );
        }
        let pastes = before_end.iter().filter(|event| *event == "paste").count();
        assert_eq!(
            pastes, 2,
            "A then B each pasted once before A ended; queue={kept}"
        );
        assert!(kept["items"].as_array().unwrap().is_empty(), "{kept}");
        assert!(kept["head_injection"].is_null(), "{kept}");
        assert_eq!(kept["retained_inputs"], json!([]));
        drop(handed);
        rig.runtime.block_on(rig.mailbox.finish_turn(
            crate::services::turn_orchestrator::QueuePersistenceContext::new(
                &ProviderKind::Claude,
                "input-owner-dispatch",
                None,
            ),
        ));
        {
            let _entered = rig.runtime.enter();
            crate::services::discord::queue_io::input_owner::drive::wake(drive.clone());
        }
        on_settled
            .recv_timeout(Duration::from_secs(20))
            .expect("turn-end wake settled");
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "the turn end never starts B again"
        );
        assert!(asked.try_recv().is_err(), "no second idle start");
        assert_eq!(
            rig.events(),
            before_end,
            "no duplicate keys after the turn end"
        );
    });
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);
}

#[derive(Clone)]
struct SettlementProbe {
    settled: std::sync::mpsc::Sender<()>,
    created: Arc<std::sync::atomic::AtomicUsize>,
}

static SETTLEMENT_PROBES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<u64, SettlementProbe>>,
> = std::sync::OnceLock::new();

pub(crate) fn observe_settlement(channel: u64, previous: Option<Owed>) -> Option<Owed> {
    let probe = SETTLEMENT_PROBES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(&channel)
        .cloned();
    let Some(probe) = probe else {
        return previous;
    };
    probe
        .created
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Some(Arc::new(move || {
        let (probe, previous) = (probe.clone(), previous.clone());
        Box::pin(async move {
            if let Some(previous) = previous {
                previous().await;
            }
            let _ = probe.settled.send(());
        })
    }))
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
    let claim = rig.claim(&front).expect("granted front");
    let owner = OwnerTurn {
        mailbox: rig.mailbox.clone(),
        runtime: None,
        claim,
        settled,
        origin: InputOrigin::Discord,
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
        cache_ttl_minutes: None,
        dispatch_type: None,
        force_fresh: false,
        submission: None,
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    if let Some(driver) = driver(&sender) {
        *CLAUDE_LEGACY_PROBE.lock().unwrap() = Some((rig.channel, driver));
    }
    let _entered = rig.runtime.enter();
    let result = execute_owned(turn, sender, owner);
    (result, receiver.try_iter().collect())
}

/// After a person's turn ends, one wake hands two queued inputs to an idle pane whose transcript only
/// its binding names: in order, each pasted, entered and answered once, then nothing more.
#[test]
fn an_idle_pane_takes_each_queued_front_once_through_its_own_observer() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("oi-idle-d2", 7_272_595, "normal", view("", false), BUSY);
    let second: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":rig.original.message_id + 1,"channel_id":rig.channel,
        "source_message_ids":[rig.original.message_id + 1],"queued_generation":1,
        "text":"second question"}))
    .unwrap();
    let admitted = admit(&rig.mailbox, &second, AdmissionTicket::new());
    rig.runtime.block_on(admitted);
    let session = uuid::Uuid::new_v4().to_string();
    let elsewhere = tempfile::tempdir().unwrap();
    let (fronts, inbox) = std::sync::mpsc::channel::<(Front, Settled)>();
    let fronts = std::sync::Mutex::new(fronts);
    let idle: Handoff = Arc::new(move |front| {
        let (settled, answer) = tokio::sync::oneshot::channel();
        let sent = fronts.lock().unwrap().send((front, settled));
        Box::pin(async move {
            sent.map_err(|e| e.to_string())?;
            answer.await.map_err(|e| e.to_string())?
        })
    });
    let drive = owner_drive(
        (rig.mailbox.clone(), None),
        (ProviderKind::Claude, rig.channel),
        idle,
        None,
    );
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
    assert!(
        inbox.recv_timeout(Duration::from_secs(3)).is_err(),
        "nothing more is handed on"
    );
    let snapshot = rig.snapshot();
    assert!(
        snapshot["items"].as_array().unwrap().is_empty(),
        "{snapshot}"
    );
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&rig.name);
}

struct RestoreObserverRegistry(Option<Arc<crate::services::discord::health::HealthRegistry>>);

impl Drop for RestoreObserverRegistry {
    fn drop(&mut self) {
        let restored = self
            .0
            .take()
            .unwrap_or_else(|| Arc::new(crate::services::discord::health::HealthRegistry::new()));
        crate::services::discord::health::runtime_registry::publish_runtime_registry(&restored);
    }
}

struct AttachedOwner {
    rig: Rig,
    shared: Arc<crate::services::discord::SharedData>,
    home: std::path::PathBuf,
    drive: Arc<Drive>,
    fronts: Inbox,
    passes: std::sync::mpsc::Receiver<()>,
    wakes: Arc<std::sync::atomic::AtomicUsize>,
    // Restore the prior registry after this fixture's runtime has stopped.
    _registry_restore: RestoreObserverRegistry,
}

impl AttachedOwner {
    fn new(name: &str, channel: u64, transcript: &str) -> Self {
        let registry_restore = RestoreObserverRegistry(
            crate::services::discord::health::runtime_registry::runtime_registry(),
        );
        let empty = Arc::new(crate::services::discord::health::HealthRegistry::new());
        crate::services::discord::health::runtime_registry::publish_runtime_registry(&empty);
        drop(empty);
        let mut rig = rig(name, channel, "normal", view("", false), transcript);
        let entered = rig.runtime.enter();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let mailbox = shared.mailbox(poise::serenity_prelude::ChannelId::new(channel));
        drop(entered);
        let path = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("claude/input-owner-attached")
            .join(format!("{channel}.json"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        rig.runtime.block_on(async {
            mailbox
                .v2_adopt(path, "attached-owner".into())
                .await
                .unwrap();
            let accepted = admit(&mailbox, &rig.original, rig.ticket.clone()).await;
            assert!(matches!(
                accepted,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
        });
        rig.mailbox = mailbox;
        let (drive, fronts) = rig.drive();
        let (finished, passes) = std::sync::mpsc::channel();
        let settled = Arc::new(std::sync::Mutex::new(finished));
        let drive = Arc::new(Drive {
            notice: None,
            mailbox: drive.mailbox.clone(),
            channel,
            handoff: drive.handoff.clone(),
            settled: Some(Arc::new(move || {
                settled.lock().unwrap().send(()).unwrap();
                Box::pin(async {})
            })),
        });
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (wake_drive, counted) = (drive.clone(), wakes.clone());
        crate::services::discord::tui_prompt_relay::rehydration::OBSERVER_KICKOFF_FOR_TESTS
            .lock()
            .unwrap()
            .insert(
                channel,
                Arc::new(move || {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    crate::services::discord::queue_io::input_owner::drive::wake(
                        wake_drive.clone(),
                    );
                }),
            );
        let home = rig.f.root.path().join("observer-home");
        Self {
            rig,
            shared,
            home,
            drive,
            fronts,
            passes,
            wakes,
            _registry_restore: registry_restore,
        }
    }

    fn attach(&self) -> bool {
        let _entered = self.rig.runtime.enter();
        let pass = crate::services::discord::tui_prompt_relay::rehydrate_owner_pane_for_tests(
            &self.shared,
            &self.rig.name,
            self.rig.channel,
            &self.home,
        );
        let spawned = pass.is_some();
        if let Some(pass) = pass {
            self.rig.runtime.block_on(pass).unwrap();
        }
        spawned
    }

    fn serve(&self) -> Result<(), String> {
        self.serve_before(|| {})
    }

    fn serve_before(&self, before_refusal: impl FnOnce()) -> Result<(), String> {
        let (front, settled) = self
            .fronts
            .recv_timeout(Duration::from_secs(10))
            .expect("the owner's drive hands the front once");
        let claim = self.rig.claim(&front).expect("the real front claim");
        let provider = ProviderKind::Claude;
        let mut owner = self.rig.registration(
            &provider,
            target::Phase::Idle,
            &self.rig.transcript(),
            Execution::LocalTui,
        );
        // The provider builds its real observer; only reading the ensuing AI turn is immediate.
        let observed = {
            let _entered = self.rig.runtime.enter();
            crate::services::claude_tui::hosting::owner_observer(
                (&self.rig.name, &front.1.text, self.rig.channel),
                (None, self.rig.f.root.path()),
                std::sync::mpsc::channel().0,
                Arc::new(CancelToken::new()),
            )
        };
        owner.until_done = observed.map(|_| Box::new(|| Ok(())) as super::super::UntilDone);
        before_refusal();
        self.rig
            .with_turn(&provider, Some(&self.rig.name), |turn, sender| {
                execute_front(turn, sender, claim, owner, settled)
            })
    }

    fn settled(&self) {
        self.finished_pass();
        assert!(self.fronts.try_recv().is_err(), "no additional handoff");
    }

    fn finished_pass(&self) {
        self.passes
            .recv_timeout(Duration::from_secs(10))
            .expect("the drive's settled callback completes the pass");
    }

    fn wakes(&self) -> usize {
        self.wakes.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn keys(&self) -> (usize, usize) {
        let trace = self
            .rig
            .f
            .root
            .path()
            .join(format!("{}-owner/trace", self.rig.name));
        let trace = fs::read_to_string(trace).unwrap_or_default();
        let paste = trace
            .lines()
            .filter(|line| line.contains("paste-buffer"))
            .count();
        let enter = trace
            .lines()
            .filter(|line| line.contains("send-keys") && line.contains(" Enter"))
            .count();
        (paste, enter)
    }
}

impl Drop for AttachedOwner {
    fn drop(&mut self) {
        crate::services::discord::tui_prompt_relay::rehydration::OBSERVER_KICKOFF_FOR_TESTS
            .lock()
            .unwrap()
            .remove(&self.rig.channel);
        crate::services::discord::tui_prompt_relay::rehydration::OBSERVER_WAITING_FOR_TESTS
            .lock()
            .unwrap()
            .remove(&self.rig.channel);
        crate::services::discord::tui_prompt_relay::rehydration::OBSERVER_BUSY_FOR_TESTS
            .lock()
            .unwrap()
            .remove(&self.rig.channel);
        crate::services::discord::tui_prompt_relay::rehydration::OBSERVER_PUBLICATION_FOR_TESTS
            .lock()
            .unwrap()
            .remove(&self.rig.name);
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&self.rig.name);
    }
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

pub(crate) type RootRecoveryLaunch = Box<dyn FnOnce(OwnerTurn, &str) -> Result<(), String>>;

pub(crate) enum RootRecoveryDriveEvent {
    Handoff(u64, Result<(), String>),
    Launch {
        owner: Box<OwnerTurn>,
        text: String,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
}

static ROOT_RECOVERY_DRIVE_PROBES: std::sync::LazyLock<
    Mutex<std::collections::HashMap<ChannelId, Sender<RootRecoveryDriveEvent>>>,
> = std::sync::LazyLock::new(Default::default);

pub(crate) struct RootRecoveryDriveProbe {
    channel: ChannelId,
    created: Arc<std::sync::atomic::AtomicUsize>,
}

impl RootRecoveryDriveProbe {
    pub(crate) fn created(&self) -> usize {
        self.created.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for RootRecoveryDriveProbe {
    fn drop(&mut self) {
        ROOT_RECOVERY_DRIVE_PROBES
            .lock()
            .unwrap()
            .remove(&self.channel);
        SETTLEMENT_PROBES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .remove(&self.channel.get());
    }
}

pub(crate) fn install_root_recovery_drive_probe(
    channel: ChannelId,
) -> (
    RootRecoveryDriveProbe,
    std::sync::mpsc::Receiver<RootRecoveryDriveEvent>,
) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let (settled, _) = std::sync::mpsc::channel();
    let created = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    assert!(
        SETTLEMENT_PROBES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(
                channel.get(),
                SettlementProbe {
                    settled,
                    created: created.clone(),
                },
            )
            .is_none()
    );
    assert!(
        ROOT_RECOVERY_DRIVE_PROBES
            .lock()
            .unwrap()
            .insert(channel, sender)
            .is_none()
    );
    (RootRecoveryDriveProbe { channel, created }, receiver)
}

pub(crate) fn observe_root_recovery_handoff(
    channel: u64,
    message: u64,
    result: &Result<(), String>,
) {
    if let Some(sender) = ROOT_RECOVERY_DRIVE_PROBES
        .lock()
        .unwrap()
        .get(&ChannelId::new(channel))
    {
        let _ = sender.send(RootRecoveryDriveEvent::Handoff(message, result.clone()));
    }
}

thread_local! {
    static ROOT_RECOVERY_LAUNCH: std::cell::RefCell<Option<(ChannelId, RootRecoveryLaunch)>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) struct RootRecoveryLaunchGuard;

impl Drop for RootRecoveryLaunchGuard {
    fn drop(&mut self) {
        ROOT_RECOVERY_LAUNCH.with(|slot| slot.borrow_mut().take());
    }
}

pub(crate) fn install_root_recovery_launch(
    channel: ChannelId,
    launch: RootRecoveryLaunch,
) -> RootRecoveryLaunchGuard {
    ROOT_RECOVERY_LAUNCH.with(|slot| {
        assert!(slot.replace(Some((channel, launch))).is_none());
    });
    RootRecoveryLaunchGuard
}

pub(crate) fn root_recovery_launch(
    channel: ChannelId,
    owner: OwnerTurn,
    text: &str,
) -> Result<OwnerTurn, Result<(), String>> {
    let probe = ROOT_RECOVERY_DRIVE_PROBES
        .lock()
        .unwrap()
        .get(&channel)
        .cloned();
    if let Some(probe) = probe {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        if probe
            .send(RootRecoveryDriveEvent::Launch {
                owner: Box::new(owner),
                text: text.into(),
                reply,
            })
            .is_err()
        {
            return Err(Err("recovery launch observer closed".into()));
        }
        return Err(tokio::task::block_in_place(|| {
            let reply = result.recv_timeout(Duration::from_secs(60));
            reply.unwrap_or_else(|error| Err(error.to_string()))
        }));
    }
    let launch = ROOT_RECOVERY_LAUNCH.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.as_ref()
            .is_some_and(|(wanted, _)| *wanted == channel)
            .then(|| slot.take().unwrap().1)
    });
    match launch {
        Some(launch) => Err(launch(owner, text)),
        None => Ok(owner),
    }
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
        (Some(claim), reply_once(Some(settled))),
    )
}

#[path = "owner_input_idle_tests/metadata_hold.rs"]
mod metadata_hold;
