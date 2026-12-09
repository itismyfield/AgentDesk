//! A real owned late hold recovers only its unchanged front through a verified clear.
use super::*;
use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, wake};
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingTarget, binding_events_since, subscribe_binding_events,
};
use std::cell::Cell;
use tokio::sync::{mpsc, watch};

enum Pass {
    Handoff(Option<Result<(), String>>),
    Settled,
}

type Passes = mpsc::UnboundedReceiver<Pass>;

fn actual_drive(intake: &Intake) -> (Arc<Drive>, mpsc::UnboundedSender<Pass>, Passes) {
    let shared = intake.shared.clone();
    let channel = ChannelId::new(CHANNEL);
    let idle: Handoff = Arc::new(move |front| {
        let shared = shared.clone();
        Box::pin(dispatch::start_idle_for_test(shared, channel, front))
    });
    let mut drive = dispatch::owner_drive_for_test(
        (intake.mailbox.clone(), intake.shared.pg_pool.clone()),
        (ProviderKind::Claude, CHANNEL),
        idle,
        Some(intake.shared.clone()),
    );
    let actual = drive.handoff.clone();
    let result = Arc::new(Mutex::new(None));
    let handed = result.clone();
    Arc::get_mut(&mut drive).unwrap().handoff = Arc::new(move |front| {
        let (actual, handed) = (actual.clone(), handed.clone());
        Box::pin(async move {
            let result = actual(front).await;
            *handed.lock().unwrap() = Some(result.clone());
            result
        })
    });
    let settled = drive.settled.clone();
    let (sender, receiver) = mpsc::unbounded_channel();
    let handoff_sender = sender.clone();
    Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
        let (result, settled, sender) = (result.clone(), settled.clone(), handoff_sender.clone());
        Box::pin(async move {
            if let Some(settled) = settled {
                settled().await;
            }
            let _ = sender.send(Pass::Handoff(result.lock().unwrap().take()));
        })
    }));
    (drive, sender, receiver)
}

async fn queued(intake: &Intake) -> PendingQueueItem {
    let original = serde_json::from_value(json!({
        "author_id":7, "message_id":MESSAGE, "channel_id":CHANNEL,
        "source_message_ids":[MESSAGE], "queued_generation":1, "text":INPUT
    }))
    .unwrap();
    assert!(matches!(
        admit(&intake.mailbox, &original, AdmissionTicket::new()).await,
        OwnerAdmission::Accepted(_)
    ));
    intake
        .mailbox
        .v2_request(|slot| {
            let front = slot.as_ref().ok_or("no owner")?.front().ok_or("no front")?;
            Ok(front.1)
        })
        .await
        .unwrap()
}

async fn state(intake: &Intake) -> Value {
    intake
        .mailbox
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap()
}

async fn next_pass(passes: &mut Passes) -> Pass {
    tokio::time::timeout(LIMIT, passes.recv())
        .await
        .expect("the actual owner drive settles")
        .expect("the drive stays observed")
}

async fn next_handoff_pass(passes: &mut Passes) -> Option<Result<(), String>> {
    match next_pass(passes).await {
        Pass::Handoff(result) => result,
        Pass::Settled => panic!("unexpected watch drive notification"),
    }
}

fn unknown_source(started: &Started) {
    use std::os::unix::fs::MetadataExt;
    let before = std::fs::read(&started.path).unwrap();
    let identity = std::fs::metadata(&started.path).unwrap();
    append(
        &started.path,
        &[
            // The new marker has no completed assistant reply of its own.
            json!({"type":"result","sessionId":started.session}),
            json!({"type":"permission-mode",
            "permissionMode":"bypassPermissions","sessionId":started.session}),
        ],
    );
    let current = std::fs::metadata(&started.path).unwrap();
    assert_eq!(
        (current.dev(), current.ino()),
        (identity.dev(), identity.ino())
    );
    assert!(
        std::fs::read(&started.path).unwrap().starts_with(&before),
        "the O reader's old bytes stay intact"
    );
    assert!(matches!(
        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&started.path),
        crate::services::tui_turn_state::TuiTurnState::Unknown
    ));
    assert!(
        host::channel_accepts(CHANNEL),
        "the real O actor is still owned and resumed"
    );
}

