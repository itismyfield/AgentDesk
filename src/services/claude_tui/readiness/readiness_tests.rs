#[cfg(test)]
use super::test_support::forget_session;
pub use super::test_support::{after_first_look, daemon_restart};
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
#[cfg(test)]
use crate::services::claude_tui::hook_server;
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(test)]
use std::time::Duration;

pub struct Rig {
    _dir: tempfile::TempDir,
    pub session: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub ctx: BindingContext,
}
impl Default for Rig {
    fn default() -> Self {
        Self::new()
    }
}

impl Rig {
    pub fn new() -> Self {
        Self::for_channel(None)
    }
    fn for_channel(channel: Option<u64>) -> Self {
        initialize();
        let rig = Self::launched(channel, Utc::now());
        rig.hook("startup");
        rig
    }
    /// A launch created at `created_at` that has sent this ledger no Start.
    fn launched(channel: Option<u64>, created_at: DateTime<Utc>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects");
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let native = uuid::Uuid::new_v4().to_string();
        let session = format!("readiness-{}", uuid::Uuid::new_v4().simple());
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let path = project.join(format!("{native}.jsonl"));
        let ctx: BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":created_at,"execution_nonce":nonce,
            "tmux_session":session,"channel_id":channel,"owner_runtime_root":"fixture",
            "host":"readiness-test","expected_native_session_id":native,"launch_mode":"fresh",
            "provider_root":root
        }))
        .unwrap();
        crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(
            ctx.clone(),
        )
        .unwrap();
        let marker = crate::services::tmux_common::session_temp_path(&session, "spawn_nonce");
        fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        fs::write(marker, &ctx.execution_nonce).unwrap();
        tui_prompt_dedupe::register_tmux_runtime_binding(
            &session,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(native),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        Self {
            _dir: dir,
            session,
            path,
            root,
            ctx,
        }
    }
    fn append(&self, mut value: Value) {
        if value["sessionId"].is_null() {
            value["sessionId"] = json!(self.ctx.expected_native_session_id);
        }
        writeln!(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .unwrap(),
            "{value}"
        )
        .unwrap();
    }
    pub fn assistant(&self, text: &str) {
        self.append(json!({"type":"assistant","timestamp":Utc::now(),
            "message":{"role":"assistant","content":[{"type":"text","text":text}]}}));
    }
    pub fn terminal(&self) {
        self.append(json!({"type":"system","subtype":"turn_duration"}));
    }
    fn hook(&self, source: &str) {
        note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &self.session,
            &json!({"session_id":self.ctx.expected_native_session_id,"transcript_path":self.path,"source":source}),
            Some(&self.ctx),
            Some(Utc::now()),
            false,
        );
    }
    pub fn ready(&self) -> bool {
        observe(&self.session, Some(&self.path)).is_some()
    }
    pub fn send(&self) -> Result<(), super::super::guarded_outcome::SubmissionError> {
        super::super::input::send_warm_followup_owned(&self.session, "one original", None)
    }
}

#[cfg(unix)]
#[path = "clear_tests.rs"]
pub(crate) mod clear_tests;
#[cfg(test)]
#[path = "idle_compaction_tests.rs"]
mod idle_compaction_tests;
#[path = "restart_tests.rs"]
mod restart_tests;
#[cfg(unix)]
#[path = "wait_cause_tests.rs"]
mod wait_cause_tests;
impl Drop for Rig {
    fn drop(&mut self) {
        tui_prompt_dedupe::clear_tmux_runtime_binding(&self.session);
    }
}

#[test]
fn strict_terminal_rejects_running_soft_partial_unknown_and_moved_source() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("still streaming");
    assert!(!r.ready());
    r.append(json!({"type":"system","subtype":"stop_hook_summary"}));
    assert!(!r.ready());
    r.terminal();
    assert!(r.ready());
    r.append(json!({"type":"future-terminal"}));
    assert!(r.ready());
    r.terminal();
    let proof = observe(&r.session, None).unwrap();
    r.assistant("late assistant");
    assert!(reserve(proof).is_none());
    r.terminal();
    write!(
        OpenOptions::new().append(true).open(&r.path).unwrap(),
        "{{\"type\":"
    )
    .unwrap();
    assert!(!r.ready());
    fs::write(
        crate::services::tmux_common::session_temp_path(&r.session, "spawn_nonce"),
        "new-execution",
    )
    .unwrap();
    assert!(!r.ready());
}

#[test]
fn startup_and_clear_need_current_session_start_and_reserve_only_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for source in ["startup", "clear", "resume"] {
        let r = Rig::new();
        ledger()
            .entries
            .retain(|source, _| source.session != r.session);
        assert!(!r.ready());
        r.hook("compact");
        assert!(!r.ready());
        let mut old = r.ctx.clone();
        old.execution_nonce = "0".repeat(32);
        note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &r.session,
            &json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path,"source":source}),
            Some(&old),
            Some(Utc::now()),
            false,
        );
        assert!(!r.ready());
        r.hook(source);
        assert!(r.ready());
        let a = observe(&r.session, None).unwrap();
        let stale = observe(&r.session, None).unwrap();
        reserve(a).unwrap().sent();
        assert!(reserve(stale).is_none());
        assert!(!r.ready());
        r.assistant("done");
        r.terminal();
        assert!(r.ready());
        reserve(observe(&r.session, None).unwrap())
            .unwrap()
            .not_sent();
        assert!(r.ready());
    }
}

#[cfg(test)]
fn completed_clear_with_large_assistant() -> Rig {
    let r = Rig::new();
    r.hook("clear");
    let first = observe(&r.session, None).unwrap();
    assert!(first.stamp.is_none());
    reserve(first).unwrap().sent();
    r.append(json!({"type":"user","message":{"content":"count the orchard rows"}}));
    r.assistant(&"x".repeat(300 * 1024));
    r.terminal();
    r
}

#[test]
fn clear_large_turn_can_reserve_again_after_not_sent() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = completed_clear_with_large_assistant();
    let finished = observe(&r.session, None).expect("first observation settles the sent input");
    reserve(finished)
        .expect("reservation must recover the same completed turn")
        .not_sent();
    let retry = observe(&r.session, None).expect("completed turn after release");
    reserve(retry).expect("retry on unchanged bytes").not_sent();
}

#[test]
fn clear_large_turn_can_be_observed_twice_before_reserve() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = completed_clear_with_large_assistant();
    assert!(r.ready(), "first observation settles the sent input");
    let again = observe(&r.session, None).expect("second observation on unchanged bytes");
    reserve(again)
        .expect("reserve after two observations")
        .not_sent();
}

#[test]
fn clear_empty_file_created_before_first_reservation_allows_the_next_input() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.hook("clear");
    fs::File::create(&r.path).unwrap();
    let empty = observe(&r.session, None).expect("open clear with an empty file");
    assert_eq!(empty.stamp.as_ref().unwrap().len, 0);
    reserve(empty).unwrap().sent();
    r.assistant("the new orchard count");
    r.terminal();
    let next = observe(&r.session, None).expect("turn completed after the empty file");
    reserve(next).unwrap().not_sent();
}

