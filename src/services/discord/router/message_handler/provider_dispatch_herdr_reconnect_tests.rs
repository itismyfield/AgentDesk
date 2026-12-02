//! A dcserver restart between two turns of a launched Herdr pane: the restart pass reconnects the
//! execution only through a matched read of its pane, and the next turn takes its prompt once.

use super::*;
use crate::services::discord::recovery_engine::herdr_reader::{
    ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
};

#[path = "root_replaced_recovery_tests.rs"]
mod root_replaced_recovery_tests;

/// A first turn launches the pane and binds it, as T-E1 does; returns the launched nonce and
/// session.
pub(super) fn launch(fx: &Fixture, launcher: &Arc<Launcher>) -> (String, Started) {
    launch_with(fx, launcher, || {
        let started = fx.start_provider(launcher, true)?;
        fx.answer(&started);
        Some(started)
    })
}

/// A provider start with composer readiness and no timestamped source evidence to replay.
pub(super) fn launch_pinless(fx: &Fixture, launcher: &Arc<Launcher>) -> (String, Started) {
    launch_with(fx, launcher, || {
        let started = fx.start_provider(launcher, false)?;
        crate::services::claude_tui::readiness::test_support::pre_source(
            fx.logical(),
            &started.path,
        );
        fx.started.store(true, Ordering::SeqCst);
        let (status, _) = fx.ingress.send_envelope(
            &format!("/hooks/claude/SessionStart?session_id={}", started.session),
            &json!({"session_id": started.session, "source": "startup",
                "transcript_path": started.path}),
            None,
            Some(&started.envelope),
        );
        assert_eq!(status, 202);
        fx.answer_with_submit_before_transcript(&started);
        Some(started)
    })
}

pub(super) fn launch_with(
    fx: &Fixture,
    launcher: &Arc<Launcher>,
    play: impl FnOnce() -> Option<Started>,
) -> (String, Started) {
    let started = Mutex::new(None);
    let (result, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(launcher), || {
        *started.lock().unwrap() = play();
    });
    assert_eq!(result, Ok(()));
    assert_eq!(fx.row(), Some(HostedState::Bound));
    let nonce = launcher.nonces.lock().unwrap()[0].clone();
    (nonce, started.into_inner().unwrap().unwrap())
}

/// What a dcserver restart forgets, then its rehydrate pass on this node's endpoint.
fn restart_and_reconnect(fx: &Fixture) -> ReconnectCounts {
    forget_restarted_source();
    let _runtime = fx.rt.enter();
    let _registry = fx.rig.registry_on_this_thread();
    fx.rig.show_panes(&[PANE]);
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    reconnect_display_pass(fx, &shared)
}

fn forget_restarted_source() {
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
    crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(CHANNEL);
}

fn display_registry(fx: &Fixture, nonce: &str) -> impl Drop + use<> {
    let marker = crate::services::herdr_launch::workspace_marker(fx.logical(), nonce);
    fx.rig.show_labeled_pane(&marker);
    fx.rig.launch_registry_on_this_thread()
}

fn display_shared(fx: &Fixture) -> Arc<crate::services::discord::SharedData> {
    let _runtime = fx.rt.enter();
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    Arc::get_mut(&mut shared).unwrap().token_hash = TOKEN.into();
    shared
}

fn reconnect_display_pass(
    fx: &Fixture,
    shared: &Arc<crate::services::discord::SharedData>,
) -> ReconnectCounts {
    let _runtime = fx.rt.enter();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
    reconnect_restarted_herdr_with_shared(shared, &crate::services::provider::ProviderKind::Claude);
    reconnect_counts()
}

