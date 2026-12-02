use super::NativeTurn;
use super::turns::ImageTurns;
use crate::services::tui_o::shadow::{SourceId, identity::RecordFact};
use crate::services::tui_o::store::ledger::LedgerState;

#[test]
fn prompt_inside_open_turn_never_reopens() {
    let source = SourceId {
        session_id: "session".into(),
        path: "transcript.jsonl".into(),
        dev: 3,
        ino: 4,
    };
    let mut turns = ImageTurns::starting_at(source, 0, 0);
    let prompt = RecordFact::Prompt(true, "read the image".into());
    turns.observe(&prompt, Some("u1"), 0);
    turns.observe(&prompt, Some("u2"), 40);
    let ledger = LedgerState::default();
    let image = turns.turn_for_image("call-1", ledger.tool_images());
    assert_eq!(image.turn, NativeTurn::new("u1"));
}
