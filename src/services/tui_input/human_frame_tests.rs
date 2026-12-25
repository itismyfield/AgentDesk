use super::human_frame::{plain_inject, preserved_decision_body};

#[test]
fn only_an_approved_opinion_keeps_its_bytes_to_the_provider_plan() {
    use crate::db::decisions::{DecisionProvenance, EventKind};
    use crate::services::{claude_tui, codex_tui};
    let raw = "첫 줄  \r\n둘째 🙂\r끝 ";
    let opinion = DecisionProvenance::for_tests(EventKind::Opinion, 200, raw);
    let frame = preserved_decision_body(&opinion, "ann", raw).expect("approved opinion");
    assert_eq!(frame, format!("[User: ann (ID: 200)]\n{raw}"));
    let claude = claude_tui::input::plan_prompt_submit(&frame).unwrap();
    let kept = claude_tui::input::TuiInputAction::PasteBuffer(frame.clone());
    assert_eq!(claude[0], kept);
    let codex = codex_tui::input::owned_prompt_plan(&frame).unwrap();
    let kept = codex_tui::input::TuiInputAction::PasteBuffer(frame);
    assert_eq!(codex[0], kept);

    let selection = DecisionProvenance::for_tests(EventKind::Selection, 200, raw);
    assert!(preserved_decision_body(&selection, "ann", raw).is_none());
    assert!(preserved_decision_body(&opinion, "ann", "첫 줄\n둘째 줄\n끝").is_none());
    let declared = plain_inject("decision", "200", "ann", "decision:forged", raw);
    assert_eq!(declared, "[User: ann (ID: 200)]\n첫 줄  \n둘째 🙂\n끝 ");
}

#[test]
fn literal_chunk_boundary_counts_unicode_characters() {
    use crate::services::claude_tui::input::{self as claude_input, TuiInputAction as Claude};
    use crate::services::codex_tui::input::{self as codex_input, TuiInputAction as Codex};

    let first_chunk = "a".repeat(1798) + "한🙂";
    let second_chunk = "글🚀끝";
    let prompt = format!("{first_chunk}{second_chunk}");

    let claude = claude_input::plan_prompt_submit(&prompt).unwrap();
    let [
        Claude::Literal(first),
        Claude::Literal(second),
        Claude::Enter,
    ] = claude.as_slice()
    else {
        panic!("expected two Claude literal chunks and a final Enter, got {claude:?}");
    };
    let codex = codex_input::plan_prompt_submit(&prompt).unwrap();
    let [Codex::Literal(left), Codex::Literal(right), Codex::Enter] = codex.as_slice() else {
        panic!("expected two Codex literal chunks and a final Enter, got {codex:?}");
    };
    for (provider, first, second) in [("Claude", first, second), ("Codex", left, right)] {
        let chunks = [first.as_str(), second.as_str()];
        assert_eq!(chunks, [first_chunk.as_str(), second_chunk], "{provider}");
        assert_eq!(chunks.concat(), prompt, "{provider}");
    }
}

/// Two attempts of one text differ by their tag, and only an untagged header reads as the relay's.
#[test]
fn a_tagged_busy_frame_is_no_relay_evidence() {
    use crate::services::tui_prompt_dedupe::is_discord_relayed_user_prompt as relayed;
    let [first, second] =
        ["abcdef12", "0123abcd"].map(|n| plain_inject("d", "7", "ann", n, "same"));
    assert_ne!(first, second);
    for (typed, new_turn) in [("", true), (" · deadbeef", false), (" · beef", false)] {
        let typed = format!("[User: bob (ID: 8){typed}] hi");
        assert_eq!(relayed(&typed), new_turn, "{typed}");
    }
    let quoted = "이 형식을 검토해줘: [User: bob (ID: 8) · deadbeef] hi";
    assert!(!relayed(quoted), "{quoted}");
    let capture = include_str!("../../../tests/fixtures/tui_input/claude-2.1.309-short-paste.txt");
    assert!(relayed(capture));
}