#[test]
fn reconnect_does_not_wait_for_display_rename_pg() {
    let fx = Fixture::new("reconnect-display", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = launch(&fx, &launcher);
    fx.rt.block_on(async {
        let updated = sqlx::query(
            "UPDATE herdr_execution_workspaces
             SET display_state = 'requested', display_name = 'reconnect-display'
             WHERE execution_nonce = $1",
        )
        .bind(&nonce)
        .execute(&fx.pool)
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
    });
    forget_restarted_source();
    let _registry = display_registry(&fx, &nonce);
    let shared = display_shared(&fx);
    let (rename_started, release_rename) = fx.rig.hold_next_rename();

    assert_eq!(reconnect_display_pass(&fx, &shared).published, 1);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(
        binding.and_then(|binding| binding.session_id),
        Some(started.session)
    );
    rename_started
        .recv_timeout(Duration::from_secs(3))
        .expect("the reader schedules the recorded display");
    assert_eq!(reconnect_display_pass(&fx, &shared).published, 1);
    release_rename
        .send(())
        .expect("the Bound source reattaches while the rename reply is held");
    let renames = fx
        .rig
        .requests()
        .into_iter()
        .filter(|request| request["method"] == "workspace.rename")
        .count();
    assert_eq!(renames, 1);
}

/// The second turn's provider answers its prompt once paste and Enter arrived.
fn second_turn(fx: &Fixture, launcher: &Arc<Launcher>, started: &Started) -> Result<(), String> {
    let row = fx.record();
    let (result, _) = fx.turn(&row, &fx.ports(launcher), || {
        if wait_for(&fx.finished, "the prompt", || fx.rig.sends().len() == 4) {
            let session = &started.session;
            let user = json!({"type": "user", "sessionId": session, "timestamp": chrono::Utc::now().to_rfc3339(),
                "message": {"role": "user", "content": "질문"}});
            let answer = json!({"type": "assistant", "sessionId": session, "message": {
                "role": "assistant", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "답"}]}});
            let done = json!({"type": "system", "subtype": "turn_duration", "sessionId": session});
            append(&started.path, &[user, answer, done]);
        }
    });
    result
}

// T-R1: the restart forgets the attached source; the pass reads the pane as the Bound execution,
// restores the logged source, and the next turn takes exactly one paste and Enter.
#[test]
fn t_r1_a_restart_reconnects_a_matched_bound_pane_and_its_next_turn_prompts_once_pg() {
    let fx = Fixture::new("reconnect", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = launch(&fx, &launcher);
    let counts = restart_and_reconnect(&fx);
    let reconnected = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(counts, reconnected);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(
        binding.and_then(|binding| binding.session_id),
        Some(started.session.clone())
    );
    assert_eq!(second_turn(&fx, &launcher, &started), Ok(()));
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), 4, "{sends:?}");
    assert_eq!(sends[2..], prompt_sends()[..]);
    assert_eq!(
        launcher.creates.load(Ordering::SeqCst),
        1,
        "nothing relaunched"
    );
}

#[test]
fn reconnect_recovers_the_display_of_a_backfilled_bound_execution_pg() {
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
    const NAME: &str = "이전-실행-claude";
    let fx = Fixture::new("backfilled-display", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, _) = launch(&fx, &launcher);
    let sends = fx.rig.sends();
    let discord = fx.rt.block_on(async {
        // A Bound execution backfilled by 0205 has pane/evidence but no display request.
        sqlx::query(
            "UPDATE herdr_execution_workspaces SET display_state = 'none', display_name = NULL
             WHERE execution_nonce = $1",
        )
        .bind(&nonce)
        .execute(&fx.pool)
        .await
        .unwrap();
        MockDiscord::start_with(Arc::new(|method, path| {
            (method == axum::http::Method::GET && path.ends_with(&format!("/channels/{CHANNEL}")))
                .then(|| {
                    (
                        200,
                        json!({"id": CHANNEL.to_string(), "type": 0, "guild_id": "2",
                        "name": NAME, "position": 0, "permission_overwrites": [], "nsfw": false}),
                    )
                })
        }))
        .await
    });
    let _http = crate::services::discord::test_fixtures::rest_for_test(discord.http.clone());
    forget_restarted_source();
    let _registry = display_registry(&fx, &nonce);
    assert_eq!(
        reconnect_display_pass(&fx, &display_shared(&fx)).published,
        1
    );
    fx.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let display: (String, Option<String>) = sqlx::query_as(
                    "SELECT display_state, display_name FROM herdr_execution_workspaces
                     WHERE execution_nonce = $1",
                )
                .bind(&nonce)
                .fetch_one(&fx.pool)
                .await
                .unwrap();
                if display.0 == "shown" {
                    assert_eq!(display.1.as_deref(), Some(NAME));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a backfilled Bound execution should show its actual channel name");
    });
    assert!(matches!(fx.record(), HostedRecord::Known(record) if record.execution_nonce == nonce));
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    assert_eq!(fx.rig.sends(), sends);
}

