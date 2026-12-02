#![cfg(unix)]

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::services::claude_tui::host_input::{SpyGuard, SpyState};
use crate::services::claude_tui::hosting::{
    ClaudeTuiWarmFollowupOutcome, try_claude_tui_warm_followup,
};
use crate::services::claude_tui::input::{
    is_prompt_ready_timeout_error, prompt_readiness_snapshot_from_capture,
};
use crate::services::session_host::HostKind;

/// A Discord prompt AgentDesk typed whose Enter never landed, in the measured idle layout.
const DRAFT: &str = "\n\n────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n\u{276f} [User: ann (ID: 7)] 남은 초안 한글\n────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)";
const EMPTY: &str = "Claude Code v2.1.141\n\n────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n\u{276f} \n────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)";
const PROMPT: &str = "다음 입력";
const SESSION_ID: &str = "0b7c4f0e-5d0b-4e57-9d55-3f3a3c1f7a10";

/// Admits every mutation except the listed admissions, counted from 0.
struct RefuseAt(Cell<usize>, &'static [usize]);

impl MutationGate for RefuseAt {
    fn admit(&self, _session: &str) -> Result<(), InputRefusal> {
        let admission = self.0.replace(self.0.get() + 1);
        match self.1.contains(&admission) {
            true => Err(InputRefusal::IdentityMismatch),
            false => Ok(()),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Ended {
    Terminal(Result<(), String>),
    Recreate { session_id: String, resume: bool },
}

struct Scenario {
    target: Option<InputTarget>,
    refuse: &'static [usize],
    idle_transcript: bool,
    captures: Vec<&'static str>,
    fail_send: Option<(usize, Result<std::process::Output, String>)>,
    cancel_on: Option<(&'static str, usize)>,
    fence: Option<Arc<dyn crate::services::claude_tui::submission_fence::SubmissionFence>>,
}

impl Scenario {
    fn tmux(idle_transcript: bool, captures: Vec<&'static str>) -> Self {
        Self {
            target: None,
            refuse: &[],
            idle_transcript,
            captures,
            fail_send: None,
            cancel_on: None,
            fence: None,
        }
    }
}

/// Runs the real warm follow-up entry on its own thread with the spy transport;
/// a composer lock taken twice deadlocks and fails the wait below.
fn follow_up(name: &str, scenario: Scenario) -> (Ended, Vec<String>, usize) {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join(format!("{SESSION_ID}.jsonl"));
    let last = match scenario.idle_transcript {
        true => "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        false => "{\"type\":\"permission-mode\"}\n",
    };
    std::fs::write(&transcript, last).unwrap();
    let name = name.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let token = Arc::new(CancelToken::new());
        if scenario.idle_transcript {
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                &name,
                crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                    output_path: transcript.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: Some(SESSION_ID.into()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
            crate::services::claude_tui::readiness::test_support::pre_source(&name, &transcript);
        }
        let guard = SpyGuard::install(SpyState {
            captures: scenario
                .captures
                .iter()
                .map(|c| Some(c.to_string()))
                .collect(),
            fail_send: scenario.fail_send,
            cancel_on: scenario
                .cancel_on
                .map(|(prefix, nth)| (prefix, nth, token.clone())),
            ..SpyState::default()
        });
        let gate = RefuseAt(Cell::new(0), scenario.refuse);
        let host = FollowupHost {
            target: scenario
                .target
                .unwrap_or_else(|| InputTarget::legacy_tmux(&name)),
            gate: &gate,
        };
        let (sender, streamed) = std::sync::mpsc::channel();
        let outcome =
            crate::services::claude_tui::submission_fence::with_scope(scenario.fence, || {
                try_claude_tui_warm_followup(
                    SESSION_ID.to_string(),
                    transcript.clone(),
                    transcript.display().to_string(),
                    true,
                    dir.path(),
                    PROMPT,
                    sender,
                    Some(token),
                    &host,
                    None,
                )
            });
        let ended = match outcome {
            ClaudeTuiWarmFollowupOutcome::Terminal(result) => Ended::Terminal(result),
            ClaudeTuiWarmFollowupOutcome::Recreate(state) => Ended::Recreate {
                session_id: state.resolved_session_id,
                resume: state.resume,
            },
        };
        let _ = tx.send((ended, guard.calls(), streamed.try_iter().count()));
    });
    rx.recv_timeout(Duration::from_secs(30))
        .expect("warm follow-up never finished (composer lock taken twice?)")
}

fn keys(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| format!("keys:{name}")).collect()
}

fn read() -> Vec<String> {
    vec!["capture".to_string(), "alive".to_string()]
}

/// The attributed read that proves the stranded draft is AgentDesk's before any clear key.
fn owned() -> Vec<String> {
    vec!["capture:draft".to_string()]
}

fn cleanup_read() -> Vec<String> {
    vec!["capture:draft".to_string(), "alive".to_string()]
}

/// Keys and reads of one legacy clear attempt on a draft that stays.
fn attempt(clear: DraftClear) -> Vec<String> {
    let tail = prompt_readiness_snapshot_from_capture(Some(DRAFT), true).pane_tail;
    let budget = claude_prompt_draft_backspace_budget_from_tail(&tail).unwrap();
    let groups: &[&str] = match clear {
        DraftClear::Strong => &["C-e+C-u", "Escape", "C-e+C-u"],
        DraftClear::Gentle => &["C-e+C-u"],
    };
    let mut calls = Vec::new();
    for group in groups {
        calls.extend(keys(&[group]));
        calls.extend(cleanup_read());
    }
    calls.extend(keys(&["C-e", &vec!["BSpace"; budget].join("+")]));
    calls.extend(cleanup_read());
    calls
}

/// A warm prompt held before submit ends the turn with the typed fence refusal: no payload, no
/// recreate or retire, nothing streamed; the same pane without the refusal takes one paste.
#[test]
fn warm_prompt_held_before_submit_neither_types_nor_recreates() {
    use crate::services::claude_tui::input::submission::tests::ScriptedTmux;
    use crate::services::claude_tui::submission_fence::test_support::RefusingFence;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::new(EMPTY);
    let mut held = Scenario::tmux(true, vec![EMPTY; 12]);
    held.fence = Some(Arc::new(RefusingFence::default()));
    let (ended, calls, streamed) = follow_up("zp1-held", held);
    let Ended::Terminal(Err(error)) = &ended else {
        panic!("held prompt must end the turn: {ended:?}");
    };
    assert!(error.contains("SubmissionFence"), "{error}");
    assert!(
        !calls.iter().any(|c| c.starts_with("literal:")
            || c.starts_with("keys:")
            || c.starts_with("retire:")),
        "{calls:?}"
    );
    assert!(tmux.sends().is_empty(), "{:?}", tmux.sends());
    assert_eq!(streamed, 0);
    // The control's Enter write fails, so the turn ends right after its one paste.
    tmux.fail_send(2);
    follow_up("zp1-control", Scenario::tmux(true, vec![EMPTY; 12]));
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    assert_eq!(tmux.body(), PROMPT);
}