#[test]
fn clear_before_file_admits_the_next_input_only_after_the_typed_turn_ends() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for init_before_submit in [false, true] {
        let r = Rig::new();
        assert!(!r.path.try_exists().unwrap());
        r.hook("clear");
        if init_before_submit {
            r.append(json!({"type":"system","subtype":"init"}));
        }
        note_hook(
            "claude",
            &HookEventKind::UserPromptSubmit,
            &r.session,
            &json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path,"prompt":"typed in the pane"}),
            Some(&r.ctx),
            Some(Utc::now()),
            false,
        );
        typed(&r);
        r.assistant("working on the typed question");
        assert!(observe_restored(&r.session, Some(&r.path)).is_none());
        r.terminal();
        let next = observe_restored(&r.session, Some(&r.path)).expect("typed turn finished");
        reserve(next).unwrap().sent();
    }
}

#[test]
fn clear_with_an_existing_file_requires_activity_after_its_length() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("already answered");
    r.terminal();
    r.hook("clear");
    assert!(!r.ready());
    typed(&r);
    r.assistant("new answer");
    r.terminal();
    assert!(r.ready());
}

#[test]
fn clear_with_a_stat_error_cannot_admit_a_later_typed_turn() {
    use std::io::ErrorKind;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    let project = r.path.parent().unwrap();
    fs::remove_dir(project).unwrap();
    fs::File::create(project).unwrap();
    assert!(fs::metadata(&r.path).is_err());
    assert!(!clear::transcript_missing(&r.path, ErrorKind::NotFound));
    r.hook("clear");
    assert!(!r.ready());
    fs::remove_file(project).unwrap();
    fs::create_dir(project).unwrap();
    typed(&r);
    r.assistant("answer after the lookup error");
    r.terminal();
    assert!(observe_restored(&r.session, Some(&r.path)).is_none());
}

#[test]
fn clear_before_file_requires_a_dated_turn_when_there_was_no_reservation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.hook("clear");
    r.append(json!({"type":"user","message":{"role":"user","content":"undated input"}}));
    r.terminal();
    assert!(!r.ready());
}

#[test]
fn clear_nonempty_start_cannot_admit_an_old_terminal() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.append(json!({"type":"system","subtype":"init"}));
    r.assistant("an answer before clear");
    r.terminal();
    let history = fs::read(&r.path).unwrap();
    fs::remove_file(&r.path).unwrap();
    r.hook("clear");
    let absent = observe(&r.session, None).unwrap();
    // Make the old transcript visible in two stages, with a probe after its init record.
    let init_end = history.iter().position(|&byte| byte == b'\n').unwrap() + 1;
    fs::write(&r.path, &history[..init_end]).unwrap();
    assert!(reserve(absent).is_none());
    reserve(observe(&r.session, None).unwrap())
        .unwrap()
        .not_sent();
    OpenOptions::new()
        .append(true)
        .open(&r.path)
        .unwrap()
        .write_all(&history[init_end..])
        .unwrap();
    assert!(!r.ready(), "a nonempty start cannot date the old terminal");
}

#[cfg(unix)]
#[test]
fn clear_stat_error_refuses_observation_and_reservation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.hook("clear");
    let absent = observe(&r.session, None).unwrap();
    std::os::unix::fs::symlink(r.path.file_name().unwrap(), &r.path).unwrap();
    assert!(r.path.try_exists().is_err());
    assert!(!r.ready());
    assert!(reserve(absent).is_none());
}

#[cfg(unix)]
#[test]
fn narrow_and_resized_composers_send_without_a_screen_ready_marker() {
    use super::super::input::submission::tests::ScriptedTmux;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("finished");
    r.terminal();
    let fixture = |width| {
        format!(
            "⚠ 1 MCP server(s) need authentication\n run /mcp\n\n{}\n❯\u{a0}\n{}\n  ⏵⏵ bypass permissions on\n  (shift+tab to cycle)\n",
            "─".repeat(width),
            "─".repeat(width)
        )
    };
    let narrow = fixture(46);
    assert!(narrow.lines().all(|line| line.chars().count() <= 46));
    assert!(!crate::services::claude_tui::input::final_prompt_ready(
        &crate::services::claude_tui::input::prompt_readiness_snapshot_from_capture(
            Some(&narrow),
            true
        )
    ));
    let tmux = ScriptedTmux::new(&narrow);
    tmux.set_dead(false);
    assert_eq!(
        crate::services::claude_tui::input::send_followup_prompt(&r.session, "one original", None),
        Ok(())
    );
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    for width in [120, 46, 80] {
        r.assistant("next turn");
        r.terminal();
        tmux.show(&fixture(width));
        assert_eq!(
            crate::services::claude_tui::input::send_followup_prompt(
                &r.session,
                "one original",
                None
            ),
            Ok(())
        );
    }
    assert_eq!(
        tmux.sends(),
        [
            "load", "paste", "Enter", "load", "paste", "Enter", "load", "paste", "Enter", "load",
            "paste", "Enter"
        ]
    );
}

#[cfg(unix)]
#[test]
fn person_draft_and_unread_capture_keep_keys_then_recover_without_a_switch() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    let _root = crate::config::TestRuntimeRootGuard::new();
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(Some(Duration::ZERO)));
    let r = Rig::new();
    r.assistant("finished");
    r.terminal();
    let tmux = ScriptedTmux::new(&view("a person's draft", false));
    tmux.set_dead(false);
    assert!(
        crate::services::claude_tui::input::send_followup_prompt(&r.session, "one original", None)
            .is_err()
    );
    assert!(tmux.sends().is_empty());
    tmux.show("transient redraw");
    assert!(
        crate::services::claude_tui::input::send_followup_prompt(&r.session, "one original", None)
            .is_err()
    );
    assert!(tmux.sends().is_empty());
    tmux.show(&format!(
        "Allow this tool?\nAllow  Deny\nEnter to confirm\n{}",
        view("", false)
    ));
    assert!(
        crate::services::claude_tui::input::send_followup_prompt(&r.session, "one original", None)
            .is_err()
    );
    assert!(tmux.sends().is_empty());
    tmux.show(&view("", false));
    assert_eq!(
        crate::services::claude_tui::input::send_followup_prompt(&r.session, "one original", None),
        Ok(())
    );
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(None));
}

