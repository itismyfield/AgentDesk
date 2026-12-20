#[cfg(all(test, unix))]
use super::test_support::forget_session;
pub use super::test_support::{after_first_look, daemon_restart};
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
#[cfg(test)]
use crate::services::session_host;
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
        let marker = crate::services::session_host::session_temp_path(&session, "spawn_nonce");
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

#[cfg(all(test, unix))]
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
fn idle_followup_without_current_terminal_is_delivered_once_9284() {
    use super::super::input::FOLLOWUP_TIMEOUT_FOR_TESTS;
    use super::super::input::submission::tests::{ScriptedTmux, view};
    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("previous answer");
    r.terminal();
    r.append(json!({"type":"system","subtype":"init","timestamp":Utc::now()}));
    assert_eq!(observe_claude_jsonl_turn_state(&r.path), TuiTurnState::Idle);
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    let previous = FOLLOWUP_TIMEOUT_FOR_TESTS.replace(Some(Duration::ZERO));
    let result = r.send();
    FOLLOWUP_TIMEOUT_FOR_TESTS.set(previous);
    assert_eq!(result, Ok(()), "idle follow-up held before payload");
    assert_eq!(tmux.body(), "one original");
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
}

#[cfg(unix)]
#[test]
fn a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn() {
    use super::super::guarded_outcome::SubmissionError;
    use super::super::host_input::{InputRefusal, InputRun, SpyGuard, SpyState};
    use super::super::input::PromptReadinessKind;
    use super::super::input::submission::tests::{ScriptedTmux, view};
    use crate::services::claude::herdr_turn::composer;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = std::rc::Rc::new(Rig::new());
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
    let mut seen = watched(&r.session, None);
    for window in 0..3 {
        r.append(json!({"type":"ai-title"}));
        assert_eq!(seen.expired(), Expiry::Requiet, "window {window}");
    }
    r.append(json!({"type":"ai-title"}));
    assert_eq!(
        seen.expired(),
        Expiry::Unproven(Unproven::Refused),
        "the windows end"
    );
    let narrow_pane = format!(
        "✻ Thinking… (3s · esc to inter\nrupt)\n{border}\n❯\u{a0}\n{border}\n",
        border = "─".repeat(29),
    );
    let mut source = Some(r.clone());
    let spy = SpyGuard::install(SpyState {
        captures: vec![Some(narrow_pane.clone()); 3].into(),
        on_alive: Some(Box::new(move |_| {
            if let Some(source) = source.take() {
                source.append(json!({"type":"ai-title"}));
            }
        })),
        ..SpyState::default()
    });
    let Err(stopped) = wait::prepare(
        &r.session,
        None,
        None,
        Duration::ZERO,
        PromptReadinessKind::LocalControl,
    ) else {
        panic!("the wait cannot prove readiness after metadata alone");
    };
    assert_eq!(
        stopped.unproven,
        Some(Unproven::Refused),
        "a wrapped stale footer cannot extend an expired quiet window"
    );
    assert_eq!(spy.calls(), ["capture", "alive", "capture", "alive"]);
    drop(spy);
    let wrapped = || Some(narrow_pane.clone());
    let mut herdr = watched(&r.session, None).settling_lost_source();
    r.append(json!({"type":"ai-title"}));
    assert_eq!(herdr.expired(), Expiry::Requiet);
    assert_eq!(herdr.expired(), Expiry::Unproven(Unproven::Refused));
    let keys = std::cell::Cell::new(0);
    composer::READY_WAIT_FOR_TESTS.with(|budget| budget.set(Some(Duration::ZERO)));
    let run = composer::when_idle(&r.session, &r.path, wrapped, None, || {
        keys.set(keys.get() + 1);
        InputRun::Applied
    });
    composer::READY_WAIT_FOR_TESTS.with(|budget| budget.set(None));
    assert_eq!(
        run,
        InputRun::Refused(InputRefusal::Unproven(Unproven::Retained))
    );
    assert!(keys.get() <= 1, "the settlement writes at most one key");
    let mut seen = watched(&r.session, None);
    r.append(json!({"type":"ai-title"}));
    assert_eq!(seen.expired(), Expiry::Requiet);
    r.assistant("still Running");
    assert_eq!(unproven(), None, "a running turn ends by itself");
    r.terminal();
    let mut relaunch = r.ctx.clone();
    relaunch.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    let marker = session_host::session_temp_path(&r.session, "spawn_nonce");
    fs::write(&marker, &relaunch.execution_nonce).unwrap();
    tui_prompt_dedupe::binding_context::PreparedIncarnation::create(relaunch).unwrap();
    assert_eq!(
        seen.expired(),
        Expiry::Waits(WaitCause::SourceMoved),
        "a relaunched source waits"
    );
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
        for (herdr, capture) in [(false, None), (true, Some(pane)), (true, None)] {
            let r = resumed_over(history);
            after(&r);
            daemon_restart(&r.session);
            if herdr {
                composer::READY_WAIT_FOR_TESTS.with(|b| b.set(Some(Duration::from_millis(300))));
                let sent = std::cell::Cell::new(0);
                let run = composer::when_idle(
                    &r.session,
                    &r.path,
                    || capture.map(str::to_owned),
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

#[cfg(unix)]
#[test]
fn standalone_permission_metadata_preserves_only_a_proven_turn_end() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let duration = json!({"type":"system","subtype":"turn_duration","durationMs":2000});
    let tool = json!({"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use",
        "content":[{"type":"tool_use","id":"pending-read","name":"Read","input":{}}]}});
    let marker = Some("permission-mode/-");
    let unmeasured = json!({"type":"system","subtype":"turn_duration"});
    let mut unidentified = duration.clone();
    unidentified["sessionId"] = json!(false);
    let cases = [
        ("measured close", vec![duration.clone()], None),
        (
            "unsettled tool",
            vec![duration.clone(), tool],
            Some("assistant/-"),
        ),
        (
            "unproven suffix",
            vec![duration, json!({"type":"unknown-record"})],
            marker,
        ),
        ("old result", vec![json!({"type":"result"})], marker),
        ("unmeasured close", vec![unmeasured], marker),
        ("missing identity", vec![unidentified], marker),
    ];
    for (case, records, cleared) in cases {
        let r = Rig::new();
        typed(&r);
        r.assistant("the prior turn's response");
        for record in records {
            r.append(record);
        }
        r.append(json!({"type":"permission-mode","permissionMode":"default"}));
        let tail = evidence::read(&r.path).unwrap();
        assert_eq!(tail.cleared_by.as_deref(), cleared, "{case}");
        let ready = cleared.is_none();
        assert_eq!(r.ready(), ready, "{case}");
        let proof = observe_restored(&r.session, Some(&r.path));
        assert_eq!(proof.is_some(), ready, "{case}");
        if let Some(proof) = proof {
            assert_eq!(tail.end, End::Hard);
            let reservation = reserve(proof).unwrap();
            assert!(reservation.current());
            assert!(!r.ready());
            reservation.sent();
            assert!(!r.ready());
        }
    }
    drop(root);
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

#[cfg(unix)]
#[path = "compact_tests.rs"]
pub mod compact_tests;

#[path = "restored_reply_tests.rs"]
mod restored_reply_tests;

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
fn workspace_trust_picker_selects_yes_before_enter() {
    use super::super::input::{
        self, PromptReadinessKind,
        submission::tests::{ScriptedTmux, view},
    };

    let _root = crate::config::TestRuntimeRootGuard::new();
    if let Some(workspace) = std::env::var_os("ADK_WORKSPACE_TRUST_SMOKE_DIR") {
        workspace_trust_live_smoke(Path::new(&workspace));
        return;
    }
    let home = dirs::home_dir().unwrap();
    let menu = format!(
        "\
────────────────────────────────────────────────────────────────────────────────
 Accessing workspace:

 {}/i8653-fixture

 Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source
 project, or work from your team). If not, take a moment to review what's in this folder first.

 Claude Code'll be able to read, edit, and execute files here.

 Security guide

 {{rows}}

 Enter to confirm · Esc to cancel
",
        home.display()
    );
    for (sample, rows, keys) in [
        (
            "2.1.336",
            "❯ No, exit\n   Yes, I trust this folder",
            &["Down", "Enter", "load", "paste", "Enter"][..],
        ),
        (
            "first navigation ignored",
            "❯ No, exit\n   Yes, I trust this folder",
            &["Down", "Down", "Enter", "load", "paste", "Enter"][..],
        ),
        (
            "numbered",
            "❯ 1. Yes, I trust this folder\n   2. No, exit",
            &["Enter", "load", "paste", "Enter"][..],
        ),
        (
            "scrollback resume above trust",
            "❯ 1. Yes, I trust this folder\n   2. No, exit",
            &["Enter", "load", "paste", "Enter"][..],
        ),
        (
            "selection missing",
            "  No, exit\n   Yes, I trust this folder",
            &[][..],
        ),
        (
            "selection unread after move",
            "❯ No, exit\n   Yes, I trust this folder",
            &["Down"][..],
        ),
        (
            "pane replaced after move",
            "❯ No, exit\n   Yes, I trust this folder",
            &["Down"][..],
        ),
    ] {
        let r = Rig::new();
        let screen = menu.replace("{rows}", rows);
        let screen = match sample {
            "2.1.336" => screen + &"\n".repeat(23),
            "scrollback resume above trust" => format!(
                "Resume from summary\n{}{screen}",
                "earlier output\n".repeat(30)
            ),
            _ => screen,
        };
        let tmux = ScriptedTmux::new(&screen);
        tmux.set_dead(false);
        tmux.enable_pinned_input();
        let dir = tmux.directory();
        let selected = match sample {
            "selection unread after move" => "  No, exit\n   Yes, I trust this folder",
            _ => "  No, exit\n ❯ Yes, I trust this folder",
        };
        fs::write(dir.join("selected_yes"), menu.replace("{rows}", selected)).unwrap();
        if sample == "pane replaced after move" {
            fs::write(dir.join("replace_on_move"), "").unwrap();
        }
        if sample == "first navigation ignored" {
            fs::write(dir.join("ignore_first_move"), "").unwrap();
        }
        fs::write(dir.join("composer"), view("", false)).unwrap();
        fs::write(
            dir.join("on_key"),
            format!(
                r#"cd {dir} || exit 1
case "$1" in
  Down)
    if [ -f ignore_first_move ]; then rm ignore_first_move; exit 0; fi
    cp selected_yes screen
    if [ -f replace_on_move ]; then touch replacement; fi ;;
  Enter)
    if grep -Eq '❯ ([0-9]+\. )?Yes, I trust this folder$' screen; then
      cp composer screen
    elif grep -q 'Quick safety check' screen; then
      touch dead
    fi ;;
esac
"#,
                dir = shell_quote(dir)
            ),
        )
        .unwrap();
        input::FRESH_TIMEOUT_FOR_TESTS.with(|budget| budget.set(Some(Duration::from_secs(4))));
        let result = input::send_prompt_with_readiness(
            &r.session,
            "one original",
            PromptReadinessKind::FreshTurn,
            None,
        );
        input::FRESH_TIMEOUT_FOR_TESTS.with(|budget| budget.set(None));
        assert_eq!(tmux.sends(), keys, "{sample}: {result:?}");
        assert_eq!(
            result.is_ok(),
            keys.contains(&"paste"),
            "{sample}: {result:?}"
        );
        if sample == "2.1.336" {
            assert!(
                tmux.pane_calls(&r.session)
                    .iter()
                    .filter(|call| call.as_str() == "capture-pane")
                    .count()
                    >= 2,
                "{sample}: trust recapture must target ={}:",
                r.session
            );
        }
    }
}

