pub use super::test_support::daemon_restart;
#[cfg(all(test, unix))]
use super::test_support::forget_session;
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
#[cfg(test)]
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;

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
}

#[cfg(all(test, unix))]
#[path = "clear_tests.rs"]
pub(crate) mod clear_tests;
#[cfg(test)]
#[cfg(unix)]
#[path = "idle_compaction_safety_tests.rs"]
mod idle_compaction_safety_tests;
#[cfg(test)]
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
fn typed(r: &Rig) {
    r.append(json!({"type":"user","timestamp":Utc::now(),"message":{"role":"user","content":"typed in the pane"}}));
}

// A resumed session restarted under, before or after a closed turn of its own, takes the first input
// once on tmux and Herdr: its start record serves only while quiet, so that turn still proves itself.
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
            "bookkeeping after measured close",
            vec![duration.clone(), json!({"type":"unknown-record"})],
            None,
        ),
        (
            "api request after measured close",
            vec![duration, json!({"type":"api-request"})],
            Some("api-request/-"),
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
#[test]
fn a_failed_turn_admits_the_next_input_until_that_input_starts() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (channel, hook_first, restarted) in [
        (8_651_011, false, false),
        (8_651_012, true, false),
        (8_651_013, false, true),
    ] {
        let created = *STARTED - chrono::Duration::hours(1);
        let r = match restarted {
            true => Rig::launched(Some(channel), created),
            false => Rig::for_channel(Some(channel)),
        };
        let note = |kind: HookEventKind, at: DateTime<Utc>| {
            note_hook(
                "claude",
                &kind,
                &r.session,
                &json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path,"error":"rate_limit"}),
                Some(&r.ctx),
                Some(at),
                false,
            );
        };
        let error = || {
            r.append(
                json!({"type":"assistant","timestamp":Utc::now(),"isApiErrorMessage":true,
                "error":"rate_limit","message":{"role":"assistant","stop_reason":"stop_sequence",
                "content":[{"type":"text","text":"API Error: Rate limit reached"}]}}),
            );
        };
        let fail = |opener: u64| {
            record_failed_turn(&r, opener);
            note(HookEventKind::StopFailure, Utc::now());
        };
        note(HookEventKind::UserPromptSubmit, Utc::now());
        typed(&r);
        let opener = fs::metadata(&r.path).unwrap().len();
        if hook_first {
            fail(opener);
            assert!(!r.ready(), "the error row is not written yet");
            error();
        } else {
            error();
            assert!(!r.ready(), "Claude has not reported the end yet");
            fail(opener);
        }
        r.append(json!({"type":"last-prompt"}));
        if restarted {
            daemon_restart(&r.session);
            assert!(
                observe_restored(&r.session, Some(&r.path)).is_some(),
                "the restart kept the evidence"
            );
            continue;
        }
        assert!(r.ready(), "hook_first={hook_first}");
        let sent = Utc::now();
        if !hook_first {
            note(HookEventKind::UserPromptSubmit, sent);
            assert!(!r.ready(), "the next input was submitted");
        }
        typed(&r);
        if hook_first {
            note(HookEventKind::UserPromptSubmit, sent);
        }
        error();
        assert!(!r.ready(), "the earlier hook ends no later turn");
    }
}

#[cfg(all(test, unix))]
fn record_failed_turn(r: &Rig, opener: u64) {
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::shadow::{ShadowProvider, capture};
    use crate::services::tui_o::store::restart_end::{RestartEnd, TurnFailure, append};
    use sha2::Digest;

    install_failed_opener(crate::services::tui_o::writer::physical_end::failed_opener);
    let native = r.ctx.expected_native_session_id.as_deref().unwrap();
    let file = fs::File::open(&r.path).unwrap();
    let (prefix, _) = capture::hash_prefix_into(&file, opener, &mut ()).unwrap();
    append(
        &crate::config::runtime_root().unwrap(),
        &RestartEnd {
            end_id: format!("failed-{native}-{opener}"),
            channel: r.ctx.channel_id.unwrap(),
            provider: ShadowProvider::Claude,
            tmux_session: r.session.clone(),
            execution_nonce: r.ctx.execution_nonce.clone(),
            binding_seq: 1,
            source: source_id_for(native, &r.path).unwrap(),
            cutoff: opener,
            prefix_hash: hex::encode(prefix.finalize()),
            open_after: opener,
            native_turn_id: None,
            failure: Some(TurnFailure {
                error: Some("rate_limit".into()),
            }),
        },
    )
    .unwrap();
}

