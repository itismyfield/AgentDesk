//! A real owned late hold recovers only its unchanged front through a verified clear.
use super::*;
use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, wake};
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingEvent, BindingTarget, SourceId, binding_events_since, subscribe_binding_events,
};
use tokio::sync::mpsc;

enum Pass {
    Handoff(Option<Result<(), String>>),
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
            let outcome = result
                .lock()
                .unwrap()
                .take()
                .map(|result| result.map_err(String::from));
            let _ = sender.send(Pass::Handoff(outcome));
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
    }
}

fn hide_bound_source(started: &Started) {
    std::fs::rename(&started.path, started.path.with_extension("unavailable")).unwrap();
    assert!(host::channel_accepts(CHANNEL));
}

async fn late_missing_source(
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
    hide_bound_source(started);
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
            let answer_id = uuid();
            append(&path, &[
                json!({"type":"user","uuid":uuid(),"sessionId":session,
                    "timestamp":now,"message":{"role":"user","content":body.lock().unwrap().clone()}}),
                json!({"type":"assistant","uuid":answer_id,"sessionId":session,
                    "apiBlockIndex":0,"timestamp":now,"message":{"id":answer_id,"role":"assistant",
                        "content":[{"type":"text","text":"the cleared session answered"}],"stop_reason":"end_turn"}}),
                json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
            ]);
        }
    });
    heads
}

fn resolved(session: &str, path: &Path, logical: &str, nonce: &str) -> bool {
    let events = binding_events_since(CHANNEL, 0).unwrap();
    let own = |event: &&BindingEvent| {
        event.tmux_session == logical && event.execution_nonce.as_deref() == Some(nonce)
    };
    let names = |source: &SourceId| source.session_id == session && source.path.as_path() == path;
    let closed = events.iter().filter(own).any(|pending| {
        matches!(&pending.new, BindingTarget::Pending { payload_session_id, .. } if payload_session_id == session)
            && events.iter().filter(own).any(|event| {
                matches!(&event.new, BindingTarget::Resolved { pending_seq, source }
                    if *pending_seq == pending.seq && names(source))
            })
    });
    let current = events
        .iter()
        .filter(own)
        .rev()
        .find(|event| !matches!(event.new, BindingTarget::Rejected { .. }));
    closed && current.is_some_and(|event| {
        matches!(&event.new, BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }
                if names(source))
    })
}

