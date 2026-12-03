use super::frame;

#[test]
fn human_frames_match_transcript_line_breaks() {
    use super::exact_receipt;
    use crate::services::codex_tui::input::{TuiInputAction, owned_prompt_plan};
    use crate::services::tui_input::human_frame::idle;

    for (body, suffix, matches) in [
        ("first\nsecond\u{2028}third", "\nfirst\nsecond\nthird", true),
        ("first\u{2029}second", "\nfirst\nsecond", true),
        ("first\r\nsecond", "\nfirst\nsecond", true),
        ("first\rsecond", "\nfirst\nsecond", true),
        ("\u{2028}first", "\n\nfirst", true),
        ("\u{2028}first\nsecond", "\n\nfirst\nsecond", true),
        ("first\nsecond", "\nfirst\nsecond", true),
        ("ordinary", " ordinary", true),
        ("ordinary", " other text", false),
    ] {
        for (tag, sent) in [
            ("", idle("ann", "720205", body)),
            (
                " · ca720251",
                frame("discord", "720205", "ann", "ca720251", body),
            ),
        ] {
            let recorded = format!("[User: ann (ID: 720205){tag}]{suffix}");
            let paste =
                format!("<pasted_content id=\"a012\">\n{recorded}\n</pasted_content id=\"a012\">");
            let folded_paste = format!("\n\n{paste}\n");
            for receipt in [&recorded, &paste, &folded_paste] {
                assert_eq!(
                    exact_receipt(receipt, &sent),
                    matches,
                    "{body:?} in {receipt:?}"
                );
            }
            if matches {
                assert_eq!(
                    owned_prompt_plan(&sent).unwrap(),
                    [TuiInputAction::PasteBuffer(recorded), TuiInputAction::Enter],
                );
            }
        }
    }
}