#[cfg(unix)]
#[test]
fn output_guard_hold_and_blocked_fence_timer_and_late_assistant_before_final() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(Some(Duration::ZERO)));
    for text in [
        "answer [SYSTEM NOTIF",
        "done [SYSTEM NOTIFICATION - NOT USER INPUT] <task-id>private</task-id>",
    ] {
        let r = Rig::new();
        r.assistant(text);
        let tmux = ScriptedTmux::new(&view("", false));
        tmux.set_dead(false);
        let state = hook_server::HookServerState::new_with_claude_projects_root(r.root.clone());
        let response = runtime
            .block_on(
                hook_server::hook_receiver_router_with_state(state).oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/hooks/claude/Stop?session_id={}", r.session))
                        .header("content-type", "application/json")
                        .body(Body::from(json!({"transcript_path":r.path}).to_string()))
                        .unwrap(),
                ),
            )
            .unwrap();
        let bytes = runtime
            .block_on(to_bytes(response.into_body(), usize::MAX))
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["decision"],
            "block"
        );
        r.append(json!({"type":"system","subtype":"stop_hook_summary"}));
        r.terminal();
        assert!(
            prepare(
                &r.session,
                None,
                None,
                Duration::ZERO,
                super::super::input::PromptReadinessKind::ProvenWarmFollowup
            )
            .is_err()
        );
        assert!(!r.ready());
        assert!(r.send().is_err());
        assert!(tmux.sends().is_empty());
        r.assistant("late assistant");
        assert!(!r.ready());
        assert!(r.send().is_err());
        assert!(tmux.sends().is_empty());
        r.terminal();
        assert!(r.ready());
        assert_eq!(r.send(), Ok(()));
        assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    }
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(None));
}

#[test]
fn subagent_stop_and_reentrant_stop_cannot_clear_root_continuation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("needs continuation");
    let payload = json!({"transcript_path":r.path});
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.session,
        &payload,
        None,
        None,
        true,
    );
    r.terminal();
    assert!(!r.ready());
    note_hook(
        "claude",
        &HookEventKind::SubagentStop,
        &r.session,
        &payload,
        None,
        None,
        false,
    );
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.session,
        &json!({"transcript_path":r.path,"stop_hook_active":true}),
        Some(&r.ctx),
        Some(Utc::now()),
        false,
    );
    assert!(!r.ready());
    r.assistant("actual continuation");
    r.terminal();
    assert!(r.ready());
}

#[test]
fn restored_history_needs_new_activity_and_summary_needs_a_matching_stop() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("old answer");
    r.terminal();
    ledger()
        .entries
        .retain(|source, _| source.session != r.session);
    assert!(
        !r.ready(),
        "restoring mappings cannot restore an old Idle proof"
    );
    r.assistant("new answer");
    r.terminal();
    assert!(r.ready());
    let q = Rig::new();
    q.assistant("final answer");
    q.append(json!({"type":"system","subtype":"stop_hook_summary"}));
    assert!(!q.ready());
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &q.session,
        &json!({"transcript_path":q.path,"session_id":q.ctx.expected_native_session_id,"last_assistant_message":"final answer"}),
        Some(&q.ctx),
        Some(Utc::now()),
        false,
    );
    assert!(q.ready());
    reserve(observe(&q.session, None).unwrap()).unwrap().sent();
    q.append(json!({"type":"system","subtype":"stop_hook_summary"}));
    assert!(
        !q.ready(),
        "a duplicate old terminal cannot complete a newly reserved input"
    );
}

// A resume start admits over the exit metadata its history ends with, and closes for good on the
// first turn record or permission marker after it; that turn then needs its own terminal.
#[test]
fn resumed_start_closes_on_the_first_turn_record_or_permission_marker_after_it() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let old = Utc::now() - chrono::Duration::hours(1);
    let resumed = || {
        let r = Rig::new();
        r.append(json!({"type":"assistant","timestamp":old,
            "message":{"role":"assistant","content":[{"type":"text","text":"earlier answer"}]}}));
        r.terminal();
        r.append(json!({"type":"last-prompt"}));
        r.append(json!({"type":"cost-state"}));
        r.hook("resume");
        r.append(json!({"type":"tools-used"}));
        r
    };
    let r = resumed();
    assert!(r.ready(), "exit and resume metadata is no turn of this run");
    r.append(json!({"type":"user","timestamp":Utc::now(),
        "message":{"role":"user","content":"typed in the pane"}}));
    assert!(!r.ready(), "a prompt typed after the resume is Running");
    r.assistant("its answer");
    r.append(json!({"type":"system","subtype":"stop_hook_summary"}));
    assert!(
        !r.ready(),
        "the resume start cannot stand in for that turn's terminal"
    );
    r.terminal();
    assert!(r.ready());
    let r = resumed();
    r.append(json!({"type":"permission-mode","permissionMode":"default"}));
    assert!(
        !r.ready(),
        "a permission marker after the start is a turn starting"
    );
    let r = Rig::new();
    r.terminal();
    r.append(json!({"type":"user","timestamp":Utc::now(),
        "message":{"role":"user","content":"typed while the start hook ran"}}));
    r.hook("resume");
    assert!(
        !r.ready(),
        "a prompt this run already took is not its history"
    );
}

#[cfg(unix)]
#[test]
fn fresh_payload_waits_for_session_start_and_running_idle_path_sends_no_key() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    ledger()
        .entries
        .retain(|source, _| source.session != r.session);
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(Some(Duration::ZERO)));
    assert!(r.send().is_err());
    assert!(tmux.sends().is_empty());
    r.hook("startup");
    assert_eq!(r.send(), Ok(()));
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    r.assistant("still Running");
    assert!(r.send().is_err());
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    r.terminal();
    assert_eq!(r.send(), Ok(()));
    assert_eq!(
        tmux.sends(),
        ["load", "paste", "Enter", "load", "paste", "Enter"]
    );
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(None));
}

// The warm follow-up's timed-out hold says whether a later look can clear it: an idle restored
// source that proves nothing cannot, a turn still running can.
#[cfg(unix)]
#[test]
fn a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn() {
    use super::super::guarded_outcome::SubmissionError;
    use super::super::input::submission::tests::{ScriptedTmux, view};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("old answer");
    r.terminal();
    daemon_restart(&r.session);
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(Some(Duration::ZERO)));
    let unproven = || match r.send() {
        Err(SubmissionError::Held(hold)) => hold.unproven,
        other => panic!("the wait must hold: {other:?}"),
    };
    assert_eq!(
        unproven(),
        Some(Unproven::Retained),
        "nothing in flight can supply the evidence"
    );
    // Was "a source that moved waits": that hold had no wake, so a moved idle source now runs
    // counted windows and then settles on an idle screen.
    let idle = || Some(view("", false));
    let mut seen = watched(&r.session, None);
    for window in 0..3 {
        r.append(json!({"type":"ai-title"}));
        assert_eq!(seen.expired(idle), Expiry::Requiet, "window {window}");
    }
    r.append(json!({"type":"ai-title"}));
    assert_eq!(
        seen.expired(idle),
        Expiry::Unproven(Unproven::Refused),
        "the windows end"
    );
    // A window keeps the wait's first source: a relaunch over the same transcript is not its.
    let mut seen = watched(&r.session, None);
    r.append(json!({"type":"ai-title"}));
    assert_eq!(seen.expired(idle), Expiry::Requiet);
    let blank = || Some(" \n".to_owned());
    assert_eq!(
        seen.expired(blank),
        Expiry::Waits(WaitCause::Screen),
        "a blank screen is not read"
    );
    let mut relaunch = r.ctx.clone();
    relaunch.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    let marker = crate::services::tmux_common::session_temp_path(&r.session, "spawn_nonce");
    fs::write(&marker, &relaunch.execution_nonce).unwrap();
    tui_prompt_dedupe::binding_context::PreparedIncarnation::create(relaunch).unwrap();
    assert_eq!(
        seen.expired(idle),
        Expiry::Waits(WaitCause::SourceMoved),
        "a relaunched source waits"
    );
    fs::write(&marker, &r.ctx.execution_nonce).unwrap();
    r.assistant("still Running");
    assert_eq!(unproven(), None, "a running turn ends by itself");
    assert!(tmux.sends().is_empty());
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(None));
}

