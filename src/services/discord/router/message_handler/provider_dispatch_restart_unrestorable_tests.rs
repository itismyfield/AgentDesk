use super::*;
use crate::services::claude_tui::readiness;
use crate::services::discord::queue_io::input_owner::held_watch::{self, Verdict};
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;

/// A proofless Busy hold no read can restore ends at the owner's due: nothing reaches the pane, the
/// original is refused without its body and one notice is posted; the hold never stays kept.
#[test]
fn an_unrestorable_busy_hold_ends_at_its_due_with_one_notice_and_no_key_pg() {
    let fx = Fixture::with_root(
        "restart-unrestorable-held-front",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch_pinless(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::with_expected_pin(&fx, &started, ExpectedPin::Registered);
    append(
        &started.path,
        &[
            json!({"type":"user","uuid":uuid(),"sessionId":started.session,
            "timestamp":chrono::Utc::now().to_rfc3339(),
            "message":{"role":"user","content":"work that never reports its end"}}),
        ],
    );
    readiness::test_support::forget_session(fx.logical());
    assert!(readiness::observe_restored_reply(fx.logical(), Some(&started.path)).is_none());
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let front = intake.front().await;
        let original = front.1.clone();
        let (entered, resume) =
            discord::router::intake_dispatch::after_upload_take(ChannelId::new(CHANNEL))
                .await
                .pause();
        let start =
            dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
        let holder = async {
            tokio::time::timeout(LIMIT, entered).await.unwrap().unwrap();
            intake.install_holder(&fx, &started).await;
            resume.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(tokio::time::timeout(LIMIT, start), holder);
        assert!(
            result
                .expect("the busy admission holds")
                .is_err_and(|e| e.starts_with("NotSent("))
        );
        let (_, observed) =
            held_watch::watch_observed(source_retry_drive(&intake), original.message_id);
        let look = tokio::time::timeout(LIMIT, observed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            look.verdict,
            Verdict::Keep,
            "the hold is real before its due"
        );
        let settled = crate::test_support::wait::poll_within(
            async || {
                let snapshot = intake
                    .mailbox
                    .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
                let snapshot = snapshot.await?;
                let told = snapshot["refused_fronts"][0]["notice"]["enqueued"] == true;
                told.then_some(snapshot)
                    .ok_or_else(|| "the held front is not settled yet".into())
            },
            LIMIT,
            "readiness due settlement",
        );
        let snapshot = settled.await.unwrap();
        let entry = &snapshot["refused_fronts"][0];
        assert_eq!(
            entry["input"]["identity"]["primary"], original.message_id,
            "{snapshot}"
        );
        assert!(
            entry["reason"]
                .as_str()
                .unwrap()
                .starts_with("readiness_deadline: ")
        );
        assert_eq!(snapshot["items"], json!([]), "{snapshot}");
        assert!(snapshot["head_injection"].is_null() && !snapshot.to_string().contains(INPUT));
        assert_eq!(fx.rig.sends().len(), before, "no key reached the pane");
        assert!(heads.lock().unwrap().is_empty());
        let pool = intake.shared.pg_pool.clone().expect("PG test pool");
        let notices: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'refused.readiness_unproven'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(notices, 1);
    });
}

/// The same proofless Busy hold ends by delivery once the turn it waited behind is over and the
/// restored current reply plus an idle screen prove the pane ready: one send, no refusal.
#[test]
fn a_restored_reply_ends_the_same_busy_hold_with_one_delivery_and_no_refusal_pg() {
    let fx = Fixture::with_root(
        "restart-restored-held-front",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    let mut end = crate::services::tui_turn_state::idle_compaction_tests::end_turn();
    end["sessionId"] = json!(started.session);
    end["timestamp"] = json!(chrono::Utc::now().to_rfc3339());
    append(&started.path, &[end]);
    let records = crate::services::tui_turn_state::idle_compaction_tests::tail();
    let records: Vec<_> = (records.into_iter())
        .map(|mut record| {
            record["sessionId"] = json!(started.session);
            record
        })
        .collect();
    append(&started.path, &records);
    readiness::test_support::forget_session(fx.logical());
    assert!(readiness::observe(fx.logical(), Some(&started.path)).is_none());
    let idle = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/tui_input/claude-2.1.293-idle.txt"
    ));
    let show = |text: &str| {
        fx.rig.answer(
            "pane.read",
            json!({"type":"pane_read","read":{
        "pane_id":PANE,"source":"recent_unwrapped","text":text,"revision":2,"truncated":false}}),
        )
    };
    show(&format!("✻ Thinking… (12s · esc to interrupt)\n{idle}"));
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let front = intake.front().await;
        let original = front.1.clone();
        let (entered, resume) =
            discord::router::intake_dispatch::after_upload_take(ChannelId::new(CHANNEL))
                .await
                .pause();
        let start =
            dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
        let holder = async {
            tokio::time::timeout(LIMIT, entered).await.unwrap().unwrap();
            intake.install_holder(&fx, &started).await;
            resume.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(tokio::time::timeout(LIMIT, start), holder);
        assert!(
            result
                .expect("the busy admission holds")
                .is_err_and(|e| e.starts_with("NotSent("))
        );
        let (_, observed) =
            held_watch::watch_observed(source_retry_drive(&intake), original.message_id);
        let look = tokio::time::timeout(LIMIT, observed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(look.verdict, Verdict::Keep);
        let (_, observed) =
            held_watch::watch_observed(source_retry_drive(&intake), original.message_id);
        let token = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let persistence = discord::queue_persistence_context(
            &intake.shared,
            &ProviderKind::Claude,
            ChannelId::new(CHANNEL),
        );
        let _ = (intake.mailbox)
            .finish_turn_if_token(Some(token), persistence)
            .await;
        assert!(inflight::clear_inflight_state(
            &ProviderKind::Claude,
            CHANNEL
        ));
        show(idle);
        let look = tokio::time::timeout(LIMIT, observed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(look.verdict, Verdict::Wake);
        let snapshot = source_input_settled(&intake, &original, &heads).await;
        assert!(snapshot["refused_fronts"].is_null() && snapshot["refused_inputs"].is_null());
        let sends = fx.rig.sends();
        assert_eq!(sends.len() - before, 2, "the same original is sent once");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
    });
}

/// After the intake starts: the restarted pane's completed reply, lost proof and its screen.
fn restored(fx: &Fixture, started: &Started, idle: bool) {
    let mut end = crate::services::tui_turn_state::idle_compaction_tests::end_turn();
    end["sessionId"] = json!(started.session);
    end["timestamp"] = json!(chrono::Utc::now().to_rfc3339());
    let records = crate::services::tui_turn_state::idle_compaction_tests::tail();
    let records = records.into_iter().map(|mut record| {
        record["sessionId"] = json!(started.session);
        record
    });
    append(
        &started.path,
        &std::iter::once(end).chain(records).collect::<Vec<_>>(),
    );
    let screen = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/tui_input/claude-2.1.293-idle.txt"
    ));
    let busy = format!("✻ Thinking… (12s · esc to interrupt)\n{screen}");
    let text = if idle { screen.to_string() } else { busy };
    fx.rig.answer(
        "pane.read",
        json!({"type":"pane_read","read":{
        "pane_id":PANE,"source":"recent_unwrapped","text":text,"revision":2,"truncated":false}}),
    );
    readiness::test_support::forget_session(fx.logical());
}

