//! The owner's idle Claude submit after its observer: a retired session notifies, never resends.
use super::*;

/// A session that died before any output reaches the turn's relay as a notice that nothing
/// was resent, and the owner's turn ends in error; an observed end passes through unnoticed.
#[test]
fn a_retired_owner_session_notifies_without_resending() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let retired = ClaudeTuiWarmFollowupSubmitOutcome::FallThroughRecreate;
    assert!(owner_settles(retired, &sender).is_err());
    let sent: Vec<_> = receiver.try_iter().collect();
    assert!(
        matches!(&sent[..], [StreamMessage::Text { content }, StreamMessage::Done { .. }]
            if content.contains(OWNER_RETIRED_NOTICE)),
        "{sent:?}"
    );
    let ended = ClaudeTuiWarmFollowupSubmitOutcome::Terminal(Ok(()));
    assert_eq!(owner_settles(ended, &sender), Ok(()));
    assert!(receiver.try_recv().is_err());
}

#[test]
fn b2_legacy_warm_submit_and_reader_collect_the_actual_token() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-warm.jsonl");
    let (session, sid, frame) = ("b2-legacy-warm", "warm-sid", "warm own");
    let user = |id: &str| {
        serde_json::json!({"type":"user","uuid":id,"sessionId":sid,
        "message":{"role":"user","content":frame}})
    };
    let past = format!(
        "{}\n{{\"type\":\"system\",\"subtype\":\"turn_duration\"}}\n",
        user("past")
    );
    std::fs::write(&path, &past).unwrap();
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    tui_prompt_dedupe::register_tmux_runtime_binding(
        session,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(sid.into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    crate::services::claude_tui::readiness::test_support::pre_source(session, &path);
    tmux.on_enter(&path,&format!("{}\n{}\n{}",user("warm-a"),
        serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"finished"}]}}),
        serde_json::json!({"type":"system","subtype":"stop_hook_summary"})));
    let token = std::sync::Arc::new(CancelToken::new());
    token.bind_claude_tmux_session(session);
    let (sender, _receiver) = std::sync::mpsc::channel();
    let outcome = guarded_outcome::with_owner(None, || {
        run_claude_tui_warm_followup_submit_and_stream(
            &FollowupHost::legacy_tmux(session),
            ClaudeTuiWarmFollowupSubmitPlan {
                submit_existing_session: true,
                recheck_busy_before_submit: false,
            },
            false,
            session,
            sid,
            &path,
            path.to_str().unwrap(),
            frame,
            sender,
            Some(token.clone()),
            None,
            crate::services::claude_tui::hook_server::subscribe_hook_events(),
        )
    });
    assert!(matches!(
        outcome,
        ClaudeTuiWarmFollowupSubmitOutcome::Terminal(Ok(()))
    ));
    let pin = token
        .native_stop
        .receipt_sink()
        .observed()
        .expect("legacy warm must forward its token receipt")
        .unwrap();
    assert_eq!(pin.uuid, "warm-a");
    assert_eq!(
        pin.range.0,
        past.len() as u64,
        "the writer boundary excludes the past input"
    );
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    tui_prompt_dedupe::clear_tmux_runtime_binding(session);
}

/// What an in-CLI `/clear` appends to the session it leaves (Claude 2.1.316, production launch).
fn clear_suffix() -> String {
    const FIXTURE: &str = include_str!(
        "../../../../tests/fixtures/hook_payload/claude-2.1.316.transcript-prefix.jsonl"
    );
    let line = FIXTURE
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|row| row["case"] == "suffix_after_cli_clear")
        .unwrap();
    format!("{}\n", line["record"])
}

/// A live pane whose observer is built on session `before` while `after` may be adopted later.
struct ClearedPane {
    // Restore PATH and root before releasing rotations, dedupe, and finally the shared env lock.
    tmux: crate::services::claude_tui::input::submission::tests::ScriptedTmux,
    _root: crate::config::TestEnvVarGuard,
    _rotations: std::sync::MutexGuard<'static, ()>,
    _dedupe: std::sync::MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    _runtime_root: tempfile::TempDir,
    dir: tempfile::TempDir,
    session: String,
    before: String,
    after: String,
}