// Evidence inside a window delivers the waiting input; Cancel ends the wait even when no
// SessionStart follows, before submission can recheck the token.
#[cfg(unix)]
#[test]
fn evidence_that_lands_inside_a_window_delivers_the_waiting_input() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    for (cancels, evidence_arrives) in [(false, true), (true, true), (true, false)] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let r = Rig::new();
        r.assistant("old answer");
        r.terminal();
        daemon_restart(&r.session);
        let tmux = ScriptedTmux::new(&view("", false));
        tmux.set_dead(false);
        let budget = Duration::from_millis(1200);
        let token = std::sync::Arc::new(crate::services::provider::CancelToken::new());
        let (session, path, ctx, stop) = (
            r.session.clone(),
            r.path.clone(),
            r.ctx.clone(),
            token.clone(),
        );
        let moved = after_first_look(&r.session, move || {
            let native = &ctx.expected_native_session_id;
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(file, "{}", json!({"type":"ai-title","sessionId":native})).unwrap();
            // Past the budget, half way into its first window.
            std::thread::sleep(budget * 3 / 2);
            if cancels {
                stop.cancelled
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                std::thread::sleep(budget / 4);
            }
            if !evidence_arrives {
                return;
            }
            let start = json!({"session_id":native,"transcript_path":path,"source":"startup"});
            let at = Some(Utc::now());
            note_hook(
                "claude",
                &HookEventKind::SessionStart,
                &session,
                &start,
                Some(&ctx),
                at,
                false,
            );
        });
        super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|slot| slot.set(Some(budget)));
        let send = super::super::input::send_warm_followup_owned;
        let sent = send(&r.session, "one original", Some(token.as_ref()));
        super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|slot| slot.set(None));
        crate::test_support::wait::join_within(moved, crate::test_support::wait::WAIT_CAP);
        match cancels {
            true => {
                assert!(sent.is_err(), "the Cancel ends the wait: {sent:?}");
                if !evidence_arrives {
                    assert_eq!(
                        sent,
                        Err(super::super::guarded_outcome::SubmissionError::Legacy(
                            super::super::input::PROMPT_READY_CANCELLED_ERROR.into()
                        )),
                        "Cancel without later evidence must end as cancellation"
                    );
                }
                assert!(tmux.sends().is_empty(), "no key after the Cancel");
            }
            false => {
                assert_eq!(sent, Ok(()));
                assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
            }
        }
    }
}

#[cfg(test)]
/// The end of a turn as Claude writes it: the answer, each Stop hook output, the summary, the
/// duration. `stops` are `(command, stdout)` pairs sharing the summary's tool use id.
fn ended_turn(r: &Rig, answered: DateTime<Utc>, stops: &[(String, &str)], summary: Value) {
    ended_turn_as(r, answered, stops, summary, &|_, id| json!(id));
}
#[cfg(test)]
/// `link` maps each Stop output's index and the summary's tool use id to the output's id; null drops it.
fn ended_turn_as(
    r: &Rig,
    answered: DateTime<Utc>,
    stops: &[(String, &str)],
    summary: Value,
    link: &dyn Fn(usize, &str) -> Value,
) {
    let id = uuid::Uuid::new_v4().to_string();
    r.append(json!({"type":"assistant","timestamp":answered,
        "message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}));
    for (i, (command, stdout)) in stops.iter().enumerate() {
        let mut output = json!({"type":"hook_success","hookName":"Stop","hookEvent":"Stop",
            "command":command,"stdout":stdout,"stderr":"","exitCode":0});
        let linked = link(i, &id);
        if !linked.is_null() {
            output["toolUseID"] = linked;
        }
        r.append(json!({"type":"attachment","timestamp":Utc::now(),"attachment":output}));
    }
    let mut summary = summary;
    summary["type"] = json!("system");
    summary["subtype"] = json!("stop_hook_summary");
    summary["toolUseID"] = json!(id);
    summary["timestamp"] = json!(Utc::now());
    r.append(summary);
}
#[cfg(test)]
fn relay(r: &Rig) -> String {
    let native = r.ctx.expected_native_session_id.as_deref().unwrap();
    format!(
        "/bin/agentdesk claude-hook-relay --endpoint http://127.0.0.1:8791 --provider claude --event Stop --session-id {native}"
    )
}
#[cfg(test)]
fn quiet_summary() -> Value {
    json!({"hookCount":3,"hookErrors":[],"hookAdditionalContext":[],"preventedContinuation":false,"stopReason":"","hasOutput":true})
}
#[cfg(test)]
const QUIET: &str = "{\"suppressOutput\":true}\n";

// After a restart only this run's turn closed by the relay's quiet Stop its summary names stands in
// for the forgotten Stop; continuations, other or unlinked outputs and earlier runs keep the floor.
#[test]
fn a_restart_trusts_only_this_runs_turn_closed_by_a_quiet_relay_stop() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let now = Utc::now;
    let restarted = |shape: &dyn Fn(&Rig)| {
        let r = Rig::new();
        shape(&r);
        daemon_restart(&r.session);
        r
    };
    let closed = restarted(&|r| {
        ended_turn(r, now(), &[(relay(r), QUIET)], quiet_summary());
        r.terminal();
        r.append(json!({"type":"last-prompt"}));
    });
    let proof = observe(&closed.session, None).expect("this run's closed turn after a restart");
    assert!(!proof.resumed, "a turn of this run, not a resumed start");
    let flush = "{\"hookSpecificOutput\":{\"hookEventName\":\"Stop\",\"additionalContext\":\"x\"}}";
    let block = "{\"decision\":\"block\",\"reason\":\"x\"}";
    let rejected: [(&str, &dyn Fn(&Rig)); 12] = [
        ("a quiet relay Stop the summary does not name", &|r| {
            let other = &|_, _: &str| json!("another-tool-use");
            ended_turn_as(r, now(), &[(relay(r), QUIET)], quiet_summary(), other);
            r.terminal();
        }),
        ("a quiet relay Stop with no tool use id", &|r| {
            let unlinked = &|_, _: &str| Value::Null;
            ended_turn_as(r, now(), &[(relay(r), QUIET)], quiet_summary(), unlinked);
            r.terminal();
        }),
        ("another quiet relay Stop under a different id", &|r| {
            let second = &|i, id: &str| json!(if i == 0 { id } else { "another-tool-use" });
            let stops = [(relay(r), QUIET), (relay(r), QUIET)];
            ended_turn_as(r, now(), &stops, quiet_summary(), second);
            r.terminal();
        }),
        ("memento flush continues the turn", &|r| {
            ended_turn(r, now(), &[(relay(r), flush)], quiet_summary());
            r.terminal();
        }),
        ("an output guard block continues the turn", &|r| {
            ended_turn(r, now(), &[(relay(r), block)], quiet_summary());
            r.terminal();
        }),
        ("another Stop hook's output", &|r| {
            ended_turn(
                r,
                now(),
                &[(relay(r), QUIET), ("node gate.mjs".into(), block)],
                quiet_summary(),
            );
            r.terminal();
        }),
        ("no relay Stop output", &|r| {
            ended_turn(r, now(), &[], quiet_summary());
            r.terminal();
        }),
        ("the relay Stop of another session", &|r| {
            let other = relay(r).replace(
                r.ctx.expected_native_session_id.as_deref().unwrap(),
                "other",
            );
            ended_turn(r, now(), &[(other, QUIET)], quiet_summary());
            r.terminal();
        }),
        ("added context in the summary", &|r| {
            let mut summary = quiet_summary();
            summary["hookAdditionalContext"] = json!(["x"]);
            ended_turn(r, now(), &[(relay(r), QUIET)], summary);
            r.terminal();
        }),
        ("hook errors in the summary", &|r| {
            let mut summary = quiet_summary();
            summary["hookErrors"] = json!(["x"]);
            ended_turn(r, now(), &[(relay(r), QUIET)], summary);
            r.terminal();
        }),
        ("a scheduled task fires before the duration", &|r| {
            ended_turn(r, now(), &[(relay(r), QUIET)], quiet_summary());
            r.append(json!({"type":"system","subtype":"scheduled_task_fire"}));
            r.terminal();
        }),
        ("the turn of an earlier run on the same transcript", &|r| {
            let earlier = r.ctx.created_at - chrono::Duration::minutes(5);
            ended_turn(r, earlier, &[(relay(r), QUIET)], quiet_summary());
            r.terminal();
        }),
    ];
    for (why, shape) in rejected {
        assert!(!restarted(shape).ready(), "{why}");
    }
}

// The production shape of an idle session whose turn ended before the restart takes the restarted
// daemon's first input with one paste and Enter.
#[cfg(unix)]
#[test]
fn an_idle_session_closed_before_a_restart_takes_its_first_input_once() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    ended_turn(&r, Utc::now(), &[(relay(&r), QUIET)], quiet_summary());
    r.terminal();
    daemon_restart(&r.session);
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(Some(Duration::ZERO)));
    assert_eq!(r.send(), Ok(()));
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|budget| budget.set(None));
}

