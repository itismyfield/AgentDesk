use super::*;
use crate::services::claude_tui::readiness;
use crate::services::discord::queue_io::input_owner::held_watch;
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;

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
    forget_readiness(fx, idle);
}

fn forget_readiness(fx: &Fixture, idle: bool) {
    let screen = std::fs::read_to_string(
        std::path::Path::new(crate::runtime_layout::REPO_ROOT)
            .join("tests/fixtures/tui_input/claude-2.1.293-idle.txt"),
    )
    .expect("read claude-2.1.293-idle.txt fixture");
    let busy = format!("✻ Thinking… (12s · esc to interrupt)\n{screen}");
    let text = if idle { screen } else { busy };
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
    front_delivers_once(|fx, started| restored(fx, started, true));
}

#[test]
fn a_resumed_herdr_turn_stays_idle_and_delivers_the_next_input_once_pg() {
    use crate::services::tui_turn_state::{
        TuiTurnState::Idle, observe_claude_jsonl_running_turn_state,
        observe_claude_jsonl_turn_state,
    };

    let mut before_input = None;
    front_delivers_once(|_, started| {
        append_resumed_turn(
            started,
            json!({"subtype":"turn_duration","durationMs":9254}),
        );
        before_input = Some((
            observe_claude_jsonl_turn_state(&started.path),
            observe_claude_jsonl_running_turn_state(&started.path),
        ));
    });
    assert_eq!(before_input, Some((Idle, Idle)));
}

#[test]
fn a_resumed_quiet_stop_without_a_live_proof_delivers_once_after_restart_pg() {
    front_delivers_once(|fx, started| {
        append_resumed_turn(
            started,
            json!({"subtype":"stop_hook_summary","toolUseID":uuid(),
            "preventedContinuation":false,"hookErrors":[],"hookAdditionalContext":[],"stopReason":""}),
        );
        forget_readiness(fx, true);
        assert!(readiness::observe_restored(fx.logical(), Some(&started.path)).is_none());
    });
}

fn append_resumed_turn(started: &Started, mut terminal: Value) {
    let session = &started.session;
    let now = chrono::Utc::now().to_rfc3339();
    terminal["type"] = json!("system");
    terminal["sessionId"] = json!(session);
    terminal["uuid"] = json!(uuid());
    terminal["timestamp"] = json!(now);
    append(
        &started.path,
        &[
            json!({"type":"user","uuid":uuid(),"sessionId":session,"timestamp":now,
                "message":{"role":"user","content":"상태 확인"}}),
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,
                "apiBlockIndex":0,"message":{"id":uuid(),"role":"assistant","stop_reason":null,
                    "content":[{"type":"text","text":"확인했습니다."}]}}),
            terminal,
            json!({"type":"ai-title","aiTitle":"상태 확인","sessionId":session}),
            json!({"type":"mode","mode":"normal","sessionId":session}),
            json!({"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":session}),
            json!({"type":"session-owner","sessionId":session}),
            json!({"type":"atis-latch","sessionId":session}),
            json!({"type":"api-request-route","sessionId":session}),
        ],
    );
}

#[test]
fn a_restored_photo_post_delivers_the_next_input_once_pg() {
    front_delivers_once(|fx, started| {
        photo_completion(started);
        forget_readiness(fx, true);
    });
}

#[test]
fn a_live_photo_post_delivers_the_next_input_once_pg() {
    front_delivers_once(|fx, started| {
        missing_input::append_terminal(started, "before-photo");
        let proof =
            readiness::observe(fx.logical(), Some(&started.path)).expect("prior turn ended");
        let reservation = readiness::reserve(proof).expect("start the photo turn");
        assert!(reservation.current_for_test());
        photo_completion(started);
        show_idle_screen(fx);
    });
}

fn photo_completion(started: &Started) {
    let session = &started.session;
    let now = chrono::Utc::now().to_rfc3339();
    append(
        &started.path,
        &[
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,
                    "message":{"role":"assistant","stop_reason":"tool_use","content":[
                        {"type":"tool_use","id":"post-photo","name":"mcp__discord__send_file",
                         "input":{"filename":"photo.jpg"}}]}}),
            json!({"type":"user","uuid":uuid(),"sessionId":session,"timestamp":now,
                    "message":{"role":"user","content":[{"type":"tool_result",
                        "tool_use_id":"post-photo","content":[{"type":"text",
                            "text":"Posted photo.jpg"}]}]}}),
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,
                    "message":{"role":"assistant","stop_reason":"end_turn","content":[
                        {"type":"text","text":"사진을 올렸어요."}]}}),
            json!({"type":"system","subtype":"turn_duration","sessionId":session,
                    "durationMs":9254}),
            json!({"type":"permission-mode","sessionId":session,
                    "permissionMode":"bypassPermissions"}),
        ],
    );
}