async fn late_unknown(
    fx: &Fixture,
    intake: &Intake,
    started: &Started,
) -> (Arc<Drive>, Passes, PendingQueueItem) {
    let before = dispatch::OwnerTurn::probes(CHANNEL);
    let original = queued(intake).await;
    let heads = write_on_enter(fx, intake, &started.session, &started.path, false);
    let (drive, _, mut passes) = actual_drive(intake);
    let (entered, release) = dispatch::OwnerTurn::pause_late(CHANNEL);
    wake(drive.clone());
    if let Err(error) = entered.recv_timeout(LIMIT) {
        let result = next_handoff_pass(&mut passes)
            .await
            .expect("the real intake ran");
        assert_eq!(result, Ok(()), "the baseline actual Idle caller completes");
        let heads = heads.lock().unwrap();
        assert_eq!(
            heads.len(),
            2,
            "the baseline actual caller pasted and entered"
        );
        for head in heads.iter() {
            assert_eq!(head["original"]["message_id"], original.message_id);
            assert_eq!(
                head["original"]["queued_generation"],
                original.queued_generation
            );
        }
        assert!(
            dispatch::OwnerTurn::probes(CHANNEL).1 > before.1,
            "actual execute_owned sent the original without entering its late source observation: {error}"
        );
        panic!("the late observation did not publish its requested pause: {error}");
    }
    unknown_source(started);
    assert!(matches!(
        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&started.path),
        crate::services::tui_turn_state::TuiTurnState::Unknown
    ));
    release.send(()).unwrap();
    let result = next_handoff_pass(&mut passes)
        .await
        .expect("the first pass ran an actual intake");
    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.starts_with("NotSent(")),
        "the unreadable late source must hold before any key: {result:?}"
    );
    let after = dispatch::OwnerTurn::probes(CHANNEL);
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
    let held = state(intake).await;
    assert!(
        host::channel_accepts(CHANNEL),
        "the source hold is not an O ownership refusal"
    );
    assert_eq!(held["items"], json!([original]), "{held}");
    assert!(held["head_injection"].is_null(), "{held}");
    assert_eq!(held["retained_inputs"], json!([]), "{held}");
    (drive, passes, original)
}

async fn awaited(fx: &Fixture, nonce: &str, session: &str) -> PathBuf {
    let path = tokio::task::block_in_place(|| reconnect::clear_pending(fx, session));
    assert!(!path.exists(), "a clear Pending precedes its new JSONL");
    let clear = crate::services::claude::herdr_turn::awaited_clear(CHANNEL, fx.logical(), nonce)
        .expect("the same execution's canonical clear is verified");
    assert_eq!(clear.session_id, session);
    assert_eq!(clear.transcript.as_deref(), path.to_str());
    let raw: Option<Value> =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
            .bind(CHANNEL.to_string())
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    let HostedRecord::Known(record) = HostedRecord::decode(raw.as_ref()) else {
        panic!("the same Bound execution remains recorded")
    };
    assert_eq!(record.execution_nonce, nonce);
    assert_eq!(record.state, HostedState::Bound);
    path
}

