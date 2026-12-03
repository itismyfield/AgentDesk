use super::*;
use crate::services::tui_o::shadow::{SourceId, SourceRange};
use crate::services::tui_o::writer::input_notices::{NoticeOrigin, Projection};
use sha2::Digest;

fn native(uuid: &str) -> (CapturedRecord, NoticeOrigin) {
    let line = serde_json::to_vec(&serde_json::json!({"type":"user","uuid":uuid,
        "message":{"role":"user","content":"terminal input"}}))
    .unwrap();
    let row = CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    };
    let origin = NoticeOrigin {
        record: SourceRange {
            source: SourceId {
                session_id: "native".into(),
                path: "/fixture/source".into(),
                dev: 1,
                ino: 2,
            },
            start: 0,
            end: row.end,
        },
        logical_session: "notice-evidence".into(),
        binding_seq: 1,
        execution_nonce: "original".into(),
    };
    (row, origin)
}

#[test]
fn failed_notice_identity_is_retained_without_blocking_the_body_deriver() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (row, origin) = native("");
    let mut deriver =
        UnitDeriver::new(7, ShadowProvider::Claude).with_input_notices(Projection::for_tests());
    let source = origin.record.source.clone();
    let output = deriver.derive_scoped(
        &row,
        &source,
        crate::services::tui_o::shadow::IDENTITY_VERSION,
        Ok(origin),
        || None,
    );
    assert!(
        !output
            .iter()
            .any(|item| matches!(item, Derived::Blocked { .. })),
        "notice uncertainty is not a global schema failure"
    );
    let retained = deriver.take_notice_evidence();
    assert_eq!(
        retained.len(),
        1,
        "unknown native identity must remain auditable"
    );
    assert_eq!(retained[0].raw_record, row.line);
    assert!(retained[0].unit_key.is_none());
}