fn front_delivers_once(restore: impl FnOnce(&Fixture, &Started)) {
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
    restore(&fx, &started);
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

/// A tool call the previous process never finished reads as running past a large record and the
/// markers; the idle pane still takes the original once, through the busy writer, and settles it.
#[test]
fn an_unfinished_tool_before_a_restart_delivers_the_original_once_to_the_idle_pane_pg() {
    let fx = Fixture::with_root(
        "restart-unfinished-tool",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    let session = &started.session;
    append(
        &started.path,
        &[
            json!({"type":"user","uuid":uuid(),"sessionId":session,
                "message":{"role":"user","content":"run a long tool"}}),
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"apiBlockIndex":0,
                "message":{"id":"killed-tool","role":"assistant","stop_reason":"tool_use",
                "content":[{"type":"tool_use","id":"tool","name":"Bash","input":{}}]}}),
            json!({"type":"file-history-snapshot","sessionId":session,"pad":"x".repeat(70_000)}),
            json!({"type":"mode","sessionId":session}),
            json!({"type":"permission-mode","sessionId":session}),
        ],
    );
    readiness::test_support::forget_session(fx.logical());
    assert!(readiness::observe(fx.logical(), Some(&started.path)).is_none());
    assert!(readiness::observe_restored_reply(fx.logical(), Some(&started.path)).is_none());
    show_idle_screen(&fx);
    let heads = late_tests::write_on_enter(&fx, &intake, session, &started.path, false);
    intake.runtime.block_on(async {
        let counts = dispatch::OwnerTurn::probes(CHANNEL);
        let front = intake.front().await;
        let original = front.1.clone();
        let start =
            dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
        assert_eq!(tokio::time::timeout(LIMIT, start).await.unwrap(), Ok(()));
        let after = dispatch::OwnerTurn::probes(CHANNEL);
        assert_eq!((after.0 - counts.0, after.1 - counts.1), (1, 0));
        let sends = fx.rig.sends();
        assert_eq!(sends.len() - before, 2, "one paste and one Enter");
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
        assert_eq!(heads.lock().unwrap().len(), 2);
        for head in heads.lock().unwrap().iter() {
            assert_eq!(head["original"]["message_id"], original.message_id);
            assert_eq!(head["attempt"]["target"]["execution_nonce"], nonce);
        }
        let state = intake
            .mailbox
            .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let state = state.await.unwrap();
        assert_eq!(state["items"], json!([]), "{state}");
        assert_eq!(state["retained_inputs"], json!([]), "{state}");
        assert!(state["head_injection"].is_null(), "{state}");
        assert!(state["refused_fronts"].is_null() && state["refused_inputs"].is_null());
        assert_eq!(discard_notices(&intake), 0);
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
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

/// A permission-mode tail leaves the turn undecided while the same pane can take input.
#[test]
fn a_verified_pane_with_unknown_jsonl_delivers_the_original_once_pg() {
    front_delivers_once(|fx, started| {
        use crate::services::tui_turn_state::{
            TuiTurnState, observe_claude_jsonl_running_turn_state,
        };

        let pin = crate::services::tui_prompt_dedupe::binding_events::pinned_source(
            CHANNEL,
            fx.logical(),
        )
        .unwrap()
        .expect("the live execution has a pinned source");
        assert_eq!(pin.path, started.path);
        assert_eq!(pin.session_id, started.session);
        append(
            &started.path,
            &[
                json!({"type":"result","sessionId":started.session}),
                json!({"type":"permission-mode","sessionId":started.session}),
            ],
        );
        assert_eq!(
            observe_claude_jsonl_running_turn_state(&started.path),
            TuiTurnState::Unknown,
        );
        show_idle_screen(fx);
    });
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

/// Pulls the held original's due forward: it settles unsent with one reason notice,
/// no direct discard notice, no key and no body left in the queue.
async fn settles_at_due(
    fx: &Fixture,
    intake: &Intake,
    original: &PendingQueueItem,
    before: usize,
    heads: &Arc<Mutex<Vec<Value>>>,
) {
    let (held, due, wait_ms) = intake
        .mailbox
        .v2_request(move |slot| {
            let hold = slot.as_ref().ok_or("no owner")?.front_hold();
            let hold = hold.ok_or("the hold has no due")?;
            Ok((
                hold.identity_held_at_ms.is_some(),
                hold.due_at_ms,
                hold.due_at_ms - hold.started_at_ms,
            ))
        })
        .await
        .unwrap();
    assert!(held);
    assert_eq!(wait_ms, 10_000);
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
    let screen = std::fs::read_to_string(
        std::path::Path::new(crate::runtime_layout::REPO_ROOT)
            .join("tests/fixtures/tui_input/claude-2.1.293-idle.txt"),
    )
    .expect("read claude-2.1.293-idle.txt fixture");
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
