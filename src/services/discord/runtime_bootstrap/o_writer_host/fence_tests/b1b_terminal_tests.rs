//! Native output fixtures carry the identities the real O deriver requires.

use super::*;
use crate::services::tui_o::shadow::identity::{RecordFact, classify};
use std::io::Write;

fn rows(turn: &str, text: &str) -> [serde_json::Value; 4] {
    let message = format!("{turn}-{:x}", Sha256::digest(text.as_bytes()));
    [
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "id":message,"content":[{"type":"output_text","text":text}]}}),
        json!({"type":"event_msg","payload":{"type":"composer_ready","turn_id":turn}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,"last_agent_message":text}}),
    ]
}

pub(in crate::services::discord::runtime_bootstrap::o_writer_host) fn terminal(
    path: &Path,
    turn: &str,
    text: &str,
) {
    let rows = rows(turn, text);
    let message = format!("{turn}-{:x}", Sha256::digest(text.as_bytes()));
    let facts: Vec<_> = rows
        .iter()
        .flat_map(|row| classify(ShadowProvider::Codex, row))
        .collect();
    assert!(
        !facts
            .iter()
            .any(|fact| matches!(fact, RecordFact::Blocked(_)))
    );
    assert!(
        facts
            .iter()
            .any(|fact| matches!(fact, RecordFact::TurnStart(Some(id)) if id == turn))
    );
    assert!(
        facts
            .iter()
            .any(|fact| matches!(fact, RecordFact::Unit(id, _, _) if id == &message))
    );
    for fact in &facts {
        if let RecordFact::Unit(_, _, content) = fact {
            let plan = crate::services::tui_o::shadow::unit_plan::plan(content).unwrap();
            assert!(
                matches!(plan, crate::services::tui_o::shadow::unit_plan::UnitPlan::Pieces(ref pieces) if !pieces.is_empty())
            );
        }
    }
    let mut output = fs::OpenOptions::new().append(true).open(path).unwrap();
    for row in rows {
        writeln!(output, "{row}").unwrap();
    }
    output.flush().unwrap();
    assert_eq!(
        crate::services::codex_tui::rollout_tail::observe_rollout_turn_state(path),
        crate::services::tui_turn_state::TuiTurnState::Idle,
    );
}
