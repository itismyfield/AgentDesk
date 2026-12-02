use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::services::tmux_common as tc;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{ShadowProvider, SourceRange, UnitKey, UnitKind};
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::input_notices::{
    MigrationHistory, MigrationSnapshot, NoticeEntry, NoticeEvidence,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
use crate::services::tui_o::writer::test_support::{BOT, CHANNEL, Harness, ledger_path, piece};
use crate::services::tui_prompt_dedupe::binding_events as p5;

struct BindingRoot(Option<PathBuf>);

impl Drop for BindingRoot {
    fn drop(&mut self) {
        p5::set_test_root(self.0.as_deref());
    }
}

fn materialized_notice(
    harness: &Harness,
    native_key: &str,
    prompt: &str,
) -> (BindingRoot, PieceWork) {
    let mut bytes = serde_json::to_vec(&serde_json::json!({
        "type": "user",
        "uuid": native_key,
        "message": { "role": "user", "content": prompt },
    }))
    .unwrap();
    bytes.push(b'\n');
    let root = harness._runtime.path();
    let path = root.join(format!("{native_key}.jsonl"));
    std::fs::write(&path, &bytes).unwrap();
    let source = source_id_for("native-session", &path).unwrap();
    let binding_root = BindingRoot(p5::test_root());
    p5::set_test_root(Some(root));

    let logical = format!("notice-transport-{}", uuid::Uuid::new_v4().simple());
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let marker = PathBuf::from(tc::session_temp_path(&logical, "spawn_nonce"));
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    let proposal = p5::Proposal {
        channel_id: harness.channel_id,
        provider: "claude",
        tmux_session: &logical,
        session_id: Some(&source.session_id),
        path: source.path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(p5::BindingCause::Startup),
        hook: None,
    };
    assert_eq!(
        p5::record_verified(&proposal, &source).unwrap(),
        p5::Committed::Appended
    );
    let origin = NoticeOrigin {
        record: SourceRange {
            source,
            start: 0,
            end: bytes.len() as u64,
        },
        logical_session: logical,
        binding_seq: 1,
        execution_nonce: nonce,
    };
    let item = PieceWork {
        output_origin: None,
        unit_key: UnitKey {
            channel_id: harness.channel_id,
            provider: ShadowProvider::Claude,
            native_key: native_key.into(),
            kind: UnitKind::InputNotice,
        },
        index: 0,
        payload: crate::services::discord::input_notice_content(prompt).unwrap(),
        notice_origin: Some(Box::new(origin.clone())),
        reply: None,
    };

    let mut store = harness.channel();
    let anchor = store.init().initial_anchor;
    store
        .append_ledger(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted {
                snapshot: MigrationSnapshot {
                    sources: Vec::new(),
                    binding_checkpoint: 0,
                    history: MigrationHistory::Fixed {
                        lower: anchor,
                        upper: anchor,
                    },
                },
            }),
        })
        .unwrap();
    bytes.pop();
    store
        .append_ledger(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::Materialized {
                evidence: Box::new(NoticeEvidence {
                    record: origin.record.clone(),
                    prompt: Some(prompt.into()),
                    prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
                    raw_record: bytes,
                    unit_key: Some(item.unit_key.clone()),
                    payload: Some(item.payload.clone()),
                    origin: Some(Box::new(origin)),
                }),
            }),
        })
        .unwrap();
    assert!(store.ledger().violation().is_none());
    (binding_root, item)
}

#[tokio::test(start_paused = true)]
async fn input_notice_posted_before_outcome_failure_recovers_exact_receipt_without_reposting() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let harness = Harness::build_channel(960_125_810, |_| Vec::new());
    harness.gate.acquired();
    let (_bindings, notice) = materialized_notice(&harness, "crash-input", "terminal before crash");
    let origin = notice.notice_origin.clone();
    let payload = notice.payload.clone();
    let item = Derived::Piece(notice);
    let ledger = harness.port.ledger.lock().unwrap().clone().unwrap();
    let planted = Arc::new(Mutex::new(None));
    let planting = Arc::clone(&planted);
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        *planting.lock().unwrap() = Some(fault::plant(
            &ledger,
            At::Append(Keep::Nothing),
            std::io::ErrorKind::StorageFull,
            Some(1),
        ));
    }));

    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&item).await, Step::Stopped);
    *harness.port.on_post.lock().unwrap() = None;
    drop(planted.lock().unwrap().take());
    let message = harness.port.history.lock().unwrap()[0].clone();
    assert_eq!(
        (message.author_id, message.content.as_str()),
        (BOT, payload.as_str())
    );
    let (serial, prepared) = writer.store().ledger().unresolved().unwrap();
    assert_eq!((serial, &prepared.notice_origin), (0, &origin));
    drop(writer);

    for _ in 0..2 {
        let mut reopened = harness.writer();
        assert_eq!(
            reopened.store().ledger().piece(0).unwrap().notice_origin,
            origin
        );
        assert_eq!(reopened.deliver(&item).await, Step::Done);
        let ledger = reopened.store().ledger();
        let posted = ledger.piece(0).unwrap();
        assert_eq!(posted.outcome, Some(PieceOutcome::Posted(message.id)));
        assert_eq!(posted.notice_origin, origin);
        assert!(ledger.unresolved().is_none());
        assert_eq!(ledger.next_serial(), 1);
    }
    assert!(harness.port.history_reads.load(Ordering::SeqCst) > 0);
    assert_eq!(harness.port.posts(), [payload]);
}

