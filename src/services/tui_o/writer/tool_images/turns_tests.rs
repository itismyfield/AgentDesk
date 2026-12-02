//! Image turn tracking, span restore, Closed boundaries and the opener GC rule.

use std::path::PathBuf;

use chrono::Utc;

use serde_json::{Value, json};

use super::turns::{ImageTurns, TurnEdge};
use super::{NativeTurn, image_native_key};
use crate::services::tui_o::shadow::identity::{RecordFact, classify};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::tool_images::{
    ImageEntry, ImageObligation, ImageStep, OpenObligation, Waiting,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, LedgerState};
use crate::services::tui_o::store::spool::source_key;

fn source() -> SourceId {
    SourceId {
        session_id: "session".into(),
        path: PathBuf::from("/tmp/i8397-turns.jsonl"),
        dev: 3,
        ino: 4,
    }
}

fn turn(id: &str) -> NativeTurn {
    NativeTurn::new(id)
}

/// A ledger holding the given span entries, as replay would rebuild it.
fn spans(entries: Vec<ImageEntry>) -> LedgerState {
    let mut state = LedgerState::default();
    for entry in entries {
        let entry = LedgerEntry::ToolImage {
            entry: Box::new(entry),
        };
        state.apply_for_test(Utc::now(), entry);
    }
    assert_eq!(state.violation(), None);
    state
}

fn opened(id: &str, opener_offset: u64) -> ImageEntry {
    ImageEntry::ImageTurnOpened {
        source: source(),
        opener_offset,
        turn: id.into(),
    }
}

fn closed(id: &str, end_offset: u64) -> ImageEntry {
    ImageEntry::ImageTurnClosed {
        source: source(),
        turn: id.into(),
        end_offset,
    }
}

fn prompt() -> RecordFact {
    RecordFact::Prompt(true, "read the image".into())
}

fn closed_edge(id: &str, end_offset: u64, pending: &[&str]) -> Option<TurnEdge> {
    let pending_calls = pending.iter().map(|call| (*call).to_owned()).collect();
    Some(TurnEdge::Closed {
        turn: turn(id),
        end_offset,
        pending_calls,
    })
}

fn apply_image(ledger: &mut LedgerState, entry: ImageEntry) {
    let entry = LedgerEntry::ToolImage {
        entry: Box::new(entry),
    };
    ledger.apply_for_test(Utc::now(), entry);
}

/// Records the image obligation the wiring would append; returns its unit key.
fn owe(
    ledger: &mut LedgerState,
    turn: &NativeTurn,
    call_id: &str,
    sha256: &str,
    at: u64,
) -> UnitKey {
    let unit_key = UnitKey {
        channel_id: 7,
        provider: ShadowProvider::Claude,
        native_key: image_native_key(turn, sha256),
        kind: UnitKind::ToolImage,
    };
    let obligation = ImageObligation {
        unit_key: unit_key.clone(),
        turn: turn.as_str().into(),
        call_id: call_id.into(),
        image_index: 0,
        source: source(),
        record_start: at,
        record_end: at + 10,
        sha256: Some(sha256.into()),
        media_type: Some("image/png".into()),
        size: Some(8),
        display_name: "image.png".into(),
        marker: format!("m-{sha256}"),
    };
    apply_image(ledger, ImageEntry::ImageObligation(Box::new(obligation)));
    unit_key
}

/// One attempt of `key`: posted, or left Unresolved; returns its serial.
fn attempt(ledger: &mut LedgerState, key: &UnitKey, msg_id: Option<u64>) -> u64 {
    let serial = ledger.next_serial();
    let prepared = LedgerEntry::Prepared {
        reply_to: None,
        serial,
        unit_key: key.clone(),
        piece_index: 0,
        payload: format!("caption {serial}"),
        anchor_id: ledger.anchor(),
        epoch: 1,
        local_retry: None,
        notice_origin: None,
    };
    ledger.apply_for_test(Utc::now(), prepared);
    let result = match msg_id {
        Some(msg_id) => LedgerEntry::Posted {
            serial,
            msg_id,
            confirmation: None,
        },
        None => LedgerEntry::Unresolved {
            serial,
            reason: "history unreadable".into(),
        },
    };
    ledger.apply_for_test(Utc::now(), result);
    serial
}

fn late_image_after_gc(late_posted: bool) {
    let mut ledger = LedgerState::starting_at_for_test(1 << 22);
    let mut live = ImageTurns::starting_at(source(), 0, 0);
    live.before_offset(100, ledger.tool_images());
    live.observe(&prompt(), Some("u1"), 100);
    live.note_call("c0");
    live.note_call("c1");
    live.before_offset(200, ledger.tool_images());
    live.note_result("c0");
    let first = live.turn_for_image("c0", ledger.tool_images());
    let Some(TurnEdge::Opened {
        turn,
        opener_offset,
    }) = first.open_span
    else {
        panic!("u1's first image opens its span");
    };
    let turn = turn.as_str().to_owned();
    apply_image(&mut ledger, opened(&turn, opener_offset));
    let early = owe(&mut ledger, &first.turn, "c0", "bb", 200);
    attempt(&mut ledger, &early, Some(2 << 22));
    // u1 ends while c1's result is still out; the end reports c1 for its durable attribution.
    live.before_offset(300, ledger.tool_images());
    let edge = live.observe(&RecordFact::Idle(None), None, 300);
    assert_eq!(edge, closed_edge("u1", 300, &["c1"]));
    let call_id = "c1".to_owned();
    let source = source();
    apply_image(
        &mut ledger,
        ImageEntry::ImageCall {
            source,
            call_id,
            turn,
        },
    );
    apply_image(&mut ledger, closed("u1", 300));
    // c1's image arrives after the Closed boundary.
    live.before_offset(350, ledger.tool_images());
    live.note_result("c1");
    let late = live.turn_for_image("c1", ledger.tool_images());
    assert_eq!(
        (late.turn.clone(), late.open_span.clone()),
        (self::turn("u1"), None)
    );
    let key = owe(&mut ledger, &late.turn, "c1", "hh", 350);
    let serial = attempt(&mut ledger, &key, late_posted.then_some(3 << 22));
    assert_eq!(ledger.violation(), None);
    // Everything before 350 is collected; a new writer replays only the late result.
    let mut replay = ImageTurns::starting_at(self::source(), 350, 0);
    replay.before_offset(350, ledger.tool_images());
    let again = replay.turn_for_image("c1", ledger.tool_images());
    assert_eq!(image_native_key(&again.turn, "hh"), key.native_key);
    let steps = ledger.tool_images().open_obligations(&ledger);
    let expected = match late_posted {
        true => Vec::new(),
        false => vec![OpenObligation::Image {
            key,
            step: ImageStep::Waiting(Waiting::Unresolved { serial }),
        }],
    };
    assert_eq!(steps, expected, "no new obligation and no new POST");
}

#[test]
fn late_image_call_turn_survives_closed_opener_gc_and_restart() {
    late_image_after_gc(true);
    late_image_after_gc(false);
}

fn codex_event(kind: &str, turn_id: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn_id}})
}

/// Classifies one raw Codex row and feeds every fact to the tracker.
fn observe_row(turns: &mut ImageTurns, row: &Value, offset: u64) -> Vec<TurnEdge> {
    let facts = classify(ShadowProvider::Codex, row);
    assert!(!facts.is_empty(), "{row}");
    let edges = facts
        .iter()
        .filter_map(|fact| turns.observe(fact, None, offset));
    edges.collect()
}