#[cfg(test)]
/// A Claude relaunched with `--resume` over `history`: its accepted SessionStart, then the resume's
/// own metadata.
fn resumed_over(history: &dyn Fn(&Rig)) -> Rig {
    let r = Rig::new();
    history(&r);
    r.append(json!({"type":"last-prompt"}));
    r.hook("resume");
    r.append(json!({"type":"tools-used"}));
    r
}
#[cfg(test)]
fn old_history(r: &Rig, rows: &[Value]) {
    let old = Utc::now() - chrono::Duration::hours(1);
    for row in rows {
        let mut row = row.clone();
        row["timestamp"] = json!(old);
        r.append(row);
    }
}
#[cfg(test)]
fn finished(r: &Rig) {
    old_history(
        r,
        &[
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"earlier answer"}]}}),
            json!({"type":"system","subtype":"turn_duration"}),
        ],
    );
}
#[cfg(test)]
fn cut_short(r: &Rig) {
    old_history(
        r,
        &[
            json!({"type":"user","message":{"role":"user","content":"earlier prompt"}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"Read","input":{}}]}}),
        ],
    );
}
#[cfg(test)]
fn permission_marked(r: &Rig) {
    cut_short(r);
    r.append(json!({"type":"permission-mode","permissionMode":"bypassPermissions"}));
}
#[cfg(test)]
fn typed(r: &Rig) {
    r.append(json!({"type":"user","timestamp":Utc::now(),"message":{"role":"user","content":"typed in the pane"}}));
}
#[cfg(test)]
fn marked(r: &Rig) {
    r.append(json!({"type":"permission-mode","permissionMode":"default"}));
}

// A resumed session restarted under, before or after a closed turn of its own, takes the first input
// once on tmux and Herdr: its start record serves only while quiet, so that turn still proves itself.
#[cfg(unix)]
#[test]
fn a_resumed_session_takes_its_first_input_once_after_a_restart() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    use crate::services::claude::herdr_turn::composer;
    use crate::services::claude_tui::host_input::InputRun;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pane = "✻ Baked for 2s\n\n────────────────────────────────────────\n❯ \n────────────────────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
    let closed_turn: &dyn Fn(&Rig) = &|r| {
        typed(r);
        ended_turn(r, Utc::now(), &[(relay(r), QUIET)], quiet_summary());
        r.terminal();
    };
    let cases: [(&str, &dyn Fn(&Rig), &dyn Fn(&Rig)); 4] = [
        ("an old finished turn", &finished, &|_| ()),
        ("an old turn cut short", &cut_short, &|_| ()),
        ("an old permission marker", &permission_marked, &|_| ()),
        (
            "this run's closed turn after the start",
            &finished,
            closed_turn,
        ),
    ];
    for (why, history, after) in cases {
        for herdr in [false, true] {
            let r = resumed_over(history);
            after(&r);
            daemon_restart(&r.session);
            if herdr {
                composer::READY_WAIT_FOR_TESTS.with(|b| b.set(Some(Duration::from_millis(300))));
                let sent = std::cell::Cell::new(0);
                let run = composer::when_idle(
                    &r.session,
                    &r.path,
                    || Some(pane.into()),
                    None,
                    || {
                        sent.set(sent.get() + 1);
                        InputRun::Applied
                    },
                );
                composer::READY_WAIT_FOR_TESTS.with(|b| b.set(None));
                assert_eq!((run, sent.get()), (InputRun::Applied, 1), "herdr: {why}");
            } else {
                let tmux = ScriptedTmux::new(&view("", false));
                tmux.set_dead(false);
                super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS
                    .with(|b| b.set(Some(Duration::ZERO)));
                let sent = r.send();
                super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|b| b.set(None));
                assert_eq!(sent, Ok(()), "tmux: {why}");
                assert_eq!(tmux.sends(), ["load", "paste", "Enter"], "tmux: {why}");
            }
        }
    }
}