#[tokio::test(start_paused = true)]
async fn original_retry_and_approved_notice_share_clear_first_without_preparing_or_posting() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    for mode in ["original", "retry", "approval"] {
        let harness = Harness::new();
        harness.gate.acquired();
        let (_bindings, item) = materialized_notice(&harness, mode, "terminal before clear");
        if mode != "original" {
            let mut store = harness.channel();
            store
                .append_ledger(LedgerEntry::Prepared {
                    reply_to: None,
                    serial: 0,
                    unit_key: item.unit_key.clone(),
                    piece_index: 0,
                    payload: item.payload.clone(),
                    anchor_id: store.init().initial_anchor,
                    epoch: 1,
                    local_retry: (mode == "retry")
                        .then_some(crate::services::tui_o::store::ledger::LocalRetryMark::Budget),
                    notice_origin: item.notice_origin.clone(),
                })
                .unwrap();
            if mode == "retry" {
                store
                    .append_ledger(LedgerEntry::NotFound { serial: 0 })
                    .unwrap();
            } else {
                store
                    .append_ledger(LedgerEntry::Rejected {
                        serial: 0,
                        status: 403,
                    })
                    .unwrap();
                let at = Utc::now();
                let entry = LedgerEntry::OperatorResume {
                    rejected_serial: 0,
                    approval_id: uuid::Uuid::new_v4(),
                    operator: "test".into(),
                    reason: "retry original input".into(),
                    at,
                };
                // Restore an old approval through the reader; live writes use their dedicated path.
                let mut line =
                    serde_json::to_vec(&serde_json::json!({"at":at,"entry":entry})).unwrap();
                line.push(b'\n');
                use std::io::Write;
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(ledger_path(&harness))
                    .unwrap()
                    .write_all(&line)
                    .unwrap();
            }
            assert!(store.ledger().violation().is_none());
        }
        let origin = item.notice_origin.as_ref().unwrap();
        let end = crate::services::tui_o::store::clear_end::ClearEnd {
            channel: CHANNEL,
            provider: "claude".into(),
            tmux_session: origin.logical_session.clone(),
            execution_nonce: origin.execution_nonce.clone(),
            source: origin.record.source.clone(),
            binding_seq: origin.binding_seq,
            host: None,
            ended_at: Utc::now(),
            basis: "confirmed_clear".into(),
        };
        assert_eq!(
            crate::services::tui_o::store::clear_end::append(harness._runtime.path(), end).unwrap(),
            crate::services::tui_o::store::clear_end::Appended::Durable
        );
        let mut writer = harness.writer();
        let before = writer.store().ledger().next_serial();
        let step = if mode == "retry" {
            writer
                .retry_local_for_test(Utc::now() + chrono::Duration::days(1))
                .await
        } else {
            writer.deliver(&Derived::Piece(item.clone())).await
        };
        assert!(matches!(step, Step::Done | Step::Withheld));
        assert!(!writer.is_stopped());
        assert_eq!(writer.store().ledger().next_serial(), before);
        assert!(writer.store().ledger().excluded(&item.unit_key).is_some());
        assert!(harness.port.posts().is_empty());
        if before != 0 {
            assert_eq!(
                writer.store().ledger().piece(0).unwrap().notice_origin,
                item.notice_origin
            );
        }
        drop(writer);
        let mut writer = harness.writer();
        assert_eq!(writer.deliver(&Derived::Piece(item)).await, Step::Done);
        assert_eq!(writer.store().ledger().next_serial(), before);
        assert!(harness.port.posts().is_empty());
        assert_eq!(
            writer
                .deliver(&piece("later-body", "body after clear"))
                .await,
            Step::Done
        );
        assert_eq!(harness.port.posts(), ["body after clear"]);
    }
}
