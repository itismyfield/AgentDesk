use super::*;
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::prepared_payloads_for_test;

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

#[tokio::test(start_paused = true)]
async fn a_disposed_retained_tail_without_its_u0_mark_never_backfills_after_gc() {
    for already_posted in [false, true] {
        let harness = Harness::new();
        harness.gate.acquired();
        let mut writer = harness.writer();
        let mut derive = deriver(&mut writer);
        for record in [prompt("gc", 0), body("gc-first", 1), body("gc-tail", 2)] {
            deliver_all(&mut writer, &derive.derive(&record)).await;
        }
        assert_eq!(
            writer.store().ledger().excluded(&mark_key("gc-first")),
            Some(SUMMARY_MARK)
        );
        if already_posted {
            deliver_all(&mut writer, &derive.derive(&idle(10))).await;
        }
        let posts = harness.port.posts();
        let ledger = std::fs::read(ledger_path(&harness)).unwrap();
        drop((writer, derive));
        let mut writer = harness.writer();
        let retained = [body("gc-tail", 2), idle(10)];
        let derived = replay(&mut writer, &retained).await;
        assert!(!derived.iter().any(|item| matches!(item,
            Derived::Piece(piece) if piece.unit_key.native_key.ends_with("#turn_end"))));
        assert_eq!(harness.port.posts(), posts);
        assert_eq!(std::fs::read(ledger_path(&harness)).unwrap(), ledger);
        let state = writer.store().ledger();
        assert!(state.excluded(&mark_key("gc-tail")).is_none());
        assert!(state.latest_piece(&summary_key("gc-tail"), 0).is_none());
        assert_eq!(
            state.latest_piece(&summary_key("gc-first"), 0).is_some(),
            already_posted
        );
        assert_eq!(state.violation(), None);
    }
}
