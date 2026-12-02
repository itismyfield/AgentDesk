use super::assess;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::codex_snapshot::{
    HostPath, Inputs, Observation, Pane, PaneState, Target,
};
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, BindingEvent, BindingEvidence, BindingTarget,
};
use chrono::{DateTime, TimeDelta, Utc};

const NONCE: &str = "11111111111111111111111111111111";
const PRIOR: &str = "22222222222222222222222222222222";
const PANE: &str = "AgentDesk-codex-observation-test";
const CHANNEL: u64 = 42;

fn created() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-24T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn abs(path: &str) -> String {
    if cfg!(windows) {
        format!("C:{path}")
    } else {
        path.into()
    }
}

fn source(number: u64) -> SourceId {
    SourceId {
        session_id: format!("session-{number}"),
        path: abs(&format!("/native/sessions/source-{number}.jsonl")).into(),
        dev: 1,
        ino: number,
    }
}

fn event(seq: u64, nonce: &str, old: Option<SourceId>, new: BindingTarget) -> BindingEvent {
    BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: "codex".into(),
        tmux_session: PANE.into(),
        execution_nonce: Some(nonce.into()),
        old,
        new,
        cause: BindingCause::Startup,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: Some("session_start".into()),
            received_at: created(),
        },
        committed_at: created() + TimeDelta::seconds(seq as i64),
    }
}

fn inputs() -> Inputs {
    let first = source(1);
    let current = source(2);
    let pending = BindingTarget::Pending {
        payload_session_id: current.session_id.clone(),
        payload_transcript_path: Some(current.path.display().to_string()),
    };
    let resolved = BindingTarget::Resolved {
        pending_seq: 2,
        source: current.clone(),
    };
    Inputs {
        target: Target {
            channel: CHANNEL,
            tmux: PANE.into(),
            nonce: NONCE.into(),
            host: "mac-book".into(),
            owner_runtime_root: abs("/owner"),
            host_path: HostPath::Legacy,
        },
        context: BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: created(),
            execution_nonce: NONCE.into(),
            tmux_session: PANE.into(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: abs("/owner"),
            host: Some("mac-book".into()),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(abs("/native").into()),
            first_prompt_digest: Some("first prompt".into()),
            source_policy: Some("shadow".into()),
            resume_start: None,
        },
        current,
        events: vec![
            event(1, NONCE, None, BindingTarget::Source(first.clone())),
            event(2, NONCE, Some(first.clone()), pending),
            event(3, NONCE, Some(first), resolved),
        ],
        settled_companions: Default::default(),
        tail: 3,
        log_digest: "whole-log".into(),
        census_digest: "whole-census".into(),
        panes: vec![Pane {
            name: PANE.into(),
            state: PaneState::Live,
        }],
        coverage: Ok(()),
    }
}

#[test]
fn codex_observation_pending_must_resolve_the_exact_original_claim() {
    let mut unresolved = inputs();
    unresolved.events.pop();
    unresolved.current = source(1);
    unresolved.tail = 2;
    assert!(matches!(assess(unresolved), Observation::Unknown(reason)
        if reason.starts_with("unresolved Pending seq=2")));

    let Observation::Complete(snapshot) = assess(inputs()) else {
        panic!("an exact resolution must complete the observation");
    };
    assert_eq!(snapshot.held, [source(1), source(2)]);

    let mut wrong_seq = inputs();
    wrong_seq.events[2].new = BindingTarget::Resolved {
        pending_seq: 1,
        source: source(2),
    };
    let mut wrong_nonce = inputs();
    wrong_nonce.events[0].execution_nonce = Some(PRIOR.into());
    wrong_nonce.events[1].execution_nonce = Some(PRIOR.into());
    let mut wrong_session = inputs();
    wrong_session.events[1].new = BindingTarget::Pending {
        payload_session_id: "other-session".into(),
        payload_transcript_path: Some(source(2).path.display().to_string()),
    };
    let mut wrong_path = inputs();
    wrong_path.events[1].new = BindingTarget::Pending {
        payload_session_id: source(2).session_id,
        payload_transcript_path: Some(source(9).path.display().to_string()),
    };
    for (field, input) in [
        ("seq", wrong_seq),
        ("nonce", wrong_nonce),
        ("session", wrong_session),
        ("path", wrong_path),
    ] {
        assert_eq!(
            assess(input),
            Observation::Unknown("Resolved does not name its Pending".into()),
            "mismatched Pending {field}",
        );
    }
}