pub(super) fn write_on_enter(
    fx: &Fixture,
    intake: &Intake,
    session: &str,
    path: &Path,
    fresh: bool,
) -> Arc<Mutex<Vec<Value>>> {
    let (path, session) = (path.to_path_buf(), session.to_string());
    let body = Arc::new(Mutex::new(String::new()));
    let heads = Arc::new(Mutex::new(Vec::new()));
    let (seen, mailbox, runtime) = (
        heads.clone(),
        intake.mailbox.clone(),
        intake.runtime.handle().clone(),
    );
    fx.rig.on_send(move |params| {
        let snapshot = runtime
            .block_on(mailbox.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json()))
            .unwrap();
        seen.lock().unwrap().push(snapshot["head_injection"].clone());
        if let Some(text) = params["text"].as_str() {
            let text = text
                .strip_prefix("\u{1b}[200~")
                .and_then(|text| text.strip_suffix("\u{1b}[201~"))
                .unwrap_or(text);
            *body.lock().unwrap() = text.to_string();
        }
        if params["keys"] == json!(["enter"]) {
            if fresh {
                assert!(!path.exists(), "no JSONL existed before the actual Enter");
            }
            let now = chrono::Utc::now().to_rfc3339();
            append(&path, &[
                json!({"type":"user","uuid":"p2-clear-user","sessionId":session,
                    "timestamp":now,"message":{"role":"user","content":body.lock().unwrap().clone()}}),
                json!({"type":"assistant","uuid":"p2-clear-answer","sessionId":session,
                    "apiBlockIndex":0,"timestamp":now,"message":{"id":"p2-clear-answer","role":"assistant",
                        "content":[{"type":"text","text":"the cleared session answered"}],"stop_reason":"end_turn"}}),
                json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
            ]);
        }
    });
    heads
}

fn resolved(session: &str, path: &Path, logical: &str, nonce: &str) -> bool {
    binding_events_since(CHANNEL, 0)
        .unwrap()
        .iter()
        .rev()
        .find(|event| {
            event.tmux_session == logical
                && event.execution_nonce.as_deref() == Some(nonce)
                && !matches!(event.new, BindingTarget::Rejected { .. })
        })
        .is_some_and(|event| {
            matches!(&event.new,
        BindingTarget::Resolved { source, .. }
            if source.session_id == session && source.path.as_path() == path)
        })
}

async fn wait_for_resolution(resolved: impl Fn() -> bool, changes: &mut watch::Receiver<u64>) {
    while !resolved() {
        changes
            .changed()
            .await
            .expect("the canonical binding log stays observed");
    }
}

async fn resolved_and_settled(
    intake: &Intake,
    resolved: impl Fn() -> bool,
    heads: &Mutex<Vec<Value>>,
    mut changes: watch::Receiver<u64>,
    passes: &mut Passes,
    state_reads: &Cell<usize>,
) -> Value {
    loop {
        if !matches!(next_pass(passes).await, Pass::Settled) {
            continue;
        }
        wait_for_resolution(&resolved, &mut changes).await;
        let attempt = heads
            .lock()
            .unwrap()
            .first()
            .expect("the actual retry pasted")["attempt"]["nonce"]
            .as_str()
            .unwrap()
            .to_string();
        state_reads.set(state_reads.get() + 1);
        let snapshot = state(intake).await;
        let settled = snapshot["admission_binds"].as_array().is_some_and(|binds| {
            binds
                .iter()
                .any(|bind| bind["at"]["kind"] == "settled" && bind["at"]["attempt"] == attempt)
        });
        if settled && resolved() {
            return snapshot;
        }
    }
}