async fn binding_resolved(session: &str, path: &Path, logical: &str, nonce: &str) {
    let mut commits = subscribe_binding_events(CHANNEL).unwrap();
    while !resolved(session, path, logical, nonce) {
        commits
            .changed()
            .await
            .expect("the binding log stays observed");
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
        let (drive, mut passes, original) = late_missing_source(&fx, &intake, &started).await;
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

#[test]
fn an_idle_herdr_front_waits_for_queue_eligible_turn_completion_pg() {
    use crate::services::discord::queue_io::{self, cancel_backstop_test_support};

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
        assert!(held.is_some_and(|result| {
            result.is_err_and(|error| error.contains("turn_completion_pending"))
        }));
        assert_eq!(state(&intake).await["items"], json!([original]));
        assert!(!crate::services::discord::queue_io::input_owner::held_watch::has_watch(CHANNEL));
        assert_eq!(
            intake
                .mailbox
                .v2_request(|slot| Ok(slot.as_ref().unwrap().settle_due()))
                .await
                .unwrap(),
            None,
        );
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

#[test]
fn unavailable_herdr_output_keeps_owned_input_in_custody_pg() {
    use crate::services::claude_tui::host_input::busy::BusyState;

    let fx = Fixture::new("busy-output-unavailable", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    intake.runtime.block_on(async {
        http_start::native_busy(&started);
        intake.install_holder(&fx, &started).await;
        let front = intake.front().await;
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).unwrap();
        let host = crate::services::turn_host::for_turn(
            Some(&fx.pool),
            &ProviderKind::Claude,
            CHANNEL,
            row.session_key.as_deref(),
        )
        .await;
        let read = || {
            claude_handoff::observe_busy(CHANNEL, fx.logical(), &host, &intake.shared.token_hash)
        };
        let ready = read();
        let intended = crate::services::claude_tui::busy_inject::Request {
            session: fx.logical(),
            transcript: &started.path,
            source: "discord",
            author: "7",
            name: "discord:7",
            nonce: "receipt",
            text: INPUT,
        };
        assert_eq!(ready.transcript(), Some(started.path.as_path()));
        assert!(ready.admits_for_test(&intended));
        let before = fx.rig.sends().len();
        let _unselected = test_override::force_channels(&[]);
        let observed = read();
        assert_eq!(observed.state(), BusyState::Held);
        assert_eq!(observed.held_reason(), Some("output_not_ready"));
        assert!(observed.transcript().is_none());
        assert!(
            !ready.admits_for_test(&intended),
            "lost output custody must revoke the write permit"
        );
        let result = dispatch::hand_busy(
            (intake.mailbox.clone(), Some(fx.pool.clone())),
            ProviderKind::Claude,
            (CHANNEL, front.clone()),
            Some(intake.shared.clone()),
        )
        .await;
        assert!(
            result.is_err(),
            "an input with no output reader must stay unsent"
        );
        assert_eq!(state(&intake).await["items"], json!([front.1]));
        assert_eq!(fx.rig.sends().len(), before);
    });
}

#[test]
fn background_task_lease_releases_herdr_front_and_follower_in_order_pg() {
    background_parent_settles_before_queued_inputs(DetachedWork::Task);
}

#[test]
fn monitor_parent_settles_before_followup_pg() {
    background_parent_settles_before_queued_inputs(DetachedWork::Monitor);
}

enum DetachedWork {
    Task,
    Monitor,
}

fn background_parent_settles_before_queued_inputs(work: DetachedWork) {
    use crate::services::tui_input::human_frame::history::v2::{Registry, native::Disposition};
    use crate::test_support::wait::poll_within;

    let fx = Fixture::new(
        match work {
            DetachedWork::Task => "background-task-queue",
            DetachedWork::Monitor => "monitor-parent-queue",
        },
        None,
    );
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    let primary_id = MESSAGE - 1;
    let before = fx.rig.sends().len();
    let heads = http_start::answer_on_enter(&fx, &intake, &started, true);
    intake.runtime.block_on(async {
        let admit_input = |message, text: &str| {
            serde_json::from_value::<PendingQueueItem>(json!({
                "author_id":7, "message_id":message, "channel_id":CHANNEL,
                "source_message_ids":[message], "queued_generation":1, "text":text
            })).unwrap()
        };
        let primary = admit_input(primary_id, match work {
            DetachedWork::Task => "start the background agent",
            DetachedWork::Monitor => "start the monitor",
        });
        assert!(matches!(admit(&intake.mailbox, &primary, AdmissionTicket::new()).await,
            OwnerAdmission::Accepted(_)));
        let (drive, _, mut passes) = actual_drive(&intake);
        wake(drive.clone());
        poll_within(async || {
            if heads.lock().unwrap().len() == 2
                && state(&intake).await["head_injection"].is_null()
                && intake.mailbox.snapshot().await.active_user_message_id == Some(MessageId::new(primary_id))
            {
                Ok(())
            } else {
                Err("the initial native input has not reached its own active turn".into())
            }
        }, LIMIT, "native primary is active").await.unwrap();
        if matches!(work, DetachedWork::Monitor) {
            next_pass(&mut passes).await;
        }
        let user_hook = |paste: &Value| {
            let prompt = paste["text"].as_str().unwrap()
                .trim_start_matches("\u{1b}[200~").trim_end_matches("\u{1b}[201~");
            assert_eq!(tokio::task::block_in_place(|| started.hook(&fx, "UserPromptSubmit", &json!({
                "session_id":started.session,"transcript_path":started.path,"prompt":prompt
            }))), 202);
        };
        let stop = || assert_eq!(tokio::task::block_in_place(|| started.hook(&fx, "Stop", &json!({
            "session_id":started.session,"transcript_path":started.path
        }))), 202);
        user_hook(&fx.rig.sends()[before]);
        let history = Registry::runtime().unwrap();
        let writer = intake.writer_runtime.as_ref().unwrap();
        tokio::task::block_in_place(|| writer.block_on(async {
            crate::services::tui_o::store::wake_writer(CHANNEL);
            poll_within(async || {
                let registrations = history.native_classification_registrations().unwrap();
                if registrations.iter().any(|entry| {
                    entry.ticket.channel_id == CHANNEL
                        && entry.ticket.key["identity"]["primary"] == primary_id
                        && !entry.receipts.is_empty()
                }) {
                    Ok(())
                } else {
                    Err(format!("primary transcript receipt is missing, writer={}", intake.writer_state()))
                }
            }, LIMIT, "the primary opens a native run before its Stop record").await
        })).unwrap();
        let session = &started.session;
        let tool_id = "toolu_background";
        let (name, input, result, launch) = match work {
            DetachedWork::Task => (
                "Task", json!({"run_in_background":true}), "launched",
                json!({"status":"async_launched","isAsync":true,"agentId":"child"}),
            ),
            DetachedWork::Monitor => (
                "Monitor", json!({"command":"printf ready","description":"watch for readiness"}),
                "Monitor started (task btest1234, expires in 10m unless stopped)",
                json!({"taskId":"btest1234","timeoutMs":600000,"persistent":false}),
            ),
        };
        append(&started.path, &[
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"apiBlockIndex":0,"message":{
                "id":uuid(),"role":"assistant","stop_reason":"tool_use","content":[
                    {"type":"tool_use","id":tool_id,"name":name,"input":input}
                ]}}),
            json!({"type":"user","uuid":uuid(),"sessionId":session,"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":tool_id,"content":result}
            ]},"toolUseResult":launch}),
        ]);
        if matches!(work, DetachedWork::Monitor) {
            append(&started.path, &[
                json!({"type":"assistant","uuid":uuid(),"sessionId":session,"apiBlockIndex":0,"message":{
                    "id":uuid(),"role":"assistant","stop_reason":"tool_use","content":[
                        {"type":"tool_use","id":"toolu_read","name":"Read","input":{"file_path":"/workspace/output.txt"}}
                    ]}}),
                json!({"type":"user","uuid":uuid(),"sessionId":session,"message":{"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"toolu_read","content":"file contents\n".repeat(6144)}
                ]}}),
            ]);
        }
        append(&started.path, &[
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"apiBlockIndex":0,
                "message":{"id":uuid(),"role":"assistant","stop_reason":"end_turn",
                "content":[{"type":"text","text":"HTTP session answered 1"}]}}),
            json!({"type":"system","subtype":"turn_duration","durationMs":17,"sessionId":session}),
        ]);
        if matches!(work, DetachedWork::Task) {
            append(&started.path, &[
                json!({"type":"progress","sessionId":session,"isSidechain":true,
                    "agentId":"child","data":{"type":"agent_progress"}}),
            ]);
        }
        stop();
        let stopped = std::time::Instant::now();
        append(&started.path, &[
            json!({"type":"api-request-route","sessionId":session}),
            json!({"type":"permission-mode","sessionId":session}),
        ]);
        assert!(crate::services::claude_tui::readiness::observe_terminal_completion(
            fx.logical(), &started.path,
        ));
        // A completed parent transcript authorizes the queue even with no usable pane capture.
        fx.rig.answer("pane.read", json!({"type":"ok"}));
        let followups: &[(u64, &str)] = match work {
            DetachedWork::Task => &[(MESSAGE, INPUT), (MESSAGE + 1, "follow up after the held front")],
            DetachedWork::Monitor => &[(MESSAGE, INPUT)],
        };
        let sent_count = before + (1 + followups.len()) * 2;
        for &(message, text) in followups {
            assert!(matches!(admit(&intake.mailbox, &admit_input(message, text), AdmissionTicket::new()).await,
                OwnerAdmission::Accepted(_)));
        }
        if matches!(work, DetachedWork::Monitor) {
            assert!(stopped.elapsed() < Duration::from_secs(2));
        }
        wake(drive);
        if matches!(work, DetachedWork::Monitor) {
            assert_eq!(
                next_handoff_pass(&mut passes).await,
                Some(Ok(())),
                "pane writes since the primary started: {}",
                fx.rig.sends().len() - before,
            );
        }
        poll_within(async || {
            if fx.rig.sends().len() == sent_count && state(&intake).await["items"] == json!([]) {
                Ok(())
            } else {
                Err("queued originals must reach the pane while the previous lease exists".into())
            }
        }, LIMIT, "the stale lease does not block queued originals").await.unwrap();
        let sent = fx.rig.sends();
        for (index, &(message, text)) in followups.iter().enumerate() {
            let offset = 2 + index * 2;
            let paste = &sent[before + offset];
            assert!(paste["text"].as_str().unwrap().contains(text));
            assert_eq!(sent[before + offset + 1]["keys"], json!(["enter"]));
            assert_eq!(heads.lock().unwrap()[offset]["original"]["message_id"], message);
            user_hook(paste);
            stop();
        }
        assert_eq!(intake.mailbox.snapshot().await.active_user_message_id, Some(MessageId::new(primary_id)));

        let settlements = tokio::task::block_in_place(|| writer.block_on(async {
            crate::services::tui_o::store::wake_writer(CHANNEL);
            poll_within(async || {
                let registrations = history.native_classification_registrations().unwrap();
                let ranges: Option<Vec<_>> = std::iter::once(primary_id)
                    .chain(followups.iter().map(|&(message, _)| message))
                    .map(|message| {
                    let saved = registrations.iter().find(|entry|
                        entry.ticket.channel_id == CHANNEL && entry.ticket.key["identity"]["primary"] == message)?;
                    let settlement = history.native_settlement(&saved.namespace, &saved.ticket).ok()?;
                    let outcome = settlement.outcome?;
                    (settlement.cleanup_complete && outcome.disposition == Disposition::Executed
                        && !saved.receipts.is_empty()).then_some(outcome.range).flatten()
                }).collect();
                let posts = intake.posts.to(CHANNEL);
                let posted = (1..=1 + followups.len()).all(|n| {
                    let body = format!("HTTP session answered {n}");
                    posts.iter().any(|post| post.contains(&body))
                });
                if let Some(completed) = ranges.as_ref()
                    && posted
                    && intake.mailbox.has_active_turn().await == Ok(false)
                    && inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL).is_none()
                {
                    Ok(completed.clone())
                } else {
                    let registered: Vec<_> = registrations.iter()
                        .filter(|r| r.ticket.channel_id == CHANNEL)
                        .map(|r| (&r.ticket.key["identity"]["primary"], &r.receipts, &r.exact_frame_hash,
                            r.ticket.source.as_ref().map(|source| source.offset),
                            history.native_settlement(&r.namespace, &r.ticket)
                                .map(|saved| (saved.outcome.map(|outcome| outcome.disposition), saved.cleanup_complete, saved.extra))))
                        .collect();
                    Err(format!("ranges={ranges:?}, registered={registered:?}, active={:?}, posts={:?}, {}",
                        intake.mailbox.snapshot().await.active_user_message_id,
                        intake.posts.to(CHANNEL), intake.writer_state()))
                }
            }, LIMIT, "the writer settles all inputs and releases the old lease").await
        })).unwrap();
        assert!(settlements.windows(2).all(|pair| pair[0][1] <= pair[1][0]));
        for n in 1..=1 + followups.len() {
            let body = format!("HTTP session answered {n}");
            assert_eq!(intake.posts.to(CHANNEL).iter().filter(|post| post.contains(&body)).count(), 1);
        }
        assert_eq!(fx.rig.sends().len(), sent_count);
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
        let (drive, _, mut passes) = actual_drive(&intake);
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
        hide_bound_source(&started);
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
        std::fs::rename(started.path.with_extension("unavailable"), &started.path).unwrap();
        assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        assert!(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                .is_some_and(|live| live.turn_nonce == row.turn_nonce)
        );
        let mut watched_generation = None;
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
            assert_ne!(read.generation, 0);
            assert_eq!(read.message, original.message_id);
            assert_eq!(
                *watched_generation.get_or_insert(read.generation),
                read.generation
            );
            assert_eq!(
                read.verdict,
                crate::services::discord::queue_io::input_owner::held_watch::Verdict::Keep,
                "a ready clear cannot spend its wake on its own unfinished attempt"
            );
        }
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
        let (_, observed) =
            crate::services::discord::queue_io::input_owner::held_watch::watch_observed(
                drive.clone(),
                original.message_id,
            );
        let read = crate::test_support::wait::await_within(observed, LIMIT)
            .await
            .unwrap();
        assert_eq!(
            read.verdict,
            crate::services::discord::queue_io::input_owner::held_watch::Verdict::Wake,
            "the first read after unwind must wake the front: {:?}",
            read.read
        );
        retried
            .recv_timeout(LIMIT)
            .expect("own unwind releases the pending source wake");
        release.send(()).unwrap();
        let settled = source_input_settled(&intake, &original, &heads).await;
        crate::test_support::wait::await_within(
            binding_resolved(&session, &path, fx.logical(), &nonce),
            LIMIT,
        )
        .await;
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