// T-R2: the pane's root shell was started again after the launch recorded it: the pass restores
// nothing, and the next turn writes nothing and launches nothing.
#[test]
fn t_r2_a_replaced_root_shell_reconnects_nothing_and_takes_no_input_pg() {
    let fx = Fixture::new("root-replaced", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = launch(&fx, &launcher);
    fx.rig.restart_shell(&context_of(&nonce));
    let counts = restart_and_reconnect(&fx);
    let withheld = ReconnectCounts {
        channels: 1,
        withheld: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(counts, withheld);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(binding, None);
    assert!(second_turn(&fx, &launcher, &started).is_err());
    assert_eq!(
        fx.rig.sends().len(),
        2,
        "no input after the launch's own prompt"
    );
    assert_eq!(
        launcher.creates.load(Ordering::SeqCst),
        1,
        "nothing relaunched"
    );
}

/// The launched execution's own SessionStart(clear) Pending of `cleared`, as its hook logs it
/// before the cleared session's transcript exists; returns where that transcript goes.
pub(super) fn clear_pending(fx: &Fixture, cleared: &str) -> std::path::PathBuf {
    use crate::services::tui_prompt_dedupe::binding_events::{
        self, BindingCause, CauseSource, HookSignal, Proposal,
    };
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        fx.cwd.path(),
        cleared,
        None,
    )
    .unwrap();
    let text = path.display().to_string();
    let payload = json!({"source": "clear", "session_id": cleared, "transcript_path": text});
    let hook = HookSignal::from_payload_for_test("session_start", &payload);
    let proposal = Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: fx.logical(),
        session_id: Some(cleared),
        path: &text,
        replaced: None,
        cause: CauseSource::Hook(BindingCause::Clear),
        hook: Some(&hook),
    };
    crate::services::tmux_common::with_tmux_source_authority(fx.logical(), |_| {
        binding_events::record_pending(&proposal).unwrap();
    });
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(fx.logical()) else {
        panic!("the launched execution has a nonce");
    };
    let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
        (name == "AGENTDESK_BINDING_CONTEXT").then(|| context_of(&nonce).into_os_string())
    })
    .encode()
    .unwrap();
    let cleared_start = Started {
        session: cleared.into(),
        path: path.clone(),
        envelope,
    };
    let _registry = fx.rig.registry_on_this_thread();
    assert_eq!(cleared_start.hook(fx, "SessionStart", &payload), 202);
    path
}

/// The next turn after the clear: its provider writes the cleared session's transcript once paste
/// and Enter arrived.
fn cleared_turn(
    fx: &Fixture,
    launcher: &Arc<Launcher>,
    cleared: &str,
    path: &Path,
) -> Result<(), String> {
    let row = fx.record();
    let (result, _) = fx.turn(&row, &fx.ports(launcher), || {
        if wait_for(&fx.finished, "the prompt", || fx.rig.sends().len() == 4) {
            let user = json!({"type": "user", "sessionId": cleared, "timestamp": chrono::Utc::now().to_rfc3339(),
                "message": {"role": "user", "content": "질문"}});
            let answer = json!({"type": "assistant", "sessionId": cleared, "message": {
                "role": "assistant", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "답"}]}});
            let done = json!({"type": "system", "subtype": "turn_duration", "sessionId": cleared});
            append(path, &[user, answer, done]);
        }
    });
    result
}