/// Opt-in smoke against Claude on the caller's isolated tmux server.
#[cfg(all(test, unix))]
fn workspace_trust_live_smoke(workspace: &Path) {
    use super::super::input::submission::tests::wait;
    use std::process::Command;

    let r = Rig::new();
    let identity = crate::services::session_identity_metadata::runtime_identity(&r.session)
        .unwrap()
        .environment_assignment()
        .unwrap();
    let start = Command::new("tmux")
        .args([
            "new-session",
            "-d",
            "-s",
            &r.session,
            "-x",
            "160",
            "-y",
            "40",
            "-e",
            &identity,
            "-c",
        ])
        .arg(workspace)
        .arg("claude --tools ''")
        .status()
        .unwrap();
    assert!(start.success());
    let target = format!("={}:", r.session);
    let capture = || {
        let result = Command::new("tmux")
            .args(["capture-pane", "-pt", &target])
            .output()
            .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    };
    wait("untrusted workspace menu", || {
        capture().contains("❯ No, exit")
    });
    let submitted = crate::services::claude::first_input::submit_created(
        r.path.to_str().unwrap(),
        0,
        &r.session,
        "Reply with exactly WORKSPACE_TRUST_SMOKE_OK.",
    );
    assert!(
        submitted.is_ok(),
        "{submitted:?}",
        submitted = submitted.err()
    );
    println!("first input submitted; session={}", r.session);
    // The input is echoed in the TUI, so the reply must match on its own output line.
    wait("Claude reply", || {
        capture().lines().any(|line| {
            line.trim().trim_start_matches(['●', '⏺']).trim_start() == "WORKSPACE_TRUST_SMOKE_OK"
        })
    });
    assert!(super::super::host_input::legacy_pane_alive(&r.session));
    assert!(!capture().contains("prompt was not delivered"));
    println!("reply=WORKSPACE_TRUST_SMOKE_OK undelivered_notice=0 session_alive=1");
}