/// With no active turn, a restored current reply and an idle screen at the first read delegate to
/// the Idle start: the original is pasted and entered once, nothing is requeued or refused.
#[test]
fn a_restored_reply_with_no_active_turn_delivers_the_original_once_pg() {
    let fx = Fixture::with_root(
        "restart-no-holder-ready",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    restored(&fx, &started, true);
    assert!(readiness::observe(fx.logical(), Some(&started.path)).is_none());
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let front = intake.front().await;
        let original = front.1.clone();
        let start =
            dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
        assert_eq!(tokio::time::timeout(LIMIT, start).await.unwrap(), Ok(()));
        let snapshot = source_input_settled(&intake, &original, &heads).await;
        assert!(snapshot["refused_fronts"].is_null() && snapshot["refused_inputs"].is_null());
        let sends = fx.rig.sends();
        assert_eq!(
            sends.len() - before,
            2,
            "the original is pasted and entered once"
        );
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
    });
}

/// A still-busy pane with no active turn holds the original under the readiness due; an idle
/// screen before that due sends it once, with no notice.
#[test]
fn a_restored_reply_on_a_busy_screen_with_no_active_turn_is_delivered_once_when_idle_pg() {
    let fx = Fixture::with_root(
        "restart-no-holder-busy-idle",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    restored(&fx, &started, false);
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let original = front_is_held(&fx, &intake, before, &heads).await;
        show_idle_screen(&fx);
        let snapshot = source_input_settled(&intake, &original, &heads).await;
        assert!(snapshot["refused_fronts"].is_null() && snapshot["refused_inputs"].is_null());
        let sends = fx.rig.sends();
        assert_eq!(sends.len() - before, 2, "one paste and one Enter");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        assert_eq!(discard_notices(&intake), 0);
    });
}

