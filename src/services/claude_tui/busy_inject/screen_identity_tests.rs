use super::*;
use crate::services::claude_tui::composer_lock::DraftSighting;
use crate::services::tui_input::human_frame::{history, idle};

fn capture(frame: &str) -> String {
    format!(
        "⏺ Working.\n\n────────────────────────\n❯ {}\n────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)",
        frame.replace('\n', "\n  ")
    )
}

#[test]
fn injected_nonce_residue_is_never_classified_as_a_persons_draft() {
    for frame in [
        "[User: ann (ID: 7) · 📱 v1 mode=inject source=discord:1:2 · 1234abcd]\npending body",
        "[📱 discord:1:2 · 7 · 1234abcd]\npending body",
    ] {
        let shown = capture(&frame);
        assert_eq!(composer_owner(&shown), ComposerOwner::Unread, "{frame}");
        assert_eq!(draft_sighting(&shown), DraftSighting::Unsettled, "{frame}");
    }
}

