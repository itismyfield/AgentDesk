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

#[tokio::test(start_paused = true)]
async fn first_http_row_mismatch_releases_only_its_claim_for_periodic_recheck() {
    use crate::services::discord::queue_io::input_owner::drive;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 9_884_021;
    let message = 9_884_022;
    let registry = ChannelMailboxRegistry::default();
    let queue = registry.handle(ChannelId::new(channel));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/idle-first-http")
        .join(format!("{channel}.json"));
    queue
        .v2_adopt(path, "idle-first-http".into())
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({
        "channel_id":channel,"message_id":message,"author_id":7,"author_is_bot":true,
        "queued_generation":1,"source_message_ids":[message],"text":"first HTTP input"
    }))
    .unwrap();
    queue
        .v2_admit_ticket_with_context(
            original.clone(),
            "first-http".into(),
            json!({"origin":"headless","source":"ha"}),
        )
        .await
        .unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let (sent, mut delivered) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        mailbox: queue.clone(),
        channel,
        settled: None,
        notice: None,
        handoff: Arc::new({
            let (queue, reads, prior) = (queue.clone(), reads.clone(), Arc::new(AtomicU64::new(0)));
            move |front| {
                let (queue, reads, sent, prior) =
                    (queue.clone(), reads.clone(), sent.clone(), prior.clone());
                Box::pin(async move {
                    let claim = claim_turn(&queue, message, &front).await?.unwrap();
                    let current = claim.number();
                    let previous = prior.swap(current, Ordering::SeqCst);
                    if previous != 0 {
                        let attempt = front.clone();
                        queue
                            .v2_request(move |slot| {
                                let owner = slot.as_mut().unwrap();
                                owner.hold_claimed_front(&attempt, previous)?;
                                assert!(owner.owns_claim(&attempt, current));
                                Ok(())
                            })
                            .await?;
                    }
                    let (settled, answer) = tokio::sync::oneshot::channel();
                    let owner = OwnerTurn {
                        mailbox: queue,
                        claim,
                        settled,
                        runtime: None,
                        origin: InputOrigin::HttpStart,
                        late: Default::default(),
                        recovery: Default::default(),
                        refusal: Default::default(),
                    };
                    let expiry = ["expired_herdr_row_changed", "expired_herdr_start_pending"];
                    if let Some(reason) = expiry.get(reads.fetch_add(1, Ordering::SeqCst)) {
                        owner.defer_expiry(reason).await;
                    } else {
                        owner.complete_locally().await;
                        sent.send(front.1).unwrap();
                    }
                    answer.await.unwrap()
                })
            }
        }),
    });
    drive::wake(drive.clone());
    let arrived = tokio::time::timeout(Duration::from_secs(10), delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(arrived.message_id, message);
    assert_eq!(arrived.text, original.text);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert!(delivered.try_recv().is_err());
    queue
        .v2_request(|slot| {
            let owner = slot.as_ref().unwrap();
            assert!(owner.front().is_none() && !owner.front_outstanding());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn busy_front_reobserves_only_proven_transients_within_one_call() {
    use crate::services::discord::queue_io::input_owner::admission::Admission;
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::discord::shared_state::test_rest::recording_mock;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    use crate::services::discord::queue_io::input_owner::refusal::{Cause, Failure, NoKey};
    for (offset, (refusal, retry)) in [
        (
            Failure::veto(NoKey::new(Cause::WriterBusy, "LockContended")),
            true,
        ),
        (
            Failure::veto(NoKey::new(
                Cause::SourceAuthorityBusy,
                "busy_target_identity_unavailable: source_authority_busy",
            )),
            true,
        ),
        (
            Failure::veto(NoKey::new(Cause::TurnChanged, "TurnChanged")),
            true,
        ),
        (Failure::from("WriteUncertain(\"TurnChanged\")"), false),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 100_000_009_284_210 + offset as u64;
        let id = ChannelId::new(channel);
        let message = channel + 10;
        let mailbox = shared.mailbox(id);
        let path = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join(format!("fast-{channel}.json"));
        mailbox
            .v2_adopt(path, shared.token_hash.clone())
            .await
            .unwrap();
        let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
            "channel_id": channel, "message_id": message, "author_id": 7, "queued_generation": 1,
            "source_message_ids": [message], "text": "busy original", "queue_notice_claimed": false
        }))
        .unwrap();
        assert!(matches!(
            admit(&mailbox, &original, AdmissionTicket::new()).await,
            Admission::Accepted(_)
        ));
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let front = owner.front().unwrap();
                assert!(owner.grant_front(&front)?);
                Ok(front)
            })
            .await
            .unwrap();
        let (log, _rest) = recording_mock(message + 10, channel).await;
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let (result, regrant) = owned_busy::retry_front(&mailbox, front.clone(), |front| {
            attempts += 1;
            let first = attempts == 1;
            let refusal = refusal.clone();
            let queue = mailbox.clone();
            async move {
                assert_eq!(front.1.message_id, message);
                if first {
                    queue
                        .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                        .await?;
                    return Err(refusal);
                }
                let claim = claim_turn(&queue, message, &front).await?.unwrap();
                queue
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().unwrap();
                        Ok(owner.complete_claimed_locally(
                            (claim.front(), claim.number()),
                            claim.followers().len(),
                        ))
                    })
                    .await?
                    .map_err(Failure::from)
            }
        })
        .await;
        assert_eq!(result.is_ok(), retry);
        assert_eq!(regrant.is_some(), retry);
        assert_eq!(attempts, 1 + usize::from(retry));
        assert!(started.elapsed() < Duration::from_secs(1));
        if retry {
            super::super::held_effects::settle(
                (&shared, &ProviderKind::Claude),
                &mailbox,
                channel,
                &front,
                &result,
            )
            .await;
        }
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .all(|(method, _)| method != "POST")
        );
        let remaining = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
            .await
            .unwrap();
        assert_eq!(
            remaining.as_ref().map(|(_, item)| item.message_id),
            (!retry).then_some(message)
        );
    }
}