/// The pane's latest logged record resolves the clear's Pending to the cleared session.
fn resolved_to(cleared: &str, logical: &str) -> bool {
    use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, binding_events_since};
    let events = binding_events_since(CHANNEL, 0).unwrap();
    let pane: Vec<_> = events
        .iter()
        .filter(|e| e.tmux_session == logical)
        .collect();
    let pending = pane.iter().rev().find_map(|e| match &e.new {
        BindingTarget::Pending {
            payload_session_id, ..
        } if payload_session_id == cleared => Some(e.seq),
        _ => None,
    });
    matches!(pane.last().map(|e| &e.new), Some(BindingTarget::Resolved { pending_seq, source })
        if Some(*pending_seq) == pending && source.session_id == cleared)
}

// A restart while a clear's own Pending waits admits the execution without a restored source;
// the next turn prompts the cleared session once and its transcript resolves the Pending.
#[test]
fn a_restart_after_a_pending_clear_prompts_the_cleared_session_once_pg() {
    let fx = Fixture::new("clear-restart", None);
    let launcher = Arc::new(Launcher::default());
    let (_, _) = launch(&fx, &launcher);
    let cleared = uuid();
    let path = clear_pending(&fx, &cleared);
    let counts = restart_and_reconnect(&fx);
    let admitted = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(counts, admitted);
    // Published for health, yet AwaitingClear restores no source.
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(binding, None, "no source is restored for a waiting clear");
    let result = cleared_turn(&fx, &launcher, &cleared, &path);
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), 4, "{sends:?} {result:?}");
    assert_eq!(sends[2..], prompt_sends()[..]);
    assert!(
        resolved_to(&cleared, fx.logical()),
        "the Pending resolved: {result:?}"
    );
    assert_eq!(result, Ok(()));
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(binding.and_then(|b| b.session_id), Some(cleared));
    assert_eq!(
        launcher.creates.load(Ordering::SeqCst),
        1,
        "nothing relaunched"
    );
}

// Without a restart the old session's source is still attached: the next turn after the clear
// still takes its prompt on the cleared session, once.
#[test]
fn the_turn_after_a_pending_clear_prompts_the_cleared_session_once_pg() {
    let fx = Fixture::new("clear-live", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = launch(&fx, &launcher);
    let cleared = uuid();
    let path = clear_pending(&fx, &cleared);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(binding.and_then(|b| b.session_id), Some(started.session));
    let result = cleared_turn(&fx, &launcher, &cleared, &path);
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), 4, "{sends:?} {result:?}");
    assert_eq!(sends[2..], prompt_sends()[..]);
    assert!(
        resolved_to(&cleared, fx.logical()),
        "the Pending resolved: {result:?}"
    );
    assert_eq!(result, Ok(()));
}

/// Two clears with no prompt between them; returns the second's session and transcript.
fn two_clears(fx: &Fixture) -> (String, std::path::PathBuf) {
    clear_pending(fx, &uuid());
    let latest = uuid();
    let path = clear_pending(fx, &latest);
    (latest, path)
}

/// The next turn prompts `cleared` once, reads its transcript and resolves its Pending.
fn assert_prompts_once(fx: &Fixture, launcher: &Arc<Launcher>, cleared: &str, path: &Path) {
    let result = cleared_turn(fx, launcher, cleared, path);
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), 4, "{sends:?} {result:?}");
    assert_eq!(sends[2..], prompt_sends()[..], "one paste and Enter");
    assert!(
        resolved_to(cleared, fx.logical()),
        "the latest Pending resolved: {result:?}"
    );
    assert_eq!(result, Ok(()));
}

