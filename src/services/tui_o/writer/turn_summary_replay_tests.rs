use super::*;
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::prepared_payloads_for_test;

fn deriver(writer: &mut Writer) -> UnitDeriver {
    let ledger = writer.store().ledger();
    UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_turn_summary(pieces::SummaryInputs {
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
async fn prepared_old_footer_reconciles_using_its_saved_bytes_after_format_change() {
    let harness = Harness::new();
    harness.gate.acquired();
    let records = records("old-footer", 0);
    let mut writer = harness.writer();
    let mut derive = deriver(&mut writer);
    derive.derive(&records[0]);
    deliver_all(&mut writer, &derive.derive(&records[1])).await;
    let mut prepared = summary(&derive.derive(&records[2]));
    prepared.payload = "-# ⏱️ 10초 · 📦 10%".into();
    crash_after_uncertain_post(&harness, &mut writer, &prepared).await;
    drop(writer);

    let mut writer = harness.writer();
    let new_payload = summary(&replay(&mut writer, &records).await).payload;
    assert_eq!(new_payload, "-# ⏱️ 10초 (09:00) · 📦 10%");
    assert_eq!(
        harness.port.posts(),
        ["answer old-footer", &prepared.payload]
    );
    let (serial, saved) = writer
        .store()
        .ledger()
        .latest_piece(&prepared.unit_key, 0)
        .unwrap();
    assert_eq!(
        prepared_payloads_for_test(&ledger_path(&harness))[&serial],
        prepared.payload
    );
    assert!(matches!(saved.outcome, Some(PieceOutcome::Posted(_))));
}

#[tokio::test]
async fn i9935_clear_does_not_post_a_completion_footer_for_a_rejected_answer() {
    let harness = Harness::new();
    harness.gate.acquired();
    let rows = records("refused", 0);
    let mut writer = harness.writer();
    let mut derive = deriver(&mut writer);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Refused(400));
    for row in &rows[..2] {
        for item in derive.derive(row) {
            writer.deliver(&item).await;
        }
    }
    assert_eq!(writer.store().ledger().blocked(), Some((0, 400)));
    drop(writer);
    harness.channel().clear_rejected().unwrap();
    let mut writer = harness.writer();
    replay(&mut writer, &rows).await;
    assert_eq!(harness.port.posts(), ["answer refused"]);
    replay(&mut writer, &records("fresh", 20)).await;
    let posts = harness.port.posts();
    assert_eq!(posts[1], "answer fresh");
    assert_eq!(posts.len(), 3);
}