#[cfg(unix)]
#[path = "restored_reply_tests.rs"]
mod restored_reply_tests;

#[test]
fn idle_compaction_proves_readiness_without_a_later_stop_hook() {
    use crate::services::tui_turn_state::idle_compaction_tests::{end_turn, tail};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.append(end_turn());
    for record in tail() {
        r.append(record);
    }
    let proof = observe(&r.session, Some(&r.path)).expect("completed reply stays ready");
    let reservation = reserve(proof).expect("same canonical tail can be reserved");
    assert!(reservation.current());
    reservation.not_sent();
}

#[cfg(all(test, unix))]
fn append_local_compact(r: &Rig) {
    for line in
        include_str!("../../../../tests/fixtures/claude_compact/local-command-2.1.322.jsonl")
            .lines()
    {
        r.append(serde_json::from_str(line).unwrap());
    }
}

#[cfg(unix)]
#[test]
fn compact_completion_reads_past_idle_metadata_after_its_output() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("done");
    r.terminal();
    let floor = Stamp::read(&r.path).unwrap();
    append_local_compact(&r);
    for kind in ["repl-mode", "tools-used", "pr-link", "frame-link"] {
        r.append(json!({"type":kind}));
    }
    r.append(json!({"type":"system","subtype":"informational"}));
    let native = r.ctx.expected_native_session_id.as_deref().unwrap();
    assert_eq!(
        compact::completion::read(&r.path, &floor, native, false),
        Some(true)
    );
    assert_eq!(
        compact::completion::read(&r.path, &floor, native, true),
        Some(true)
    );
}

#[cfg(unix)]
#[test]
fn compact_completed_prefix_cannot_hide_a_new_native_turn_or_require_its_submit_hook() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("done");
    r.terminal();
    let floor = Stamp::read(&r.path).unwrap();
    append_local_compact(&r);
    r.append(json!({"type":"user","message":{"content":"a new busy original"}}));
    r.assistant("new turn still running");
    let native = r.ctx.expected_native_session_id.as_deref().unwrap();
    assert_eq!(
        compact::completion::read(&r.path, &floor, native, false),
        Some(true)
    );
    assert_eq!(
        compact::completion::read(&r.path, &floor, native, true),
        None
    );
    assert!(!r.ready());
    r.terminal();
    assert!(r.ready());
}

#[cfg(unix)]
#[test]
fn a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("old answer");
    r.terminal();
    daemon_restart(&r.session);

    let mut expired = watched(&r.session, None);
    for _ in 0..3 {
        r.append(json!({"type":"ai-title"}));
        assert_eq!(expired.expired(), Expiry::Requiet);
    }
    r.append(json!({"type":"ai-title"}));
    assert_eq!(expired.expired(), Expiry::Unproven(Unproven::Refused));

    let mut running = watched(&r.session, None);
    r.append(json!({"type":"ai-title"}));
    assert_eq!(running.expired(), Expiry::Requiet);
    r.assistant("still Running");
    assert_eq!(running.expired(), Expiry::Waits(WaitCause::Running));

    r.terminal();
    let mut relaunch = r.ctx.clone();
    relaunch.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    fs::write(
        session_host::session_temp_path(&r.session, "spawn_nonce"),
        &relaunch.execution_nonce,
    )
    .unwrap();
    tui_prompt_dedupe::binding_context::PreparedIncarnation::create(relaunch).unwrap();
    assert_eq!(running.expired(), Expiry::Waits(WaitCause::SourceMoved));
}
