use super::screen::{self, Composer};

fn boxed(body: &str, footer: &str) -> String {
    format!(
        "\n{}\n{body}\n{}\n{footer}\n",
        "─".repeat(46),
        "─".repeat(46)
    )
}

#[test]
fn measured_interrupt_footers_share_the_existing_layout_reader() {
    let streaming = include_str!("../../../../tests/fixtures/tui_input/claude-2.1.311-c2-busy.txt");
    let shell = include_str!("../../../../tests/fixtures/tui_input/claude-2.1.311-b2-busy.txt");
    for capture in [streaming, shell] {
        assert_eq!(screen::read(capture).footer, screen::Footer::Normal);
    }
    for footer in [
        "  ⏵⏵ bypass permissions on (shift+tab to cycle)",
        "  ⏵⏵ bypass permissions on · 1 shell, 4 monitors",
        "  ⏵⏵ bypass permissions on (shift+tab to cycle) · esc to interrupt",
        "  ⏵⏵ bypass permissions on · 2 shells · esc to interrupt · ↓ to manage",
    ] {
        assert_eq!(
            screen::read(&boxed("❯ ", footer)).footer,
            screen::Footer::Normal,
            "{footer}"
        );
    }
    for footer in [
        "  ⏵⏵ bypass permissions on · 1 shell, 1",
        "  ⏵⏵ bypass permissions on · 0 shells · esc to interrupt",
        "  ⏵⏵ bypass permissions on · esc to interrupt in prose",
        "  ⏵⏵ bypass permissions on · esc to interrupt · unknown",
    ] {
        assert_eq!(
            screen::read(&boxed("❯ ", footer)).footer,
            screen::Footer::Unknown,
            "{footer}"
        );
        // The box is read, but an unmeasured footer never vouches for the stash row above it.
        let draft = screen::read(&boxed("❯ draft", footer));
        assert_eq!(draft.composer, Composer::Text(vec!["draft".into()]));
        assert_eq!(draft.stash, screen::Stash::Unknown, "{footer}");
    }
}

/// An effort row whose glyph was never measured leaves the stash unread, so no C-s parks a draft.
#[test]
fn an_unmeasured_effort_row_never_proves_a_parkable_draft() {
    let footer = "  ⏵⏵ bypass permissions on (shift+tab to cycle)";
    let capture = format!("{:>44}{}", "◆ medium · /effort", boxed("❯ draft", footer));
    assert_eq!(screen::read(&capture).stash, screen::Stash::Unknown);
    assert!(!screen::parkable(&capture));
    assert_ne!(
        super::ownership::draft_sighting(&capture),
        crate::services::claude_tui::composer_lock::DraftSighting::PersonDraft
    );
}

/// A stash marker quoted in scrollback is no stash: only one beside the box makes text a draft.
#[test]
fn a_stash_marker_in_scrollback_leaves_an_unread_box_unread() {
    use super::ownership::{ComposerOwner, composer_owner};
    let footer = "  ⏵⏵ bypass permissions on · 1 shell, 1";
    let box_ = boxed("❯ draft", footer);
    let quoted = format!("설명: \u{203a} stashed (ctrl+s to restore)\n\nearlier output{box_}");
    assert_eq!(composer_owner(&quoted), ComposerOwner::Unread);
    let stashed = format!("earlier output{box_}  \u{203a} stashed (ctrl+s to restore)\n");
    assert_eq!(composer_owner(&stashed), ComposerOwner::Person);
}