impl ClearedPane {
    fn new() -> Self {
        use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
        // Env precedes dedupe and rotations, matching the Codex warm fixture to avoid a cycle.
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        // Rotation tests clear the adopted-session map under their own lock; hold it so they wait.
        let rotations =
            crate::services::tui_prompt_dedupe::lock_claude_session_rotations_for_tests();
        let runtime_root = tempfile::tempdir().unwrap();
        let root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            runtime_root.path(),
        );
        let pane = Self {
            tmux: ScriptedTmux::new(&view("", false)),
            _root: root,
            _rotations: rotations,
            _dedupe: dedupe,
            _env_lock: env_lock,
            _runtime_root: runtime_root,
            dir: tempfile::tempdir().unwrap(),
            session: format!("AgentDesk-claude-clear-{}", uuid::Uuid::new_v4().simple()),
            before: uuid::Uuid::new_v4().to_string(),
            after: uuid::Uuid::new_v4().to_string(),
        };
        // A live pane, so only a receipt, a rebind or the grace ends the observer's wait.
        pane.tmux.set_dead(false);
        let idle = "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n";
        std::fs::write(pane.path(&pane.before), idle).unwrap();
        pane.bind(&pane.before.clone());
        pane
    }

    fn path(&self, sid: &str) -> std::path::PathBuf {
        self.dir.path().join(format!("{sid}.jsonl"))
    }

    fn bind(&self, sid: &str) {
        use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
        tui_prompt_dedupe::register_tmux_runtime_binding(
            &self.session,
            TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: self.path(sid).display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(sid.to_string()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        crate::services::claude_tui::readiness::test_support::pre_source(
            &self.session,
            &self.path(sid),
        );
    }

    /// One answered turn of `prompt` in session `sid`.
    fn turn(sid: &str, prompt: &str, text: &str) -> String {
        let user = serde_json::json!({"type":"user","uuid":format!("u-{sid}"),"sessionId":sid,
            "message":{"role":"user","content":prompt}});
        let answer = serde_json::json!({"type":"assistant","message":{"role":"assistant",
            "content":[{"type":"text","text":text}]}});
        let stop = serde_json::json!({"type":"system","subtype":"stop_hook_summary"});
        format!("{user}\n{answer}\n{stop}\n")
    }

    /// Runs `observe` to its end (cancelled after 15 s) and returns what it relayed and how long.
    fn read(
        &self,
        observe: Box<dyn FnOnce() -> Result<(), String> + Send>,
        cancel: &std::sync::Arc<CancelToken>,
        receiver: std::sync::mpsc::Receiver<StreamMessage>,
    ) -> (Result<(), String>, String, std::time::Duration) {
        let started = std::time::Instant::now();
        let (finished, done) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let result = observe();
            let _ = finished.send(());
            result
        });
        if done
            .recv_timeout(std::time::Duration::from_secs(15))
            .is_err()
        {
            cancel
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let result = reader.join().unwrap();
        let text = receiver
            .try_iter()
            .filter_map(|message| match message {
                StreamMessage::Text { content } => Some(content),
                _ => None,
            })
            .collect();
        (result, text, started.elapsed())
    }
}

impl Drop for ClearedPane {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&self.session);
        crate::services::tui_prompt_dedupe::forget_hook_adopted_claude_session_id(&self.session);
    }
}

/// `/clear`'s session is adopted after the owner's observer was built and the old session took
/// the clear's metadata: the submit's answer is read from the session the pane moved to.
#[test]
fn an_owner_observer_built_before_clear_adoption_reads_the_adopted_session() {
    let pane = ClearedPane::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    let cancel = std::sync::Arc::new(CancelToken::new());
    let observe = owner_observer(
        (&pane.session, "after clear", 7_896_203),
        (None, pane.dir.path()),
        sender,
        cancel.clone(),
    )
    .expect("the observer resolves the pane's session before the submit");
    let mut old = std::fs::OpenOptions::new()
        .append(true)
        .open(pane.path(&pane.before))
        .unwrap();
    std::io::Write::write_all(&mut old, clear_suffix().as_bytes()).unwrap();
    let answered = ClearedPane::turn(
        &pane.after,
        "after clear",
        "answered in the adopted session",
    );
    std::fs::write(pane.path(&pane.after), answered).unwrap();
    pane.bind(&pane.after.clone());
    crate::services::tui_prompt_dedupe::record_hook_adopted_claude_session_id(
        &pane.session,
        &pane.after,
    );
    let (result, text, _) = pane.read(observe, &cancel, receiver);
    assert!(
        text.contains("answered in the adopted session"),
        "the observer must read the adopted session's answer: {text:?}"
    );
    assert_eq!(result, Ok(()));
}

/// `/clear`'s session is adopted after the grace, while the observer reads the old session with
/// no receipt of this submit: the answer is read once from the adopted session and the turn ends.
#[test]
fn an_owner_observer_moves_once_to_a_session_adopted_after_the_grace() {
    let pane = ClearedPane::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    let cancel = std::sync::Arc::new(CancelToken::new());
    let observe = owner_observer(
        (&pane.session, "late clear", 7_889_301),
        (None, pane.dir.path()),
        sender,
        cancel.clone(),
    )
    .expect("the observer resolves the pane's session before the submit");
    let mut old = std::fs::OpenOptions::new()
        .append(true)
        .open(pane.path(&pane.before))
        .unwrap();
    std::io::Write::write_all(&mut old, clear_suffix().as_bytes()).unwrap();
    let (finished, done) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let result = observe();
        let _ = finished.send(());
        result
    });
    // The old session's metadata is read only once the grace is over.
    let mut seen = Vec::new();
    let reading_old = std::time::Instant::now() + REBIND_GRACE + std::time::Duration::from_secs(10);
    loop {
        let left = reading_old.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(left) {
            Ok(StreamMessage::OutputOffset { .. }) => break,
            Ok(other) => seen.push(other),
            Err(error) => panic!("the observer never read the old session: {error}"),
        }
    }
    std::fs::write(
        pane.path(&pane.after),
        ClearedPane::turn(&pane.after, "late clear", "answered after the grace"),
    )
    .unwrap();
    pane.bind(&pane.after.clone());
    crate::services::tui_prompt_dedupe::record_hook_adopted_claude_session_id(
        &pane.session,
        &pane.after,
    );
    if done
        .recv_timeout(std::time::Duration::from_secs(30))
        .is_err()
    {
        cancel
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let result = reader.join().unwrap();
    let text: String = seen
        .into_iter()
        .chain(receiver.try_iter())
        .filter_map(|message| match message {
            StreamMessage::Text { content } => Some(content),
            _ => None,
        })
        .collect();
    assert_eq!(
        text.matches("answered after the grace").count(),
        1,
        "the adopted session's answer is relayed once: {text:?}"
    );
    assert_eq!(result, Ok(()));
}