/// Rewrites the pane's logged record `back` lines from the end, as a hand other than the writer.
fn forge(back: usize, edit: impl Fn(&mut Value)) {
    use crate::services::tui_prompt_dedupe::binding_events::{self, BINDING_EVENTS_DIR};
    let log = (binding_events::test_root().unwrap())
        .join(BINDING_EVENTS_DIR)
        .join(format!("{CHANNEL}.log"));
    let text = std::fs::read_to_string(&log).unwrap();
    let mut lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let at = lines.len() - 1 - back;
    edit(&mut lines[at]);
    let lines: Vec<String> = lines.iter().map(Value::to_string).collect();
    std::fs::write(&log, lines.join("\n") + "\n").unwrap();
    binding_events::forget_channel_for_tests(CHANNEL);
}

// Two clears with no prompt between them: the next turn prompts the latest cleared session once,
// alone, and reads that session's transcript.
#[test]
fn the_turn_after_two_pending_clears_prompts_the_latest_cleared_session_once_pg() {
    let fx = Fixture::new("clear-twice-live", None);
    let launcher = Arc::new(Launcher::default());
    let _ = launch(&fx, &launcher);
    let (cleared, path) = two_clears(&fx);
    assert_prompts_once(&fx, &launcher, &cleared, &path);
}

// A restart while the second of two clears waits admits the execution without a restored source;
// the next turn prompts the latest cleared session once.
#[test]
fn a_restart_after_two_pending_clears_prompts_the_latest_cleared_session_once_pg() {
    let fx = Fixture::new("clear-twice-restart", None);
    let launcher = Arc::new(Launcher::default());
    let _ = launch(&fx, &launcher);
    let (cleared, path) = two_clears(&fx);
    let counts = restart_and_reconnect(&fx);
    let admitted = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(counts, admitted);
    // Published for health, yet AwaitingClear restores no source.
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(binding, None, "no source is restored for a waiting clear");
    assert_prompts_once(&fx, &launcher, &cleared, &path);
}