#[test]
fn focus_keeps_permission_controls_beyond_the_adjacent_submit_chrome() {
    use crate::services::claude_tui::readiness::idle::focus_modal;
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;
    let check = |capture: &str, adjacent: bool, focus: bool| {
        let modal = judge_pane(ShadowProvider::Claude, capture) == PaneVerdict::Modal;
        assert_eq!(modal, adjacent, "{capture:?}");
        assert_eq!(focus_modal(capture), focus, "{capture:?}");
        assert_eq!(screen::modal(capture), adjacent || focus, "{capture:?}");
    };
    let draft = boxed("❯ \x1b[36mEnter to confirm\x1b[0m", "");
    check(&draft, false, false);
    check(&format!("Allow or Deny\n{draft}"), false, true);
    check(&format!("Esc to cancel{draft}"), true, true);
    let empty = boxed("❯ ", "");
    let permission = "Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";
    let leftover = boxed("❯ [User: a] pending", "");
    for panel in [
        permission,
        "Allow or Deny",
        "Effort\n\n←/→ to adjust",
        "Effort\n← / → to adjust   Enter to confirm",
    ] {
        check(&format!("{panel}\n{empty}"), false, true);
        let active = format!("✻ Baked for 2s\n{panel}\n{leftover}");
        check(&active, false, true);
        assert!(screen::ModalScan::Clear.blocked(&active));
    }
    for field in [&empty, &draft] {
        check(
            &format!("{permission}\n✻ Baked for 2s\n{field}"),
            false,
            false,
        );
    }
    for done in [
        "✻ Cogitated for 42s · done 7:49 AM",
        "✻ Worked for 2m 10s · done 5:19 PM · 1 shell",
    ] {
        let history = format!(
            "The allow and deny rules differ.\nEsc to cancel\n{done}\n● high · /effort\n→ adjust\n✔ Update installed · Restart to update\n✳ Architecting… (12s · esc to interrupt)\n1 background task · ↓ to manage"
        );
        for field in ["", &leftover, &empty] {
            let pane = format!("{history}{field}");
            check(&pane, false, false);
            assert!(!screen::ModalScan::Clear.blocked(&pane), "{pane}");
        }
        let covered = format!("{permission}\n{done}\n{leftover}");
        check(&covered, false, false);
        assert!(screen::ModalScan::Clear.blocked(&covered));
    }
    check(&boxed("❯ [Image #1] Esc to cancel", ""), false, true);
    check("❯ Enter to confirm", true, true);
    check("❯Enter to confirm\n─", false, true);
    check("  ❯ Enter to confirm\n  ──────────", false, true);
    assert_eq!(screen::submission("❯text\n─").rows(), Some(vec!["text"]));
    assert!(screen::submission("  ❯ text\n──────────").rows().is_none());
    assert!(screen::submission("❯ text\n  ──────────").rows().is_none());
    assert_eq!(
        screen::input_box("──────────\n❯text\n──────────"),
        Composer::Unknown
    );
    for (padding, visible) in [(34, true), (35, false)] {
        let pane = format!("Effort\n{}← to adjust", "line\n\n".repeat(padding));
        let controls = screen::controls(&pane);
        assert_eq!((controls.selector, controls.modal), (visible, visible));
    }
}

#[test]
fn agent_list_under_a_cut_footer_keeps_the_live_box_read() {
    let field =
        include_str!("../../../../tests/fixtures/claude_tui/subagent-list-cut-footer-empty.ansi");
    assert_eq!(screen::read(field).composer, Composer::Empty);
    assert_eq!(screen::read(field).footer, screen::Footer::Unknown);
    assert_eq!(screen::input_box(field), Composer::Empty);
    assert!(!super::ownership::draft_unproven(field));
    assert!(!screen::parkable(field));
    assert!(!screen::modal(field));
    let draft = field.replacen("❯\u{a0}\x1b[39m", "❯\u{a0}draft\x1b[39m", 1);
    assert_eq!(
        screen::read(&draft).composer,
        Composer::Text(vec!["draft".into()])
    );
    assert!(super::ownership::draft_unproven(&draft));
    assert!(screen::parkable(&draft));
    // Below the footer a prompt, a box edge, a second footer or flush prose is no agent list.
    for tail in [
        "  ❯ 1. Yes",
        "  ──────────────",
        "  ⏵⏵ bypass permissions on",
        "  paste again to expand",
        "Do you want to proceed?",
    ] {
        let capture = format!("{field}{tail}\n");
        assert_eq!(screen::read(&capture).composer, Composer::Unknown, "{tail}");
        assert!(super::ownership::draft_unproven(&capture), "{tail}");
    }
}