#[test]
fn busy_owner_with_no_recovery_row_does_not_wait_for_another_channel() {
    busy_restart_case(7_272_817, false, false);
}

#[test]
fn busy_owner_pastes_one_attachment_without_a_queue_notice() {
    busy_restart_case(7_273_217, false, true);
}

#[test]
fn busy_owner_keeps_the_front_while_its_channel_recovers() {
    busy_restart_case(7_272_911, true, false);
}

fn busy_restart_case(channel: u64, recovering: bool, one_upload: bool) {
    use super::super::root_recovery_probe::{SETTLEMENT_PROBES, SettlementProbe};
    use crate::services::discord::queue_dispatch::persistence_context;
    use crate::services::discord::router::message_handler::{owner_recover, owner_wake};
    use crate::services::discord::shared_state::RestartWork;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use crate::test_support::wait::recv_within;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig(
        &format!("oi-hold-{channel}"),
        channel,
        "normal",
        view("", false),
        BUSY,
    );
    let id = ChannelId::new(channel);
    let mock = discord_mock::DiscordMockState::new();
    let mut shared = {
        let _runtime = rig.runtime.enter();
        crate::services::discord::make_shared_data_for_tests()
    };
    let runtime = Arc::get_mut(&mut shared).unwrap();
    runtime.mailboxes = rig._registry.clone();
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    fs::create_dir_all(generation.parent().unwrap()).unwrap();
    fs::write(generation, "7").unwrap();
    runtime.restart.current_generation = 7;
    let candidate = if recovering {
        id
    } else {
        ChannelId::new(channel + 100)
    };
    runtime.register_restart_recovery([
        (candidate, RestartWork::History),
        (candidate, RestartWork::Queue),
    ]);
    assert!(!runtime.catch_up_scan_in_progress.contains_key(&candidate));
    assert!(runtime.channel_restart_recovery_pending(candidate));
    runtime
        .restart
        .reconcile_done
        .store(false, Ordering::Release);

    mock.allow_channel(channel);
    let server = rig.runtime.block_on(async {
        let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
        let context = discord_mock::serenity_context(proxy, gateway).await;
        assert!(shared.http.cached_serenity_ctx.set(context).is_ok());
        server.abort_handle()
    });

    let mut item = rig.original.clone();
    if one_upload {
        let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
            &ProviderKind::Claude,
            "input-owner-dispatch",
            None,
        );
        let cancelled = rig.runtime.block_on(
            rig.mailbox
                .cancel_queued_primary_message(MessageId::new(item.message_id), persistence),
        );
        assert!(cancelled.removed.is_some());
        item.message_id += 10;
        item.source_message_ids = vec![item.message_id];
        item.pending_uploads = vec!["[File uploaded] one.txt".into()];
        assert!(matches!(
            rig.runtime
                .block_on(admit(&rig.mailbox, &item, AdmissionTicket::new())),
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
    }
    running_row(&rig, &rig.name);
    let row = crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Claude,
        channel,
    )
    .unwrap();
    assert_eq!(row.born_generation, shared.restart.current_generation);
    rig.runtime.block_on(rig.mailbox.restore_active_turn(
        Arc::new(CancelToken::new()),
        UserId::new(9),
        MessageId::new(1),
    ));

    let count_pastes = || {
        rig.events()
            .iter()
            .filter(|event| *event == "paste")
            .count()
    };
    let no_queue_notice = || {
        let texts = mock.written_texts();
        assert_eq!(mock.local_note_posts.load(Ordering::SeqCst), 0, "{texts:?}");
        assert!(
            !texts.iter().any(|text| text.contains("큐에 들어갔습니다")),
            "{texts:?}"
        );
    };
    let wait =
        |passes: &std::sync::mpsc::Receiver<()>| recv_within(passes, Duration::from_secs(20));
    if recovering {
        let provider = &ProviderKind::Claude;
        let persistence = persistence_context(&shared, provider, id);
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&persistence, id).unwrap();
        rig.runtime.block_on(async {
            rig.mailbox.v2_adopt(path, namespace).await.unwrap();
            assert!(matches!(
                admit(&rig.mailbox, &rig.original, rig.ticket.clone()).await,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
        });
        let (settled, passes) = std::sync::mpsc::channel();
        let created = Arc::new(AtomicUsize::new(0));
        let probes = SETTLEMENT_PROBES.get_or_init(Default::default);
        assert!(
            probes
                .lock()
                .unwrap()
                .insert(
                    channel,
                    SettlementProbe {
                        settled,
                        created: created.clone(),
                    }
                )
                .is_none()
        );
        rig.runtime.block_on(owner_recover(&shared, id));
        wait(&passes);
        assert!(rig.events().is_empty());
        no_queue_notice();
        let snapshot = rig.snapshot();
        assert_eq!(snapshot["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            snapshot["items"][0]["message_id"].as_u64(),
            Some(item.message_id)
        );
        assert!(snapshot["head_injection"].is_null());
        assert_eq!(snapshot["retained_inputs"], json!([]));
        let before = created.load(Ordering::SeqCst);
        rig.runtime.block_on(async {
            shared.finish_restart_work(id, RestartWork::History);
            assert!(shared.channel_restart_recovery_pending(id));
            assert_eq!(created.load(Ordering::SeqCst), before);
            shared.finish_restart_work(id, RestartWork::Queue);
            assert!(!shared.channel_restart_recovery_pending(id));
        });
        wait(&passes);
        assert!(!shared.restart.reconcile_done.load(Ordering::Acquire));
        assert!(rig.runtime.block_on(rig.mailbox.has_active_turn()).unwrap());
        assert!(rig.snapshot()["items"].as_array().unwrap().is_empty());
        assert_eq!(count_pastes(), 1);
        rig.runtime.block_on(async {
            rig.mailbox
                .finish_turn(persistence_context(&shared, provider, id))
                .await;
            owner_wake(&shared, id);
        });
        wait(&passes);
        probes.lock().unwrap().remove(&channel);
    } else {
        let idle: Handoff = Arc::new(|_| Box::pin(async { Err("unexpected idle start".into()) }));
        let (drive, passes) = metadata_hold::observe_pass(owner_drive(
            (rig.mailbox.clone(), None),
            (ProviderKind::Claude, channel),
            idle,
            Some(shared.clone()),
        ));
        for _ in 0..2 {
            rig.wake(&drive);
            wait(&passes);
        }
        assert!(shared.channel_restart_recovery_pending(candidate));
        assert!(!shared.restart.reconcile_done.load(Ordering::Acquire));
    }
    assert_eq!(count_pastes(), 1);
    no_queue_notice();
    if one_upload {
        let pasted = fs::read_to_string(rig.renderer.join("body")).unwrap();
        assert_eq!(pasted.matches("one.txt").count(), 1);
        assert!(pasted.contains(item.text.as_str()));
    }
    assert!(mock.unhandled.lock().unwrap().is_empty());
    server.abort();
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
    let mut owner = OwnerTurn {
        mailbox: rig.mailbox.clone(),
        runtime: None,
        claim,
        settled,
        origin,
        late: Default::default(),
        recovery: Default::default(),
        refusal: Default::default(),
    };
    if matches!(origin, InputOrigin::Decision | InputOrigin::RestartSeed) {
        owner.read_late(false);
        owner.late.own_turn = origin.requires_restart_boundary();
    }
    let (host, provider) = (TurnHost::Tmux, ProviderKind::Claude);
    let turn = StreamingTurn {
        #[cfg(unix)]
        native_context: None,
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
fn running_claude_turn_takes_a_persons_input_after_idle_expiry() {
    running_claude_start("oi-direct-expiry", 8_323_005, InputOrigin::Discord);
}

#[test]
fn running_claude_turn_takes_a_decision_despite_idle_followup() {
    running_claude_start("oi-late-join", 8_323_006, InputOrigin::Decision);
}

fn running_claude_start(name: &str, channel: u64, origin: InputOrigin) {
    use crate::test_support::wait::recv_within;
    let root = crate::config::TestRuntimeRootGuard::new();
    let home = root.path().join("claude-home");
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CLAUDE_CONFIG_DIR",
        &home,
    );
    let session = uuid::Uuid::new_v4().to_string();
    let busy = BUSY.replace(r#""type":"#, &format!(r#""sessionId":"{session}","type":"#));
    let rig = rig(name, channel, "normal", view("", false), &busy);
    let dir = tempfile::tempdir().unwrap();
    let at = (session.as_str(), dir.path());
    fs::write(rig.renderer.join("native-sid"), &session).unwrap();
    fs::write(
        rig.renderer.join("native-uuid"),
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    fs::write(rig.renderer.join("queued-row"), "").unwrap();
    fs::write(
        rig.renderer.join("answer-turns"),
        format!("{ASSISTANT}\n{IDLE}"),
    )
    .unwrap();
    rehydrate(&rig, &session);
    if origin == InputOrigin::Decision {
        let idle = rig.renderer.join("idle.jsonl");
        fs::write(&idle, IDLE).unwrap();
        let mut binding =
            crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(name).unwrap();
        binding.relay_output_path = Some(binding.output_path);
        binding.output_path = idle.display().to_string();
        register_tmux_runtime_binding(name, binding);
    }
    assert!(crate::services::claude_tui::readiness::running_turn(name).is_some());
    let (drive, inbox) = rig.drive();
    rig.wake(&drive);
    let granted = recv_within(&inbox, WAIT_CAP);
    if origin == InputOrigin::Discord {
        let front = granted.0.clone();
        rig.runtime
            .block_on(rig.mailbox.v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .hold_readiness(&front, "idle_evidence_pending", 1_000)
                    .map(drop)
            }))
            .unwrap();
    }
    let (result, _) = start_tmux_turn(&rig, at, fresh(), granted, origin, |_| None);
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(name);
    assert_eq!(result, Ok(()));
    assert_eq!(enters(&rig.renderer), 1);
    let body = fs::read_to_string(rig.renderer.join("body")).unwrap();
    assert_eq!(body.matches(PROMPT).count(), 1);
    let transcript = fs::read_to_string(rig.transcript()).unwrap();
    let commands = transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| {
            row["attachment"]["type"] == "queued_command" && row["attachment"]["prompt"] == body
        });
    assert_eq!(commands.count(), 1);
    assert!(matches!(rig.bind(), TurnBind::Settled(_)));
    assert_eq!(rig.snapshot()["items"], json!([]));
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
        (Some(claim), reply_once(Some(settled)), Default::default()),
    )
}

#[path = "owner_input_idle_tests/metadata_hold.rs"]
mod metadata_hold;
