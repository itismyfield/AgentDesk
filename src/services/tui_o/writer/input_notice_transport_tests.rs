use crate::services::discord::krx_tui_o_test_host::admission::{BindingRoot, bind};
use crate::services::tui_o::shadow::{SourceId, SourceRange};
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::input_notices::{
    MigrationHistory, MigrationSnapshot, NoticeEntry, NoticeEvidence,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
use crate::services::tui_o::writer::test_support::*;
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// Without `freeze`, no migration is recorded, as before the released build froze its cohort.
pub(crate) fn materialized_notice_in(
    harness: &Harness,
    native_key: &str,
    prompt: &str,
    freeze: bool,
) -> (BindingRoot, PieceWork) {
    let raw = serde_json::to_vec(&serde_json::json!({
        "type":"user", "uuid":native_key,
        "message":{"role":"user", "content":prompt},
    }))
    .unwrap();
    let path = harness._runtime.path().join(format!("{native_key}.jsonl"));
    let mut bytes = raw.clone();
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&std::fs::metadata(&path).unwrap());
    let source = SourceId {
        session_id: "native-session".into(),
        path,
        dev,
        ino,
    };
    let logical = format!("notice-transport-{native_key}");
    let nonce = "73320000000000000000000000000120";
    let bindings = bind(harness._runtime.path(), CHANNEL, &source, &logical, nonce);
    let events = crate::services::tui_prompt_dedupe::binding_events::records_strict(CHANNEL)
        .unwrap()
        .unwrap();
    let origin = Box::new(NoticeOrigin {
        record: SourceRange {
            source,
            start: 0,
            end: raw.len() as u64 + 1,
        },
        logical_session: logical,
        binding_seq: events.last().unwrap().seq,
        execution_nonce: nonce.into(),
    });
    let item = PieceWork {
        output_origin: None,
        unit_key: UnitKey {
            kind: UnitKind::InputNotice,
            ..unit(native_key)
        },
        index: 0,
        payload: crate::services::discord::input_notice_content(prompt).unwrap(),
        notice_origin: Some(origin.clone()),
        reply: None,
    };
    let mut store = harness.channel();
    if freeze && store.ledger().input_notices().migration.is_none() {
        let anchor = store.init().initial_anchor;
        store
            .append_ledger(LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::MigrationStarted {
                    // Frozen before this binding, so the notice is new.
                    snapshot: MigrationSnapshot {
                        sources: Vec::new(),
                        binding_checkpoint: events.last().unwrap().seq - 1,
                        history: MigrationHistory::Fixed {
                            lower: anchor,
                            upper: anchor,
                        },
                    },
                }),
            })
            .unwrap();
    }
    store
        .append_ledger(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::Materialized {
                evidence: Box::new(NoticeEvidence {
                    record: origin.record.clone(),
                    raw_record: raw,
                    prompt: Some(prompt.into()),
                    prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
                    unit_key: Some(item.unit_key.clone()),
                    payload: Some(item.payload.clone()),
                    origin: Some(origin),
                }),
            }),
        })
        .unwrap();
    assert!(store.ledger().violation().is_none());
    (bindings, item)
}
