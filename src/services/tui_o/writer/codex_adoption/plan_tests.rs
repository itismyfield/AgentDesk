use chrono::Utc;

use super::Evidence;
use super::judge::BUDGET_SOURCES;
use super::plan::{Reads, Refusal, verify};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
};

#[test]
fn too_many_sources_refuse_adoption_before_any_source_is_opened() {
    let root = tempfile::tempdir().unwrap();
    let at = Utc::now();
    let events: Vec<_> = (1..=BUDGET_SOURCES as u64 + 1)
        .map(|seq| BindingEvent {
            seq,
            channel_id: 7,
            provider: ShadowProvider::Codex,
            tmux_session: "pane".into(),
            execution_nonce: "execution".into(),
            committed_at: at,
            record: BindingRecord::Bound {
                old: None,
                new: BindingTarget::Source(SourceId {
                    session_id: seq.to_string(),
                    path: root.path().join(format!("{seq}.jsonl")),
                    dev: 1,
                    ino: seq,
                }),
                cause: BindingCause::Startup,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "session-start".into(),
                    received_at: at,
                    reclaims: false,
                },
            },
        })
        .collect();
    let result = verify(
        Evidence::default(),
        Reads {
            events: &events,
            live: &[],
            checkpoints: &[],
            wrappers: &[],
        },
    );
    assert!(
        matches!(&result, Err(Refusal::Read(message)) if message.contains("exceed the read budget")),
        "{result:?}"
    );
}
