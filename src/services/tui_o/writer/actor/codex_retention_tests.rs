use super::*;
use crate::services::tui_o::writer::codex_snapshot::{HostPath, Pane, PaneState, Target};
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::binding_events::{BindingCause, BindingEvidence};
use chrono::Utc;

const PANE: &str = "AgentDesk-codex-ba-factory";
const CURRENT: &str = "11111111111111111111111111111111";
const PRIOR: &str = "22222222222222222222222222222222";
fn source(number: u64) -> SourceId {
    SourceId {
        session_id: format!("source-{number}"),
        path: format!("/native/rollout-{number}.jsonl").into(),
        dev: 1,
        ino: number,
    }
}
fn event(seq: u64, nonce: &str, old: Option<SourceId>, new: BindingTarget) -> BindingEvent {
    BindingEvent {
        seq,
        channel_id: 7,
        provider: "codex".into(),
        tmux_session: PANE.into(),
        execution_nonce: Some(nonce.into()),
        old,
        new,
        cause: BindingCause::Startup,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: Some("session_start".into()),
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    }
}
fn fixture() -> (Snapshot, Vec<BindingEvent>) {
    let target = Target {
        channel: 7,
        tmux: PANE.into(),
        nonce: CURRENT.into(),
        host: "mac-book".into(),
        owner_runtime_root: "/owner".into(),
        host_path: HostPath::Legacy,
    };
    let context = BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: Utc::now(),
        execution_nonce: CURRENT.into(),
        tmux_session: PANE.into(),
        channel_id: Some(7),
        owner_runtime_root: target.owner_runtime_root.clone(),
        host: Some(target.host.clone()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some("/native".into()),
        first_prompt_digest: None,
        source_policy: Some("shadow".into()),
        resume_start: None,
    };
    let events = vec![
        event(1, PRIOR, None, BindingTarget::Source(source(1))),
        event(
            2,
            CURRENT,
            Some(source(1)),
            BindingTarget::Source(source(2)),
        ),
    ];
    (
        Snapshot {
            target,
            context,
            current: source(2),
            held: vec![source(2)],
            tail: 2,
            log_digest: "whole-log".into(),
            census_digest: "whole-census".into(),
            panes: vec![Pane {
                name: PANE.into(),
                state: PaneState::Live,
            }],
        },
        events,
    )
}
fn requested(
    snapshot: &Snapshot,
    events: &[BindingEvent],
    seq: u64,
) -> Result<RetentionClaimV1, &'static str> {
    claim(
        snapshot,
        &source_key(&source(1)),
        &source(1),
        seq,
        &events[0].tmux_session,
        events,
        &SettledCompanions::default(),
    )
}

#[test]
fn codex_retention_same_pane_uses_last_binder_without_old_context() {
    let (snapshot, events) = fixture();
    let claim = requested(&snapshot, &events, 2).unwrap();
    assert_eq!(claim.version, 1);
    assert_eq!(claim.binder_nonce, PRIOR);
    assert_eq!(
        (claim.binding_seq, claim.binder_seq, claim.hop_seq),
        (1, 1, 2)
    );
    assert_eq!(claim.successor, source(2));
    assert_eq!(claim.basis, RetentionBasisV1::SamePane);
    assert_eq!(
        claim.observation,
        identity(&Observation::Complete(Box::new(snapshot))).unwrap()
    );
}