// The recorded start admits nothing once this run's prompt or marker follows it, before the restart
// or after the restore, nor for another execution, launch or transcript file.
#[test]
fn a_recorded_resume_start_proves_nothing_after_its_run_moved_or_for_another_execution() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (why, moved) in [
        ("a prompt", typed as fn(&Rig)),
        ("a permission marker", marked),
    ] {
        let r = resumed_over(&finished);
        moved(&r);
        daemon_restart(&r.session);
        assert!(!r.ready(), "{why} before the restart");
        let r = resumed_over(&finished);
        daemon_restart(&r.session);
        assert!(r.ready(), "the recorded start alone");
        moved(&r);
        assert!(!r.ready(), "{why} after the restore");
    }
    let relaunched = |r: &mut Rig| {
        r.ctx.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
        r.ctx.created_at = Utc::now();
        crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(
            r.ctx.clone(),
        )
        .unwrap();
        let marker = crate::services::tmux_common::session_temp_path(&r.session, "spawn_nonce");
        fs::write(marker, &r.ctx.execution_nonce).unwrap();
    };
    let earlier_launch = |r: &mut Rig| {
        let path = resume_record::record_path(&r.ctx.execution_nonce).unwrap();
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["launched"] = json!(r.ctx.created_at - chrono::Duration::minutes(5));
        fs::write(path, record.to_string()).unwrap();
    };
    let replaced_file = |r: &mut Rig| {
        let copy = r.path.with_extension("copy");
        fs::copy(&r.path, &copy).unwrap();
        fs::rename(copy, &r.path).unwrap();
    };
    let mut others: Vec<(&str, &dyn Fn(&mut Rig))> = vec![
        ("a later execution on the same session", &relaunched),
        ("a record of another launch", &earlier_launch),
    ];
    if cfg!(unix) {
        others.push(("a transcript replaced at the same path", &replaced_file));
    }
    for (why, other) in others {
        let mut r = resumed_over(&finished);
        other(&mut r);
        daemon_restart(&r.session);
        assert!(!r.ready(), "{why}");
    }
}

// Recording a start never refuses its hook: a record never published leaves a restart its floor,
// while one published whose directory sync failed is whole and restores the start.
#[test]
fn an_unrecorded_resume_start_keeps_the_restart_floor_without_refusing_its_hook() {
    use crate::domain::atomic_write::{Stage, tests::FaultGuard};
    let _root = crate::config::TestRuntimeRootGuard::new();
    for stage in [Stage::Write, Stage::FileSync, Stage::Rename] {
        let r = Rig::new();
        finished(&r);
        let path = resume_record::record_path(&r.ctx.execution_nonce).unwrap();
        let fault = FaultGuard::new(&path, stage, 28);
        r.hook("resume");
        drop(fault);
        assert!(r.ready(), "{stage:?}: the hook still starts this run");
        assert!(!path.exists(), "{stage:?}");
        daemon_restart(&r.session);
        assert!(!r.ready(), "{stage:?}: nothing was recorded");
    }
    let r = resumed_over(&finished);
    let path = resume_record::record_path(&r.ctx.execution_nonce).unwrap();
    fs::remove_file(&path).unwrap();
    let source = Source::current(&r.session, None).unwrap();
    let stamp = Stamp::read(&r.path).unwrap();
    let record = resume_record::Record::accepted(&r.ctx, &source, &stamp, Utc::now());
    let failed = |_: &Path| Err(std::io::Error::from_raw_os_error(5));
    assert_eq!(
        resume_record::write(&record, failed),
        resume_record::Written::Published
    );
    daemon_restart(&r.session);
    assert!(r.ready(), "a published record is whole");
}

#[test]
fn duplicate_stop_invalidates_proof_without_stranding_an_unsent_reservation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("done");
    r.terminal();
    let reservation = reserve(observe(&r.session, None).unwrap()).unwrap();
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.session,
        &json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path,"last_assistant_message":"done"}),
        Some(&r.ctx),
        Some(Utc::now()),
        false,
    );
    assert!(!reservation.current());
    reservation.not_sent();
    assert!(r.ready());
}

#[test]
fn large_assistant_row_does_not_hide_the_reserved_turn_activity() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("first");
    r.terminal();
    reserve(observe(&r.session, None).unwrap()).unwrap().sent();
    r.append(json!({"type":"user","message":{"content":"one original"}}));
    r.assistant(&"x".repeat(512 * 1024));
    r.terminal();
    assert!(
        r.ready(),
        "a completed turn stays live when its assistant row exceeds the tail window"
    );
}

#[test]
fn clear_signal_fences_old_binding_and_old_start_until_new_native_binding_arrives() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("old completion");
    r.terminal();
    assert!(r.ready());
    let old = Utc::now();
    let native = uuid::Uuid::new_v4().to_string();
    let path = r.path.with_file_name(format!("{native}.jsonl"));
    let clear = json!({"source":"clear","session_id":native,"transcript_path":path});
    note_hook(
        "claude",
        &HookEventKind::SessionStart,
        &r.session,
        &clear,
        Some(&r.ctx),
        Some(Utc::now()),
        false,
    );
    assert!(!r.ready());
    assert!(observe(&r.session, Some(&path)).is_none());
    note_hook(
        "claude",
        &HookEventKind::SessionStart,
        &r.session,
        &json!({"source":"startup","session_id":r.ctx.expected_native_session_id,"transcript_path":r.path}),
        Some(&r.ctx),
        Some(old),
        false,
    );
    assert!(!r.ready(), "an older Start must not restore the old source");
    tui_prompt_dedupe::register_tmux_runtime_binding(
        &r.session,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(native),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    assert!(observe(&r.session, Some(&path)).is_some());
}

#[test]
fn early_session_start_is_buffered_without_authorizing_the_unadopted_incarnation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    {
        let mut state = ledger();
        state
            .entries
            .retain(|source, _| source.session != r.session);
        state.starts.retain(|(session, _), _| session != &r.session);
    }
    let marker = crate::services::tmux_common::session_temp_path(&r.session, "spawn_nonce");
    fs::remove_file(&marker).unwrap();
    r.hook("startup");
    assert!(!r.ready(), "a buffered Start is not adoption");
    fs::write(marker, &r.ctx.execution_nonce).unwrap();
    assert!(
        r.ready(),
        "adoption must consume the early Start without another hook"
    );
}

#[cfg(unix)]
#[test]
fn idle_mcp_chrome_is_not_focus_but_busy_and_real_dialog_keep_their_veto() {
    use super::super::input::submission::tests::view;
    let chrome = format!("⚠ 1 MCP server(s) need authentication\n{}", view("", false));
    assert!(!idle::focus_modal(&chrome));
    assert!(super::super::busy_inject::modal(&chrome));
    for dialog in [
        "Allow this tool?\nAllow  Deny\nEnter to confirm",
        "Choose session\n❯ old session\nEsc to cancel",
    ] {
        let capture = format!("{dialog}\n{}", view("", false));
        assert!(idle::focus_modal(&capture));
        assert!(super::super::busy_inject::modal(&capture));
    }
}