/// The same held original whose screen never turns idle is settled unsent at the readiness due,
/// pulled forward here: one reason notice, no key and no body left in the queue.
#[test]
fn a_restored_reply_on_a_busy_screen_with_no_active_turn_is_settled_unsent_pg() {
    let fx = Fixture::with_root(
        "restart-no-holder-busy",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    restored(&fx, &started, false);
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let original = front_is_held(&fx, &intake, before, &heads).await;
        settles_at_due(&fx, &intake, &original, before, &heads).await;
        assert!(heads.lock().unwrap().is_empty());
    });
}

/// After a restart the idle pane's Claude binding is not back yet, so its identity is unresolved
/// and retire reads the live pane as Unproven: the original is held, not discarded.
fn identity_unresolved_idle_front(name: &str, resolves: bool) {
    let fx = Fixture::with_root(name, None, crate::config::TestRuntimeRootGuard::new());
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    restored(&fx, &started, true);
    let tui = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
        .expect("the launched pane's Claude binding");
    assert!(crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(fx.logical()));
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let original = front_is_held(&fx, &intake, before, &heads).await;
        if !resolves {
            settles_at_due(&fx, &intake, &original, before, &heads).await;
            return;
        }
        // A terminal-direct turn ends in the pane; observing it brings the binding back.
        let now = chrono::Utc::now().to_rfc3339();
        append(
            &started.path,
            &[
                json!({"type":"user","uuid":uuid(),"sessionId":started.session,"timestamp":now,
                "message":{"role":"user","content":"typed in the pane"}}),
            ],
        );
        missing_input::append_terminal(&started, "terminal-direct-turn");
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(fx.logical(), tui);
        let snapshot = source_input_settled(&intake, &original, &heads).await;
        assert!(snapshot["refused_fronts"].is_null() && snapshot["refused_inputs"].is_null());
        let sends = fx.rig.sends();
        assert_eq!(sends.len() - before, 2, "one paste and one Enter");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        assert_eq!(discard_notices(&intake), 0);
    });
}

/// A terminal-direct turn resolves the identity; the held watch's next read then sends once.
#[test]
fn an_idle_pane_with_unresolved_identity_after_restart_is_delivered_once_after_a_terminal_turn_pg()
{
    identity_unresolved_idle_front("restart-identity-idle-resolved", true);
}

/// A binding that never comes back ends the hold at its due with one reason notice.
#[test]
fn an_idle_pane_whose_identity_never_resolves_is_settled_unsent_at_its_due_pg() {
    identity_unresolved_idle_front("restart-identity-idle-unresolved", false);
}