#[test]
fn a_clear_discarded_late_held_original_never_returns_on_verified_clear_pg() {
    let fx = Fixture::new("busy-late-discard-entry", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    intake.runtime.block_on(async {
        let (drive, mut passes, original) = late_unknown(&fx, &intake, &started).await;
        let persistence = discord::queue_persistence_context(
            &intake.shared,
            &ProviderKind::Claude,
            ChannelId::new(CHANNEL),
        );
        let cleared = intake.mailbox.clear(persistence).await;
        assert!(
            cleared
                .discarded_message_ids
                .contains(&MessageId::new(original.message_id))
        );
        let path = awaited(&fx, &nonce, &uuid()).await;
        for _ in 0..2 {
            wake(drive.clone());
            assert_eq!(
                next_handoff_pass(&mut passes).await,
                None,
                "there is no front to retry"
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_secs(5), passes.recv())
                .await
                .is_err(),
            "the obsolete held watch revives nothing"
        );
        assert!(!path.exists());
        assert_eq!(fx.rig.sends().len(), before);
        assert_eq!(state(&intake).await["items"], json!([]));
    });
}

struct WatchPassObserver;

#[test]
fn an_idle_herdr_front_waits_for_queue_eligible_turn_completion_pg() {
    use crate::services::discord::queue_io::{
        self, cancel_backstop_test_support, input_owner::held_watch,
    };

    let fx = Fixture::new("busy-idle-active-release", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    let channel = ChannelId::new(CHANNEL);
    intake.runtime.block_on(async {
        let observed = cancel_backstop_test_support::KickoffCompletion::install(channel);
        queue_io::spawn_turn_completion_idle_queue_listener(
            intake.shared.clone(),
            ProviderKind::Claude,
        );
        observed.listener_ready(LIMIT).await;
        let session = uuid();
        let path = awaited(&fx, &nonce, &session).await;
        intake.install_holder(&fx, &started).await;
        let heads = write_on_enter(&fx, &intake, &session, &path, true);
        let original = queued(&intake).await;
        let (drive, _, mut passes) = actual_drive(&intake);
        wake(drive.clone());
        let held = next_handoff_pass(&mut passes).await;
        assert_eq!(held, Some(Err("turn_completion_pending".into())));
        assert!(
            !held_watch::has_watch(CHANNEL),
            "a verified Idle source needs no screen watch"
        );
        assert_eq!(state(&intake).await["items"], json!([original]));
        assert!(heads.lock().unwrap().is_empty());

        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).unwrap();
        let released =
            discord::mailbox_finish_turn(&intake.shared, &ProviderKind::Claude, channel).await;
        assert!(released.removed_token.is_some());
        let cleared = inflight::clear_inflight_state_for_snapshot(&ProviderKind::Claude, &row);
        assert_eq!(cleared, inflight::GuardedClearOutcome::Cleared);
        assert!(!path.exists());
        let previous = cancel_backstop_test_support::set_owner_wake_for_tests(
            channel,
            Some(Arc::new(move || wake(drive.clone()))),
        );
        use discord::turn_completion_events::{TurnCompletionEvent, publish_turn_completion_event};
        publish_turn_completion_event(
            &intake.shared,
            TurnCompletionEvent::queue_eligible(channel, Some(MESSAGE - 1)),
        );
        observed.processed(1, LIMIT).await;
        cancel_backstop_test_support::set_owner_wake_for_tests(channel, previous);
        crate::test_support::wait::poll_within(
            async || {
                if heads.lock().unwrap().len() == 2 && path.exists() {
                    Ok(())
                } else {
                    Err("the first drain has not pasted and pressed Enter".into())
                }
            },
            LIMIT,
            "the completion event starts the waiting front",
        )
        .await
        .unwrap();
    });
}

/// A front held at turn completion behind an older turn's token joins the next self-started turn:
/// its busy spell wakes the owner, whose pass pastes the front instead of keeping it held.
#[test]
fn a_front_held_behind_a_background_turn_joins_the_next_self_started_turn_pg() {
    use crate::services::discord::turn_presence::{
        activity::Reading,
        supervisor::{Action, Effects, LiveEffects, Presence, apply, tests},
    };
    let fx = Fixture::new("busy-held-background", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    intake.runtime.block_on(async {
        intake.install_holder(&fx, &started).await;
        let original = queued(&intake).await;
        let (drive, _, mut passes) = actual_drive(&intake);
        wake(drive.clone());
        let held = next_handoff_pass(&mut passes).await;
        assert_eq!(held, Some(Err("turn_completion_pending".into())));
        assert_eq!(state(&intake).await["items"], json!([original]));
        let before = fx.rig.sends().len();

        append(
            &started.path,
            &[
                json!({"type":"user","uuid":uuid(),"sessionId":started.session,"message":{"role":"user","content":"background task finished"}}),
                json!({"type":"assistant","uuid":uuid(),"apiBlockIndex":0,"sessionId":started.session,"message":{"id":"self-started-message","role":"assistant","content":[{"type":"text","text":"working"}]}}),
            ],
        );
        let screen = std::fs::read_to_string(
            std::path::Path::new(crate::runtime_layout::REPO_ROOT)
                .join("tests/fixtures/tui_input/claude-2.1.293-idle.txt"),
        )
        .expect("read claude-2.1.293-idle.txt fixture");
        fx.rig.answer(
            "pane.read",
            json!({"type":"pane_read", "read": {
                "pane_id":PANE, "source":"recent_unwrapped", "text":screen.replace("Baked", "Thinking"),
                "revision":2, "truncated":false
            }}),
        );
        let effects = LiveEffects {
            shared: intake.shared.clone(),
            provider: ProviderKind::Claude,
        };
        let mailbox = effects.mailbox(CHANNEL).await;
        assert_eq!(mailbox, (true, Some(MESSAGE), true), "the old token still holds");
        let mut presence = Presence::new();
        let path = started.path.to_str();
        let read = |observed| Reading::unwatched_for_tests(observed, Some(PANE), path);
        let now = tokio::time::Instant::now();
        let idle = apply(&mut presence, CHANNEL, now, &read(tests::IDLE), mailbox, None);
        assert!(!idle.contains(&Action::WakeOwner), "{idle:?}");
        let busy = apply(&mut presence, CHANNEL, now, &read(tests::BUSY), mailbox, None);
        assert!(
            busy.contains(&Action::WakeOwner),
            "the busy spell leaves the front held: {busy:?}"
        );

        wake(drive.clone());
        assert_eq!(next_handoff_pass(&mut passes).await, Some(Ok(())));
        let sends = fx.rig.sends();
        assert_eq!(sends.len() - before, 2, "{sends:?}");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        let joined = state(&intake).await;
        assert_eq!(joined["items"], json!([]), "{joined}");
        assert_eq!(joined["retained_inputs"], json!([]), "{joined}");
    });
}

impl Drop for WatchPassObserver {
    fn drop(&mut self) {
        dispatch::OwnerTurn::set_drive_pass_observer(CHANNEL, None);
    }
}

#[test]
fn a_verified_clear_waits_for_its_held_attempts_own_unwind_pg() {
    let fx = Fixture::new("busy-held-own-unwind", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    intake.runtime.block_on(async {
        let original = queued(&intake).await;
        let (drive, sender, mut passes) = actual_drive(&intake);
        let (entered, release) = dispatch::OwnerTurn::pause_late(CHANNEL);
        wake(drive.clone());
        entered
            .recv_timeout(LIMIT)
            .expect("the actual late entry pauses");
        let token = intake
            .mailbox
            .cancel_token()
            .await
            .unwrap()
            .expect("this attempt's token");
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
            .expect("this attempt's actual inflight row");
        assert_eq!(row.user_msg_id, original.message_id);
        assert_eq!(row.turn_nonce.as_deref(), token.turn_nonce());
        unknown_source(&started);
        release.send(()).unwrap();
        let held = next_handoff_pass(&mut passes)
            .await
            .expect("the held actual input settles locally");
        assert!(held.is_err_and(|error| error.starts_with("NotSent(")));
        assert_eq!(fx.rig.sends().len(), before);
        assert!(
            host::channel_accepts(CHANNEL),
            "the held attempt still has its O observer"
        );
        tokio::time::timeout(LIMIT, async {
            loop {
                if intake.mailbox.has_active_turn().await == Ok(false)
                    && inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                        .is_none()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the actual held attempt finishes its initial cleanup");
        let session = uuid();
        let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            fx.cwd.path(),
            &session,
            None,
        )
        .unwrap();
        let (retried, release) = dispatch::OwnerTurn::pause_late(CHANNEL);
        let heads = write_on_enter(&fx, &intake, &session, &path, true);
        assert_eq!(awaited(&fx, &nonce, &session).await, path);
        // Hold the captured episode after clear's own cleanup, so that cleanup cannot release it.
        intake
            .mailbox
            .restore_active_turn(
                token.clone(),
                UserId::new(original.author_id),
                MessageId::new(original.message_id),
            )
            .await;
        inflight::save_inflight_state(&row).unwrap();
        assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        assert!(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                .is_some_and(|live| live.turn_nonce == row.turn_nonce)
        );
        let since = std::time::Instant::now();
        for _ in 0..2 {
            let (_, observed) =
                crate::services::discord::queue_io::input_owner::held_watch::watch_observed(
                    drive.clone(),
                    original.message_id,
                );
            let read = tokio::time::timeout(LIMIT, observed)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                read.verdict,
                crate::services::discord::queue_io::input_owner::held_watch::Verdict::Keep,
                "a ready clear cannot spend its wake on its own unfinished attempt"
            );
        }
        assert!(since.elapsed() >= Duration::from_secs(2));
        assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        assert!(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                .is_some_and(|live| live.turn_nonce == row.turn_nonce)
        );
        assert!(retried.try_recv().is_err());
        assert!(!path.exists());
        assert_eq!(fx.rig.sends().len(), before);
        let persistence = discord::queue_persistence_context(
            &intake.shared,
            &ProviderKind::Claude,
            ChannelId::new(CHANNEL),
        );
        let _ = intake
            .mailbox
            .finish_turn_if_token(Some(token), persistence)
            .await;
        assert_eq!(intake.mailbox.has_active_turn().await, Ok(false));
        assert!(inflight::clear_inflight_state(
            &ProviderKind::Claude,
            CHANNEL
        ));
        // The same watch, without another queue wake, now admits the exact front.
        retried
            .recv_timeout(LIMIT)
            .expect("own unwind releases the pending source wake");
        let mut changes = subscribe_binding_events(CHANNEL).unwrap();
        let is_resolved = || resolved(&session, &path, fx.logical(), &nonce);
        // The late hold builds its own drive. Observe its real settlement callback too.
        let (release_pass, publish) = watch::channel(false);
        let observer = Arc::new(move || {
            let (mut publish, sender) = (publish.clone(), sender.clone());
            tokio::spawn(async move {
                if publish.wait_for(|ready| *ready).await.is_ok() {
                    let _ = sender.send(Pass::Settled);
                }
            });
        });
        assert!(dispatch::OwnerTurn::set_drive_pass_observer(CHANNEL, Some(observer)).is_none());
        let _observer = WatchPassObserver;
        let deadline = tokio::time::Instant::now() + LIMIT;
        release.send(()).unwrap();
        tokio::time::timeout_at(deadline, wait_for_resolution(is_resolved, &mut changes))
            .await
            .expect("the exact binding resolves");
        let settled = tokio::time::timeout_at(deadline, async {
            let state_reads = Cell::new(0);
            let settlement = resolved_and_settled(
                &intake,
                is_resolved,
                &heads,
                changes,
                &mut passes,
                &state_reads,
            );
            tokio::pin!(settlement);
            // Binding is visible while retry pass publication is gated.
            let pending = futures::poll!(&mut settlement).is_pending();
            assert_eq!(
                state_reads.get(),
                0,
                "mailbox reads before drive completion notification"
            );
            assert!(pending, "settlement waits for the completed pass");
            release_pass.send_replace(true);
            settlement.await
        })
        .await;
        let settled = match settled {
            Ok(settled) => settled,
            Err(error) => {
                let snapshot = tokio::time::timeout(LIMIT, state(&intake)).await;
                panic!(
                    "retry settlement {error}: snapshot={snapshot:?}, drive results={:?}, writer={}",
                    dispatch::OwnerTurn::drive_results(CHANNEL),
                    intake.writer_state()
                );
            }
        };
        assert_eq!(settled["items"], json!([]));
        assert!(settled["head_injection"].is_null());
        let sends = fx.rig.sends();
        let [paste, enter] = &sends[before..] else {
            panic!(
                "expected one paste and one Enter, got {:?}",
                &sends[before..]
            );
        };
        assert!(paste["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(enter["keys"], json!(["enter"]));
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    });
}