/// Two clears, then `edit` on the record `back` lines from the end: a restart restores and admits
/// nothing, and the next turn takes no prompt.
fn assert_forged_chain_refused(tag: &str, back: usize, edit: impl Fn(&mut Value)) {
    let fx = Fixture::new(tag, None);
    let launcher = Arc::new(Launcher::default());
    let _ = launch(&fx, &launcher);
    let (cleared, path) = two_clears(&fx);
    forge(back, edit);
    let counts = restart_and_reconnect(&fx);
    let withheld = ReconnectCounts {
        channels: 1,
        withheld: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(counts, withheld);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(binding, None);
    let result = cleared_turn(&fx, &launcher, &cleared, &path);
    assert!(result.is_err(), "{result:?}");
    assert_eq!(fx.rig.sends().len(), 2, "no prompt after the launch's");
    assert!(!resolved_to(&cleared, fx.logical()));
}

// Another execution's Pending inside a clear chain breaks it: it is not this execution's clear.
#[test]
fn a_clear_chain_through_another_executions_pending_is_not_restored_pg() {
    assert_forged_chain_refused("chain-foreign", 1, |line| {
        line["execution_nonce"] = json!("f".repeat(32))
    });
}

// A clear Pending taken from another source than the one its execution logged is not its clear.
#[test]
fn a_clear_pending_taken_from_another_source_is_not_restored_pg() {
    assert_forged_chain_refused("chain-old", 0, |line| {
        line["old"]["session_id"] = json!("elsewhere")
    });
}

// A clear Pending whose hook named another transcript than the cleared session's own is refused
// before any prompt, so the turn never waits on a file nothing writes.
#[test]
fn a_clear_pending_naming_another_transcript_takes_no_prompt_pg() {
    let fx = Fixture::new("clear-elsewhere", None);
    let launcher = Arc::new(Launcher::default());
    let _ = launch(&fx, &launcher);
    let cleared = uuid();
    let path = clear_pending(&fx, &cleared);
    forge(0, |line| {
        line["new"]["pending"]["payload_transcript_path"] = json!("/tmp/elsewhere.jsonl")
    });
    let result = cleared_turn(&fx, &launcher, &cleared, &path);
    let sends = fx.rig.sends().len();
    assert_eq!(sends, 2, "no prompt after the launch's: {result:?}");
    let error = result.unwrap_err();
    assert!(error.contains("names another transcript"), "{error}");
}

#[test]
fn awaiting_clear_after_real_readiness_restart_sends_once_and_preserves_old_cursor_pg() {
    let fx = Fixture::new("clear-proof-boot", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = launch(&fx, &launcher);
    super::tmux_launch_tests::read_through(&started.path, &started.session);
    let cursor_dir = crate::config::runtime_root()
        .unwrap()
        .join("o_store")
        .join(CHANNEL.to_string())
        .join("cursor");
    let cursor = std::fs::read_dir(cursor_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old_cursor = std::fs::read(&cursor).unwrap();
    let cleared = uuid();
    let path = clear_pending(&fx, &cleared);
    crate::services::claude_tui::readiness::test_support::forget_session(fx.logical());
    assert_eq!(restart_and_reconnect(&fx).published, 1);
    assert_eq!(cleared_turn(&fx, &launcher, &cleared, &path), Ok(()));
    assert_eq!(fx.rig.sends().len(), 4, "one paste and Enter after restart");
    assert_eq!(
        std::fs::read(&cursor).unwrap(),
        old_cursor,
        "old cursor is unchanged"
    );
}

fn assert_invalid_clear_adoption(invalid: &str) {
    use crate::services::claude_tui::readiness;
    use crate::services::tui_prompt_dedupe::binding_context::observe_spawn_nonce_marker;
    use crate::services::tui_prompt_dedupe::binding_events::{self, BindingTarget};

    let fx = Fixture::new(&format!("clear-refused-{invalid}"), None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, _) = launch(&fx, &launcher);
    let cleared = uuid();
    let path = clear_pending(&fx, &cleared);
    let previous =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    let replacements = || {
        binding_events::records_strict(CHANNEL)
            .expect("durable binding history is readable")
            .expect("durable binding history is complete")
            .into_iter()
            .filter(|event| {
                event.tmux_session == fx.logical()
                    && matches!(
                        &event.new,
                        BindingTarget::Source(_) | BindingTarget::Resolved { .. }
                    )
            })
            .collect::<Vec<_>>()
    };
    let previous_replacements = replacements();
    let previous_sends = fx.rig.sends();
    assert_eq!(previous_sends.len(), 2, "the launched turn submitted once");
    assert!(
        readiness::observe(fx.logical(), Some(&path)).is_some(),
        "the authentic clear has current public readiness before {invalid}"
    );
    let certified = PathBuf::from(crate::services::tmux_common::session_temp_path(
        fx.logical(),
        "claude_clear_ready",
    ));
    assert!(
        certified.is_file(),
        "actual hook persisted clear certification"
    );
    match invalid {
        "nonce" => std::fs::write(
            crate::services::tmux_common::session_temp_path(fx.logical(), "spawn_nonce"),
            uuid::Uuid::new_v4().simple().to_string(),
        )
        .unwrap(),
        "pending" => forge(0, |event| event["cause"] = json!("unknown")),
        "missing-proof" => std::fs::remove_file(&certified).unwrap(),
        "newer-start" => {
            let proof: Value = serde_json::from_slice(&std::fs::read(&certified).unwrap()).unwrap();
            let published: chrono::DateTime<chrono::Utc> =
                serde_json::from_value(proof["published"].clone()).unwrap();
            readiness::test_support::restore_bound_start(
                fx.logical(),
                published + chrono::Duration::nanoseconds(1),
            );
        }
        "fake-proof" | "consumed" => {
            let mut value: Value =
                serde_json::from_slice(&std::fs::read(&certified).unwrap()).unwrap();
            if invalid == "fake-proof" {
                value["pending"]["seq"] = json!(u64::MAX);
            } else {
                value["consumed"] = json!(true);
                readiness::test_support::forget_session(fx.logical());
            }
            std::fs::write(&certified, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        _ => panic!("unexpected invalid fixture"),
    }
    assert!(
        !readiness::adopt_awaiting_clear(fx.logical(), &nonce, &path),
        "{invalid}"
    );
    assert_eq!(
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()),
        previous,
        "{invalid}: adoption preserves the old binding"
    );
    assert_eq!(
        replacements(),
        previous_replacements,
        "{invalid}: adoption appends no durable source replacement"
    );
    assert!(
        readiness::observe(fx.logical(), Some(&path)).is_none(),
        "{invalid}: invalid certification cannot grant public clear readiness"
    );
    if invalid == "nonce" {
        assert_ne!(
            observe_spawn_nonce_marker(fx.logical()),
            crate::services::tui_prompt_dedupe::binding_context::SpawnNonceMarker::Known(nonce)
        );
    }
    let result = cleared_turn(&fx, &launcher, &cleared, &path);
    assert!(
        result.is_err(),
        "{invalid}: the actual driver refuses: {result:?}"
    );
    assert_eq!(
        fx.rig.sends(),
        previous_sends,
        "{invalid}: the actual driver adds no paste or Enter"
    );
    assert_eq!(
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()),
        previous,
        "{invalid}: the actual driver preserves the old binding"
    );
    assert_eq!(
        replacements(),
        previous_replacements,
        "{invalid}: the actual driver appends no durable source replacement"
    );
    assert_eq!(
        fx.row(),
        Some(HostedState::Bound),
        "{invalid}: no retirement"
    );
    assert_eq!(
        launcher.creates.load(Ordering::SeqCst),
        1,
        "{invalid}: no replacement execution was launched"
    );
}

#[test]
fn awaiting_clear_rejects_a_forged_certificate_with_authentic_pending_pg() {
    assert_invalid_clear_adoption("fake-proof");
}

#[test]
fn awaiting_clear_rejects_a_changed_nonce_before_any_retirement_pg() {
    assert_invalid_clear_adoption("nonce");
}

#[test]
fn awaiting_clear_rejects_a_changed_pending_before_any_retirement_pg() {
    assert_invalid_clear_adoption("pending");
}

#[test]
fn awaiting_clear_rejects_a_missing_certificate_with_authentic_pending_pg() {
    assert_invalid_clear_adoption("missing-proof");
}

#[test]
fn awaiting_clear_rejects_a_consumed_certificate_without_volatile_start_pg() {
    assert_invalid_clear_adoption("consumed");
}

#[test]
fn awaiting_clear_rejects_an_older_clear_after_a_newer_bound_start_pg() {
    assert_invalid_clear_adoption("newer-start");
}

#[test]
fn awaiting_clear_adoption_blocks_stale_same_session_close_until_pre_source_is_visible_pg() {
    use crate::services::claude_tui::readiness;
    use crate::services::tmux_common as tc;
    use crate::services::tui_prompt_dedupe as dedupe;
    let fx = Fixture::new("clear-atomic", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, _) = launch(&fx, &launcher);
    let old = dedupe::runtime_binding_for_tmux_session(fx.logical()).unwrap();
    let cleared = uuid();
    let path = clear_pending(&fx, &cleared);
    let logical = fx.logical().to_owned();
    let log_root = dedupe::binding_events::test_root();
    let (announced, observed) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (contended, blocked) = std::sync::mpsc::channel();
    let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let closer_nonce = nonce.clone();
    let closer_log_root = log_root.clone();
    let publisher = std::thread::spawn(move || {
        dedupe::binding_events::set_test_root(log_root.as_deref());
        readiness::CLEAR_AFTER_PUBLICATION.with_borrow_mut(|slot| {
            *slot = Some(Box::new(move || {
                announced.send(()).unwrap();
                wait.recv_timeout(LIMIT).expect("release clear adoption");
            }))
        });
        readiness::adopt_awaiting_clear(&logical, &nonce, &path)
    });
    observed
        .recv_timeout(LIMIT)
        .expect("pre-source cache published while authority is held");
    let (logical, closed_in_thread) = (fx.logical().to_owned(), Arc::clone(&closed));
    let closer = std::thread::spawn(move || {
        dedupe::binding_events::set_test_root(closer_log_root.as_deref());
        tc::SOURCE_AUTHORITY_CONTENDED.with_borrow_mut(|slot| {
            *slot = Some(Box::new(move || {
                contended.send(()).unwrap();
            }))
        });
        tc::with_tmux_source_authority(&logical, |authority| {
            let now =
                dedupe::runtime_binding_for_tmux_session_under_source_authority(authority).unwrap();
            let pending = crate::services::claude::herdr_turn::awaited_clear(
                CHANNEL,
                &logical,
                &closer_nonce,
            )
            .unwrap();
            let old_ready = now.session_id.as_deref() == Some(pending.session_id.as_str());
            let new_ready = pending.transcript.as_deref().is_some_and(|path| {
                Path::new(path).file_stem().and_then(|s| s.to_str())
                    == Some(pending.session_id.as_str())
            });
            if old_ready {
                closed_in_thread.fetch_add(1, Ordering::SeqCst);
            }
            (now == old, old_ready, new_ready)
        })
    });
    blocked
        .recv_timeout(LIMIT)
        .expect("same-session close authorization blocked on source authority");
    assert_eq!(closed.load(Ordering::SeqCst), 0);
    release.send(()).unwrap();
    assert!(crate::test_support::wait::join_within(publisher, LIMIT));
    assert_eq!(
        crate::test_support::wait::join_within(closer, LIMIT),
        (true, false, true)
    );
    assert_eq!(
        closed.load(Ordering::SeqCst),
        0,
        "stale source cannot authorize a close callback"
    );
}

#[test]
fn awaiting_clear_certification_supersedes_an_older_or_same_tick_volatile_start_pg() {
    for equal_tick in [false, true] {
        let fx = Fixture::new(&format!("clear-start-race-{equal_tick}"), None);
        let launcher = Arc::new(Launcher::default());
        launch(&fx, &launcher);
        let cleared = uuid();
        let path = clear_pending(&fx, &cleared);
        let proof =
            crate::services::tmux_common::session_temp_path(fx.logical(), "claude_clear_ready");
        let proof: Value = serde_json::from_slice(&std::fs::read(proof).unwrap()).unwrap();
        let published: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(proof["published"].clone()).unwrap();
        let prior = if equal_tick {
            published
        } else {
            published - chrono::Duration::nanoseconds(1)
        };
        crate::services::claude_tui::readiness::test_support::restore_bound_start(
            fx.logical(),
            prior,
        );
        assert_eq!(
            cleared_turn(&fx, &launcher, &cleared, &path),
            Ok(()),
            "equal_tick={equal_tick}"
        );
        assert_eq!(fx.rig.sends().len(), 4, "one new paste and Enter");
        assert_eq!(
            crate::services::claude_tui::readiness::test_support::retained_sources(fx.logical()),
            1,
            "only the new current source remains"
        );
    }
}

#[test]
fn awaiting_clear_missing_or_consumed_proof_cannot_use_a_missing_binding_fallback_pg() {
    for consumed in [false, true] {
        let fx = Fixture::new(&format!("clear-no-fallback-{consumed}"), None);
        let launcher = Arc::new(Launcher::default());
        launch(&fx, &launcher);
        let cleared = uuid();
        let path = clear_pending(&fx, &cleared);
        let proof =
            crate::services::tmux_common::session_temp_path(fx.logical(), "claude_clear_ready");
        if consumed {
            let mut value: Value = serde_json::from_slice(&std::fs::read(&proof).unwrap()).unwrap();
            value["consumed"] = json!(true);
            std::fs::write(&proof, serde_json::to_vec(&value).unwrap()).unwrap();
        } else {
            std::fs::remove_file(&proof).unwrap();
        }
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(fx.logical());
        assert!(cleared_turn(&fx, &launcher, &cleared, &path).is_err());
        assert_eq!(
            fx.rig.sends().len(),
            2,
            "an invalid clear cannot reach the payload callback"
        );
    }
}