#[test]
fn an_unrestored_identity_warns_once_when_the_owner_refuses_its_front_pg() {
    use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, run_for_tests};
    use tracing::instrument::WithSubscriber;

    let fx = Fixture::with_root(
        "restart-identity-warning",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = discord::router::intake_gate::busy_inject::test_support::open_gate(CHANNEL);
    let intake = Intake::new(&fx, &started);
    restored(&fx, &started, true);
    fx.rig.show_panes(&[PANE]);
    assert!(crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(fx.logical()));

    crate::logging::test_capture::pin_callsite_interest();
    let logs = WarningLog::default();
    let writer = logs.clone();
    let trace = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    );

    intake.runtime.block_on(async {
        let front = intake.front().await;
        let message = front.1.message_id;
        let seed = trace.clone();
        let due = intake
            .mailbox
            .v2_request(move |slot| {
                tracing::dispatcher::with_default(&seed, || {
                    // Keep the real timer out of the scripted order of handoff and expiry.
                    let now = chrono::Utc::now().timestamp_millis() as u64 + 60_000;
                    let owner = slot.as_mut().ok_or("no owner")?;
                    Ok(owner
                        .hold_identity(&front, "busy_identity_unproven", now)?
                        .due_at_ms)
                })
            })
            .await
            .unwrap();

        for expire_during_handoff in [false, true] {
            let (shared, mailbox) = (intake.shared.clone(), intake.mailbox.clone());
            let (capture, captured) = (trace.clone(), logs.clone());
            let handoff: Handoff = Arc::new(move |front| {
                let (shared, mailbox) = (shared.clone(), mailbox.clone());
                let (capture, captured) = (capture.clone(), captured.clone());
                Box::pin(async move {
                    let result =
                        dispatch::start_idle_for_test(shared, ChannelId::new(CHANNEL), front).await;
                    assert_eq!(
                        result.as_ref().map_err(String::as_str),
                        Err("NotSent(\"retire: ProviderRunning\")")
                    );
                    assert!(
                        captured.front_warnings().is_empty(),
                        "reobserving a hold is quiet"
                    );
                    if expire_during_handoff {
                        mailbox
                            .v2_request(move |slot| {
                                tracing::dispatcher::with_default(&capture, || {
                                    let owner = slot.as_mut().ok_or("no owner")?;
                                    owner.tick(due - 1)?;
                                    assert_eq!(
                                        owner.front_hold().map(|hold| hold.due_at_ms),
                                        Some(due)
                                    );
                                    owner.tick(due)?;
                                    owner.tick(due)
                                })
                            })
                            .await
                            .unwrap();
                        assert_eq!(
                            captured.front_warnings().len(),
                            1,
                            "the committed refusal warns once"
                        );
                    }
                    result
                })
            });
            let (entered, resume) =
                discord::router::intake_dispatch::after_upload_take(ChannelId::new(CHANNEL))
                    .await
                    .pause();
            let drive = Arc::new(Drive {
                mailbox: intake.mailbox.clone(),
                channel: CHANNEL,
                handoff,
                settled: None,
            });
            let record = async {
                tokio::time::timeout(LIMIT, entered).await.unwrap().unwrap();
                let guard = discord::shared_state::test_rest::install(intake._api.http.clone());
                resume.send(()).unwrap();
                guard
            };
            let (finished, _record) = tokio::join!(
                tokio::time::timeout(LIMIT, run_for_tests(drive).with_subscriber(trace.clone())),
                record
            );
            finished.unwrap();
        }

        let snapshot = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
            .await
            .unwrap();
        assert_eq!(snapshot["items"], json!([]));
        assert_eq!(
            snapshot["refused_fronts"][0]["input"]["identity"]["primary"],
            message
        );
        assert_eq!(fx.rig.sends().len(), before);
        let warnings = logs.front_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].split_whitespace().next(), Some("WARN"));
        assert!(
            warnings[0].contains(&format!("message_id={message}")),
            "{warnings:?}"
        );
        assert!(
            warnings[0].contains("readiness_deadline: busy_identity_unproven"),
            "{warnings:?}"
        );
    });
}

