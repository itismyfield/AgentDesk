#![cfg(unix)]
use super::*;
use crate::services::tui_prompt_dedupe::binding_events;
#[cfg(test)]
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, CauseSource, HookSignal, Proposal, SourceId,
};
#[cfg(test)]
use crate::services::tui_turn_state::idle_compaction_tests::{end_turn, tail};
#[cfg(test)]
use std::os::unix::fs::MetadataExt;

#[cfg(test)]
fn completed(r: &Rig, at: DateTime<Utc>) {
    let mut reply = end_turn();
    reply["timestamp"] = json!(at);
    r.append(reply);
    for record in tail() {
        r.append(record);
    }
}
struct Pinned {
    rig: Rig,
    previous_root: Option<PathBuf>,
}
impl std::ops::Deref for Pinned {
    type Target = Rig;
    fn deref(&self) -> &Rig {
        &self.rig
    }
}
impl std::ops::DerefMut for Pinned {
    fn deref_mut(&mut self) -> &mut Rig {
        &mut self.rig
    }
}
impl Drop for Pinned {
    fn drop(&mut self) {
        binding_events::set_test_root(self.previous_root.as_deref());
    }
}
#[cfg(test)]
fn pinned() -> Pinned {
    let r = Rig::launched(Some(8_222_001), Utc::now());
    let previous_root = binding_events::test_root();
    binding_events::set_test_root(Some(r._dir.path()));
    completed(&r, r.ctx.created_at);
    let meta = fs::metadata(&r.path).unwrap();
    let id = SourceId {
        session_id: r.ctx.expected_native_session_id.clone().unwrap(),
        path: r.path.clone(),
        dev: meta.dev(),
        ino: meta.ino(),
    };
    let text = r.path.to_str().unwrap();
    let hook = HookSignal::from_payload(
        "session_start",
        &json!({"source":"startup", "transcript_path":text}),
    );
    let proposed = Proposal {
        channel_id: 8_222_001,
        provider: "claude",
        tmux_session: &r.session,
        session_id: Some(&id.session_id),
        path: text,
        replaced: None,
        cause: CauseSource::Hook(BindingCause::Startup),
        hook: Some(&hook),
    };
    binding_events::record_verified(&proposed, &id).unwrap();
    let (_, history) =
        binding_events::claude_history(8_222_001, &r.session, Some(&r.ctx.execution_nonce))
            .unwrap();
    assert!(history.complete);
    assert_eq!(history.current.unwrap().pin, Some(id));
    Pinned {
        rig: r,
        previous_root,
    }
}
#[cfg(test)]
fn candidate(r: &Rig) -> Option<Proof> {
    observe_restored_reply(&r.session, Some(&r.path))
}

#[test]
fn a_pinned_reply_with_matching_quiet_stop_reserves_once_after_resume() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = pinned();
    let mut reply = end_turn();
    reply["timestamp"] = json!(Utc::now());
    r.append(reply);
    let id = uuid::Uuid::new_v4().to_string();
    r.append(
        json!({"type":"attachment","attachment":{"type":"hook_success",
        "hookName":"Stop","hookEvent":"Stop","toolUseID":id,"command":relay(&r),"stdout":QUIET}}),
    );
    let mut summary = quiet_summary();
    summary["type"] = json!("system");
    summary["subtype"] = json!("stop_hook_summary");
    summary["toolUseID"] = json!(id);
    r.append(summary);
    r.append(json!({"type":"mode","mode":"normal"}));
    r.append(json!({"type":"permission-mode","permissionMode":"bypassPermissions"}));
    daemon_restart(&r.session);
    let reservation = reserve(candidate(&r).unwrap()).unwrap();
    assert!(reservation.current());
    reservation.sent();
    assert!(candidate(&r).is_none());
}

#[test]
fn restored_reply_recovers_without_start_or_new_activity_and_reserves_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = pinned();
    assert!(!r.ready());
    let proof = candidate(&r).expect("the current launch's pinned reply recovers its lost proof");
    assert!(proof.origin == ProofOrigin::RestoredReply);
    assert!(
        !r.ready(),
        "restoration never clears the shared restart floor"
    );
    let reservation = reserve(proof).unwrap();
    assert!(reservation.current());
    assert!(candidate(&r).is_none());
    reservation.not_sent();
    assert!(candidate(&r).is_some());
}

#[test]
fn pinned_reply_survives_unknown_rows_after_restart_but_not_streaming() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = pinned();
    for line in
        include_str!("../../../../tests/fixtures/claude_closed_bookkeeping_suffix.jsonl").lines()
    {
        r.append(serde_json::from_str(line).unwrap());
    }
    daemon_restart(&r.session);
    let recovered = candidate(&r).expect("the pinned reply survives the bookkeeping tail");
    assert!(recovered.origin == ProofOrigin::RestoredReply);
    r.assistant("not finished");
    r.append(json!({"type":"future-bookkeeping-row"}));
    assert!(candidate(&r).is_none());
}