#[test]
fn early_continuation_is_fenced_after_adoption_and_old_epoch_cannot_consume_start() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    let mut old = r.ctx.clone();
    old.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(old.clone())
        .unwrap();
    let payload = json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path});
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.session,
        &payload,
        Some(&old),
        Some(Utc::now()),
        true,
    );
    assert!(
        r.ready(),
        "an old epoch's deny-only fence cannot consume the current Start"
    );
    r.assistant("rewrite needed");
    let marker = crate::services::tmux_common::session_temp_path(&r.session, "spawn_nonce");
    fs::remove_file(&marker).unwrap();
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.session,
        &payload,
        Some(&r.ctx),
        Some(Utc::now()),
        true,
    );
    r.terminal();
    fs::write(marker, &r.ctx.execution_nonce).unwrap();
    assert!(
        !r.ready(),
        "adoption must not lose an early root continuation"
    );
    r.assistant("continued answer");
    r.terminal();
    assert!(r.ready());
}

#[test]
fn completing_a_pre_stop_partial_record_is_not_new_continuation_activity() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    let record = format!(
        "{}\n",
        json!({"type":"assistant","sessionId":r.ctx.expected_native_session_id,
        "timestamp":Utc::now(),"message":{"content":"old partial response"}})
    );
    let cut = record.len() - 4;
    fs::write(&r.path, &record[..cut]).unwrap();
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.session,
        &json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path}),
        Some(&r.ctx),
        Some(Utc::now()),
        true,
    );
    OpenOptions::new()
        .append(true)
        .open(&r.path)
        .unwrap()
        .write_all(&record.as_bytes()[cut..])
        .unwrap();
    r.terminal();
    assert!(
        !r.ready(),
        "completing the old record cannot discharge AwaitResume"
    );
    r.assistant("actual resumed activity");
    r.terminal();
    assert!(r.ready());
}

#[cfg(unix)]
#[test]
fn permission_mode_is_a_barrier_until_later_completion_not_a_permanent_veto() {
    use super::super::input::submission::tests::{ScriptedTmux, view};
    let _root = crate::config::TestRuntimeRootGuard::new();
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|b| b.set(Some(Duration::ZERO)));
    let r = Rig::new();
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    r.append(json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Read","input":{}}]}}));
    r.append(json!({"type":"permission-mode","mode":"bypassPermissions"}));
    r.append(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool-1","content":"done"}]}}));
    r.assistant("actual completion");
    r.terminal();
    assert_eq!(
        r.send(),
        Ok(()),
        "a past permission marker must not hide a later terminal"
    );
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    r.append(json!({"type":"permission-mode","mode":"default"}));
    assert!(r.send().is_err());
    r.assistant("still Running after marker");
    assert!(r.send().is_err());
    assert_eq!(
        tmux.sends(),
        ["load", "paste", "Enter"],
        "no later input while marker-last or Running"
    );
    super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|b| b.set(None));
}

#[cfg(test)]
#[cfg(unix)]
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