pub(in crate::services::discord) fn assert_busy_source_refusal_warning() {
    use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, run_for_tests};
    use tracing::instrument::WithSubscriber;

    let fx = Fixture::new("busy-source-expiry-warning", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = discord::router::intake_gate::busy_inject::test_support::open_gate(CHANNEL);
    let _writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
    let mut intake = Intake::new(&fx, &started);
    let previous_runtime = missing_input::recording_runtime(&mut intake, &fx, false);
    fx.rig.answer(
        "pane.read",
        json!({"type":"pane_read","read":{
            "pane_id":PANE,"source":"recent_unwrapped","revision":2,"truncated":false,
            "text":"✻ Thinking… (12s · esc to interrupt)"
        }}),
    );
    readiness::test_support::forget_session(fx.logical());

    crate::logging::test_capture::pin_callsite_interest();
    let logs = WarningLog::default();
    let writer = logs.clone();
    let trace = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    );
    let at_commit = Arc::new(Mutex::new(None));
    let parked = started.path.with_extension("unavailable-while-busy");
    let message = intake.runtime.block_on(async {
        let _rest = discord::shared_state::test_rest::install(intake._api.http.clone());
        intake.install_holder(&fx, &started).await;
        let front = intake.front().await;
        let message = front.1.message_id;
        std::fs::rename(&started.path, &parked).unwrap();
        let (shared, mailbox) = (intake.shared.clone(), intake.mailbox.clone());
        let (capture, captured, committed) = (trace.clone(), logs.clone(), at_commit.clone());
        let handoff: Handoff = Arc::new(move |front| {
            let (shared, mailbox) = (shared.clone(), mailbox.clone());
            let (capture, captured, committed) =
                (capture.clone(), captured.clone(), committed.clone());
            Box::pin(async move {
                let result = dispatch::hand_busy(
                    (mailbox.clone(), shared.pg_pool.clone()),
                    ProviderKind::Claude,
                    (CHANNEL, front),
                    Some(shared),
                )
                .await;
                assert_eq!(
                    result.as_ref().map_err(String::as_str),
                    Err("NotSent(\"busy_source_unavailable\")")
                );
                assert_eq!(mailbox.has_active_turn().await, Ok(true));
                assert!(captured.front_warnings().is_empty());
                mailbox
                    .v2_request(move |slot| {
                        tracing::dispatcher::with_default(&capture, || {
                            let owner = slot.as_mut().ok_or("no owner")?;
                            let hold = owner.front_hold().ok_or("busy source hold has no due")?;
                            assert_eq!(hold.cause, "busy_readiness_unproven");
                            assert!(hold.identity_held_at_ms.is_none());
                            let due = hold.due_at_ms;
                            owner.tick(due - 1)?;
                            assert_eq!(owner.json()?["items"][0]["message_id"], message);
                            owner.tick(due)?;
                            owner.tick(due)?;
                            let snapshot = owner.json()?;
                            assert_eq!(snapshot["items"], json!([]));
                            assert_eq!(snapshot["retained_inputs"], json!([]));
                            assert!(snapshot["head_injection"].is_null());
                            assert_eq!(
                                snapshot["refused_fronts"][0]["input"]["identity"]["primary"],
                                message
                            );
                            assert_eq!(
                                snapshot["refused_fronts"][0]["reason"],
                                "readiness_deadline: busy_readiness_unproven"
                            );
                            assert!(!snapshot.to_string().contains(INPUT));
                            Ok(())
                        })
                    })
                    .await
                    .unwrap();
                *committed.lock().unwrap() = Some(captured.front_warnings());
                result
            })
        });
        let drive = Arc::new(Drive {
            mailbox: intake.mailbox.clone(),
            channel: CHANNEL,
            handoff,
            settled: None,
        });
        tokio::time::timeout(LIMIT, run_for_tests(drive).with_subscriber(trace.clone()))
            .await
            .unwrap();
        std::fs::rename(&parked, &started.path).unwrap();
        message
    });
    assert_eq!(fx.rig.sends().len(), before);
    drop(intake);
    drop(previous_runtime);

    let committed = at_commit.lock().unwrap().take().unwrap();
    assert_eq!(committed.len(), 1, "the committed refusal warns once");
    assert_eq!(
        logs.front_warnings(),
        committed,
        "the drive adds no duplicate"
    );
    let warning = &committed[0];
    assert_eq!(warning.split_whitespace().next(), Some("WARN"), "{warning}");
    assert!(
        warning.contains(&format!("message_id={message}")),
        "{warning}"
    );
    assert!(
        warning.contains("readiness_deadline: busy_readiness_unproven"),
        "{warning}"
    );
}

#[derive(Clone, Default)]
struct WarningLog(Arc<Mutex<Vec<u8>>>);

impl WarningLog {
    fn front_warnings(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains("owner front not delivered"))
            .map(str::to_owned)
            .collect()
    }
}

