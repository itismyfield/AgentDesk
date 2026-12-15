//! An executed resume resolves only the native resume Pending naming its exact descriptor.

use super::*;
use crate::services::claude_tui::hook_server::adoption_retry::DurableKind;
use std::io;

fn resume() -> Fixture {
    Fixture::new("resume", Some(ID))
}

/// A real hook delivery; `path: None` omits the payload transcript path.
fn hook(h: &Fixture, event: &str, id: &str, reason: &str, path: Option<&Path>) -> IngressOutcome {
    hook_with_source(h, event, id, Some(reason), path)
}

fn hook_with_source(
    h: &Fixture,
    event: &str,
    id: &str,
    reason: Option<&str>,
    path: Option<&Path>,
) -> IngressOutcome {
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(h.context.clone().into()),
        observed: ObservedHookProcess::default(),
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
    let mut payload = json!({"session_id":id,"prompt":PROMPT});
    if let Some(reason) = reason {
        payload["source"] = json!(reason);
    }
    if let Some(path) = path {
        payload["transcript_path"] = json!(path);
    }
    observe_binding_hook("codex", event, Some(id), Some(id), &payload, &headers)
}

fn record(h: &Fixture, id: &str, path: &Path) -> io::Result<bool> {
    codex_verified::record_executed_resume(&h.context, id, path, 0)
}

fn log_path(h: &Fixture) -> PathBuf {
    h.root
        .path()
        .join(binding_events::BINDING_EVENTS_DIR)
        .join("584504.log")
}

fn log_bytes(h: &Fixture) -> Vec<u8> {
    fs::read(log_path(h)).unwrap_or_default()
}

fn restart(h: &Fixture) {
    dedupe::reset_state_for_tests();
    binding_events::forget_channel_for_tests(584_504);
    register_tmux_channel(&h.context.tmux_session, 584_504);
}

#[test]
fn executed_resume_recovers_after_marker_before_append_restart() {
    for append_committed in [false, true] {
        let h = resume();
        h.header(ID, false);
        let before = if append_committed {
            assert!(record(&h, ID, &h.path(ID)).unwrap());
            Some((h.fold(), log_bytes(&h)))
        } else {
            hook(&h, "session-start", ID, "resume", Some(&h.path(ID)));
            None
        };
        let pending = before.is_none().then(|| h.fold().pending[0].seq);
        restart(&h);
        if append_committed {
            fs::remove_file(h.marker()).unwrap();
        }
        codex_verified::resolve_registered_claims();
        if let Some((fold, log)) = before {
            assert_eq!(log_bytes(&h), log, "publication retry appends nothing");
            assert_eq!(h.fold(), fold);
        } else {
            let proof = h.fold().verified.expect("marker-backed executed resume");
            assert_eq!(proof.ownership.pending_seq, pending);
            assert!(matches!(
                proof.ownership.claim.evidence,
                binding_events::codex::ClaimEvidence::ExplicitResume { .. }
            ));
        }
        h.assert_proof();
    }
}

#[test]
fn executed_resume_companion_ups_settles_before_initial_proof() {
    for pathless in [false, true] {
        for source in [None, Some("unknown"), Some("startup"), Some("resume")] {
            for ups_first in [false, true] {
                let h = resume();
                h.header(ID, false);
                let path = h.path(ID);
                let hint = (!pathless).then_some(path.as_path());
                let start = || hook(&h, "session-start", ID, "resume", hint);
                let ups = || hook_with_source(&h, "user-prompt-submit", ID, source, hint);
                let results = if ups_first {
                    [ups(), start()]
                } else {
                    [start(), ups()]
                };
                assert_eq!(
                    results,
                    [
                        IngressOutcome::Durable(DurableKind::Pending),
                        IngressOutcome::Durable(DurableKind::Pending)
                    ]
                );
                let pending = h.fold().pending;
                assert_eq!(pending.len(), 2);
                assert!(h.fold().verified.is_none());
                assert!(record(&h, ID, &path).unwrap());
                companions::assert_terminal_contract(&h, &pending);
            }
        }
    }
}

#[path = "codex_verified_resume_companion_tests.rs"]
mod companions;
