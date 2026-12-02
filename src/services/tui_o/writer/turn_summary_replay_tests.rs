use super::super::deliver::Step;
use super::super::pieces::{Derived, PieceWork, SummaryInputs, UnitDeriver};
use super::super::test_support::{
    CHANNEL, Harness, Reply, Writer, deliver_all, ledger_path, records, unit,
};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::PieceOutcome;
use std::sync::{Arc, Mutex};

const SUMMARY_MARK: &str = "turn_summary_open";

fn mark_key(id: &str) -> UnitKey {
    UnitKey {
        native_key: format!("{id}:0#turn"),
        kind: UnitKind::Tool,
        ..unit("")
    }
}

fn summary_key(id: &str) -> UnitKey {
    UnitKey {
        native_key: format!("{id}:0#turn_end"),
        kind: UnitKind::Tool,
        ..unit("")
    }
}

fn deriver(writer: &mut Writer) -> UnitDeriver {
    let ledger = writer.store().ledger();
    UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_turn_summary(SummaryInputs {
        turn_marks: ledger.summary_turn_marks(),
        disposed: ledger.disposed_unit_hashes(),
        context_window: Some(1000),
    })
}

fn summary(items: &[Derived]) -> PieceWork {
    let summaries = items
        .iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) if piece.unit_key.native_key.ends_with("#turn_end") => {
                Some(piece.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 1, "{items:?}");
    summaries.into_iter().next().unwrap()
}

async fn replay(writer: &mut Writer, records: &[CapturedRecord]) -> Vec<Derived> {
    let mut replay = deriver(writer);
    let mut derived = Vec::new();
    for record in records {
        let work = replay.derive(record);
        deliver_all(writer, &work).await;
        derived.extend(work);
    }
    derived
}

/// The request leaves, but a failed outcome append makes the next writer reconcile Prepared.
async fn crash_after_uncertain_post(harness: &Harness, writer: &mut Writer, piece: &PieceWork) {
    let ledger = ledger_path(harness);
    let planted = Arc::new(Mutex::new(None));
    let planting = Arc::clone(&planted);
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        let fault = fault::plant(
            &ledger,
            At::Append(Keep::Nothing),
            std::io::ErrorKind::StorageFull,
            Some(1),
        );
        *planting.lock().unwrap() = Some(fault);
    }));
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::CreatedUnseen);
    assert_eq!(
        writer.deliver(&Derived::Piece(piece.clone())).await,
        Step::Stopped
    );
    *harness.port.on_post.lock().unwrap() = None;
    drop(planted.lock().unwrap().take());
    let (_, prepared) = writer.store().ledger().unresolved().unwrap();
    assert_eq!(prepared.unit_key, piece.unit_key);
    assert_eq!(prepared.payload, piece.payload);
    assert_eq!(prepared.outcome, None);
}

#[tokio::test(start_paused = true)]
async fn summary_recovery_is_once_across_marker_body_prepared_and_posted_crashes() {
    for crash in [
        "before-u0",
        "marker-only",
        "body-posted",
        "prepared",
        "posted",
    ] {
        let harness = Harness::new();
        harness.gate.acquired();
        let records = records("first", 0);
        let mut writer = harness.writer();
        let mut before = deriver(&mut writer);
        assert!(before.derive(&records[0]).is_empty());
        if crash != "before-u0" {
            let first = before.derive(&records[1]);
            if crash == "marker-only" {
                assert!(matches!(&first[0], Derived::Excluded { unit_key, reason }
                    if *unit_key == mark_key("first") && reason == SUMMARY_MARK));
                deliver_all(&mut writer, &first[..1]).await;
                assert!(
                    writer
                        .store()
                        .ledger()
                        .latest_piece(&unit("first:0"), 0)
                        .is_none()
                );
            } else {
                deliver_all(&mut writer, &first).await;
            }
        }
        if matches!(crash, "prepared" | "posted") {
            let work = before.derive(&records[2]);
            let summary = summary(&work);
            if crash == "prepared" {
                crash_after_uncertain_post(&harness, &mut writer, &summary).await;
            } else {
                deliver_all(&mut writer, &work).await;
            }
        }
        drop((writer, before));
        let mut writer = harness.writer();
        let replayed = replay(&mut writer, &records).await;
        let summary = summary(&replayed);
        assert_eq!(summary.unit_key, summary_key("first"));
        assert_eq!(
            harness
                .port
                .posts()
                .iter()
                .filter(|payload| **payload == summary.payload)
                .count(),
            1,
            "{crash}"
        );
        assert_eq!(
            harness
                .port
                .posts()
                .iter()
                .filter(|payload| *payload == "answer first")
                .count(),
            1,
            "{crash}"
        );
        let (_, saved) = writer
            .store()
            .ledger()
            .latest_piece(&summary.unit_key, 0)
            .unwrap();
        assert_eq!(saved.payload, summary.payload);
        assert!(
            matches!(saved.outcome, Some(PieceOutcome::Posted(_))),
            "{crash}"
        );
        assert_eq!(
            writer.store().ledger().excluded(&mark_key("first")),
            Some(SUMMARY_MARK)
        );
        assert_eq!(writer.store().ledger().violation(), None, "{crash}");
        let posts = harness.port.posts();
        drop(writer);
        let mut writer = harness.writer();
        replay(&mut writer, &records).await;
        assert_eq!(harness.port.posts(), posts, "second restart: {crash}");
    }
}