impl std::io::Write for WarningLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Starts the restored front: it is held with no key, no notice and a watch.
async fn front_is_held(
    fx: &Fixture,
    intake: &Intake,
    before: usize,
    heads: &Arc<Mutex<Vec<Value>>>,
) -> PendingQueueItem {
    let front = intake.front().await;
    let original = front.1.clone();
    let (entered, resume) =
        discord::router::intake_dispatch::after_upload_take(ChannelId::new(CHANNEL))
            .await
            .pause();
    let start =
        dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
    let record = async {
        tokio::time::timeout(LIMIT, entered).await.unwrap().unwrap();
        let guard = discord::shared_state::test_rest::install(intake._api.http.clone());
        resume.send(()).unwrap();
        guard
    };
    let (result, _record) = tokio::join!(tokio::time::timeout(LIMIT, start), record);
    let result = result.unwrap();
    assert!(result.is_err(), "the original is deferred: {result:?}");
    let state = intake
        .mailbox
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
    let state = state.await.unwrap();
    assert_eq!(state["items"], json!([original]), "{state}");
    assert_eq!(state["retained_inputs"], json!([]), "{state}");
    assert!(held_watch::has_watch(CHANNEL));
    assert_eq!(discard_notices(intake), 0);
    assert_eq!(fx.rig.sends().len(), before, "no key reached the pane");
    assert!(heads.lock().unwrap().is_empty());
    original
}

/// Pulls the held original's identity due forward: it settles unsent with one reason notice,
/// no direct discard notice, no key and no body left in the queue.
async fn settles_at_due(
    fx: &Fixture,
    intake: &Intake,
    original: &PendingQueueItem,
    before: usize,
    heads: &Arc<Mutex<Vec<Value>>>,
) {
    let due = intake
        .mailbox
        .v2_request(|slot| {
            let hold = slot.as_ref().ok_or("no owner")?.front_hold();
            let hold = hold.ok_or("the identity hold has no due")?;
            assert!(hold.identity_held_at_ms.is_some());
            assert_eq!(hold.due_at_ms - hold.started_at_ms, 10_000);
            Ok(hold.due_at_ms)
        })
        .await
        .unwrap();
    let ticked = intake
        .mailbox
        .v2_request(move |slot| slot.as_mut().ok_or("no owner")?.tick(due));
    ticked.await.unwrap();
    discord::queue_io::input_owner::drive::wake(source_retry_drive(intake));
    let settled = crate::test_support::wait::poll_within(
        async || {
            let snapshot = intake
                .mailbox
                .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
            let snapshot = snapshot.await?;
            let told = snapshot["refused_fronts"][0]["notice"]["enqueued"] == true;
            told.then_some(snapshot)
                .ok_or_else(|| "the held front is not settled yet".into())
        },
        LIMIT,
        "identity hold due settlement",
    );
    let snapshot = settled.await.unwrap();
    let entry = &snapshot["refused_fronts"][0];
    assert_eq!(entry["input"]["identity"]["primary"], original.message_id);
    assert_eq!(
        entry["reason"], "readiness_deadline: busy_identity_unproven",
        "{snapshot}"
    );
    assert_eq!(snapshot["items"], json!([]), "{snapshot}");
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    assert!(snapshot["head_injection"].is_null() && !snapshot.to_string().contains(INPUT));
    let pool = intake.shared.pg_pool.clone().expect("PG test pool");
    let notices: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'refused.readiness_unproven'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(notices, 1);
    assert_eq!(
        discard_notices(intake),
        0,
        "no second, direct discard notice"
    );
    assert_eq!(fx.rig.sends().len(), before, "no key reached the pane");
    assert!(heads.lock().unwrap().is_empty());
}

fn show_idle_screen(fx: &Fixture) {
    let screen = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/tui_input/claude-2.1.293-idle.txt"
    ));
    fx.rig.answer(
        "pane.read",
        json!({"type":"pane_read","read":{
        "pane_id":PANE,"source":"recent_unwrapped","text":screen,"revision":3,"truncated":false}}),
    );
}

fn discard_notices(intake: &Intake) -> usize {
    let notices = intake._api.take();
    (notices.iter())
        .filter(|call| call.contains("이 입력을 폐기했습니다"))
        .count()
}