#[cfg(unix)]
#[test]
fn late_startup_picker_enters_once_before_start_and_then_submits_one_original() {
    use super::super::input::{
        self, PromptReadinessKind,
        submission::tests::{ScriptedTmux, view},
    };
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    {
        let mut state = ledger();
        state
            .entries
            .retain(|source, _| source.session != r.session);
        state.starts.retain(|(session, _), _| session != &r.session);
    }
    let tmux = ScriptedTmux::new("Claude is booting…");
    tmux.set_dead(false);
    fs::write(
        tmux.directory().join("next_screen"),
        "Resume from summary\n❯ 1. Resume from summary\nEnter to confirm",
    )
    .unwrap();
    let socket = tmux.directory().join("dialog.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let script = format!(
        "if [ \"$1\" = Enter ] && [ ! -f {done} ]; then\n touch {done}\n python3 -c \"import socket; s=socket.socket(socket.AF_UNIX); s.settimeout(5); s.connect({socket}); s.sendall(b'D'); assert s.recv(1)==b'1'\"\nfi\n",
        done = shell_quote(&tmux.directory().join("dialog_done")),
        socket = shell_quote(&socket)
    );
    fs::write(tmux.directory().join("on_key"), script).unwrap();
    let screen = tmux.directory().join("screen");
    let sends = tmux.directory().join("sends");
    let session = r.session.clone();
    let path = r.path.clone();
    let ctx = r.ctx.clone();
    let controller = std::thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut tag = [0];
        peer.read_exact(&mut tag).unwrap();
        if tag == [b'C'] {
            return false;
        }
        assert_eq!(
            fs::read_to_string(&sends).unwrap(),
            "Enter\n",
            "dialog key precedes every payload"
        );
        assert!(
            observe(&session, Some(&path)).is_none(),
            "no Start evidence yet"
        );
        fs::write(screen, view("", false)).unwrap();
        peer.write_all(b"1").unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(
            fs::read_to_string(&sends).unwrap(),
            "Enter\n",
            "empty screen alone must not admit payload before Start"
        );
        note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &session,
            &json!({"session_id":ctx.expected_native_session_id,"transcript_path":path,"source":"startup"}),
            Some(&ctx),
            Some(Utc::now()),
            false,
        );
        true
    });
    let token = std::sync::Arc::new(crate::services::provider::CancelToken::new());
    let (done, wait) = std::sync::mpsc::channel();
    let timeout = token.clone();
    let timer = std::thread::spawn(move || {
        if wait.recv_timeout(Duration::from_secs(5)).is_err() {
            timeout
                .cancelled
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let result = input::send_prompt_with_readiness(
        &r.session,
        "one original",
        PromptReadinessKind::FreshTurn,
        Some(&token),
    );
    let _ = done.send(());
    if result.is_err() {
        if let Ok(mut peer) = UnixStream::connect(&socket) {
            let _ = peer.write_all(b"C");
        }
    }
    crate::test_support::wait::join_within(timer, Duration::from_secs(6));
    let handled = crate::test_support::wait::join_within(controller, Duration::from_secs(6));
    assert_eq!(result, Ok(()));
    assert!(handled);
    assert_eq!(tmux.sends(), ["Enter", "load", "paste", "Enter"]);
}

#[cfg(unix)]
#[test]
fn startup_workspace_caller_uses_home_only_plan_before_every_dialog_key() {
    use super::super::input::{
        self, PromptReadinessKind,
        submission::tests::{ScriptedTmux, view},
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let home = dirs::home_dir().unwrap().join("startup-fixture");
    for (workspace, accepted) in [
        ("/".to_owned(), false),
        ("/outside-home".to_owned(), false),
        (String::new(), false),
        (home.display().to_string(), true),
    ] {
        let r = Rig::new();
        let dialog = if workspace.is_empty() {
            "Quick safety check\nEnter to confirm".into()
        } else {
            format!("Accessing workspace:\n{workspace}\nQuick safety check\nEnter to confirm")
        };
        let tmux = ScriptedTmux::new(&dialog);
        tmux.set_dead(false);
        let empty = tmux.directory().join("empty");
        fs::write(&empty, view("", false)).unwrap();
        fs::write(
            tmux.directory().join("on_key"),
            format!(
                "if [ \"$1\" = Enter ]; then cp {} {}; fi\n",
                shell_quote(&empty),
                shell_quote(&tmux.directory().join("screen"))
            ),
        )
        .unwrap();
        let result = input::send_prompt_with_readiness(
            &r.session,
            "one original",
            PromptReadinessKind::FreshTurn,
            None,
        );
        if accepted {
            assert_eq!(result, Ok(()));
            assert_eq!(tmux.sends(), ["Enter", "load", "paste", "Enter"]);
        } else {
            assert!(
                result.is_err(),
                "unsafe workspace {workspace:?} must be refused"
            );
            assert!(
                tmux.sends().is_empty(),
                "unsafe workspace must get zero keys"
            );
        }
    }
}

#[cfg(unix)]
#[path = "compact_tests.rs"]
pub mod compact_tests;

#[test]
fn a_closed_managed_attempt_refuses_before_waiting_for_native_readiness() {
    use crate::services::claude_tui::submission_fence::{self, SubmissionFence};
    use std::sync::Arc;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fence = Arc::new(submission_fence::test_support::RefusingFence::default());
    let refused = fence.before_first_payload().unwrap_err().to_string();
    let result = submission_fence::with_scope(Some(fence.clone()), || {
        wait::prepare(
            "closed-without-source",
            None,
            None,
            Duration::ZERO,
            super::super::input::PromptReadinessKind::ProvenWarmFollowup,
        )
    });
    let stopped = result.err().map(|stop| stop.error);
    assert_eq!(stopped.as_deref(), Some(refused.as_str()));
    let cancel = crate::services::provider::CancelToken::new();
    cancel
        .cancelled
        .store(true, std::sync::atomic::Ordering::Release);
    let result = submission_fence::with_scope(Some(fence), || {
        wait::prepare(
            "closed-without-source",
            None,
            Some(&cancel),
            Duration::ZERO,
            super::super::input::PromptReadinessKind::ProvenWarmFollowup,
        )
    });
    assert_eq!(
        result.err().map(|stop| stop.error).as_deref(),
        Some(super::super::input::PROMPT_READY_CANCELLED_ERROR)
    );
}

#[cfg(unix)]
#[test]
fn managed_stash_holds_when_the_final_composer_capture_is_unreadable() {
    use super::super::submission_fence::{
        self, IdleStashContext, PreSubmitPersistenceRefused, SubmissionFence,
    };
    use std::os::unix::fs::PermissionsExt;
    struct Managed;
    impl SubmissionFence for Managed {
        fn before_first_payload(&self) -> Result<(), PreSubmitPersistenceRefused> {
            Ok(())
        }
        fn refusal(&self) -> Option<PreSubmitPersistenceRefused> {
            None
        }
        fn idle_stash_context(&self) -> Option<IdleStashContext> {
            Some(IdleStashContext {
                channel: 1,
                target: "unreadable-composer".into(),
                available: true,
            })
        }
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let identity =
        crate::services::session_identity_metadata::runtime_identity("unreadable-composer")
            .unwrap()
            .environment_assignment()
            .unwrap();
    fs::write(dir.path().join("identity"), identity).unwrap();
    let program = dir.path().join("tmux");
    fs::write(&program, "#!/bin/sh\nd=$(dirname \"$0\")\ncase \"$*\" in *show-environment*) cat \"$d/identity\" ;; *pane_dead*) printf '0\\n' ;; *capture-pane*) [ -f \"$d/capture\" ] && cat \"$d/capture\" ;; *) exit 1 ;; esac\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let pane =
        super::super::busy_inject::Pane::with_program("unreadable-composer", program).unwrap();
    let unread = Err(super::super::busy_inject::Veto::ScreenUnread);
    assert_eq!(idle::before_paste(&pane, true), Ok(false));
    assert_eq!(idle::before_paste(&pane, false), Ok(false));
    fs::write(dir.path().join("capture"), "not a composer").unwrap();
    assert_eq!(idle::before_paste(&pane, true), Ok(false));
    fs::write(
        dir.path().join("capture"),
        super::super::input::submission::tests::view("person draft", false),
    )
    .unwrap();
    assert_eq!(idle::before_paste(&pane, true), Ok(true));
    let held = submission_fence::with_scope(Some(std::sync::Arc::new(Managed)), || {
        idle::before_paste(&pane, false)
    });
    assert_eq!(
        held, unread,
        "a removed stash permission cannot append to the person's draft"
    );
    fs::write(
        dir.path().join("capture"),
        super::super::input::submission::tests::view("", false),
    )
    .unwrap();
    assert_eq!(idle::before_paste(&pane, true), Ok(false));
}

#[path = "restored_reply_tests.rs"]
mod restored_reply_tests;

#[cfg(all(test, unix))]
#[test]
fn a_ready_session_past_its_deadline_is_delivered_after_one_look() {
    use crate::services::claude_tui::{
        input::{PreparationHold, PromptReadinessKind},
        owner_input::{capture_owner_scope, force_pre_key_hold_for_test},
    };
    use std::sync::Arc;
    use std::time::Instant;

    let _root = crate::config::TestRuntimeRootGuard::new();
    for (channel, enabled, ready) in [
        (8_459_801, true, true),
        (8_459_802, true, false),
        (8_459_803, false, true),
    ] {
        let _switch = enabled.then(|| force_pre_key_hold_for_test(channel));
        let rig = if ready {
            Rig::for_channel(Some(channel))
        } else {
            Rig::launched(Some(channel), Utc::now())
        };
        assert_eq!(rig.ready(), ready);
        let (result, _) = capture_owner_scope(
            "claude".into(),
            json!({"host":"herdr"}),
            channel,
            (
                Arc::new(|_| panic!("readiness must not commit a key")),
                Arc::new(|| panic!("readiness must not approve a key")),
                Some(Instant::now() - Duration::from_secs(1)),
            ),
            Arc::new(|_, _| panic!("readiness must not pin a writer")),
            Arc::new(|_| Ok(())),
            || {
                wait::prepare(
                    &rig.session,
                    Some(&rig.path),
                    None,
                    Duration::ZERO,
                    PromptReadinessKind::ProvenWarmFollowup,
                )
            },
        );
        if enabled && ready {
            assert!(
                result.is_ok(),
                "the first warm observation proves readiness"
            );
        } else {
            assert_eq!(
                result.err().map(|stopped| stopped.error).as_deref(),
                Some(PreparationHold::OWNER_READINESS_DEADLINE)
            );
        }
    }
}
