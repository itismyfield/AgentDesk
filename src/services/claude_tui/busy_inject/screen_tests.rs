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
    }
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
        screen::read("──────────\n❯text\n──────────").composer,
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
    assert!(!screen::modal(field));
    let draft = field.replacen("❯\u{a0}\x1b[39m", "❯\u{a0}draft\x1b[39m", 1);
    assert_eq!(
        screen::read(&draft).composer,
        Composer::Text(vec!["draft".into()])
    );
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
    }
}

#[test]
fn claude_slash_windows_are_modal_and_live_composers_are_not() {
    use crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal;
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;
    let windows = include_str!("../../../../tests/fixtures/tui_input/claude-2.1.354-windows.txt");
    let quoted = windows.replace("❯ hello", "❯ esc to close");
    for windows in [windows, quoted.as_str()] {
        let mut wrong = Vec::new();
        let mut seen = 0;
        for window in windows.split("=== ").skip(1) {
            let (name, pane) = window.split_once('\n').unwrap();
            let observed = [
                screen::modal(pane),
                screen::focus_modal(pane),
                screen::ModalScan::Clear.blocked(pane),
                tmux_capture_indicates_claude_tui_interactive_modal(pane),
                judge_pane(ShadowProvider::Claude, pane) == PaneVerdict::Modal,
            ];
            if observed != [!matches!(name, "idle" | "busy"); 5] {
                wrong.push((name, observed));
            }
            seen += 1;
        }
        assert_eq!((seen, wrong), (12, vec![]));
    }
}

#[test]
fn claude_narrow_windows_and_named_composers_from_real_captures() {
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;
    use std::collections::BTreeMap;
    let windows =
        include_str!("../../../../tests/fixtures/tui_input/claude-2.1.357-narrow-windows.txt");
    let mut panes = BTreeMap::new();
    for entry in windows.strip_prefix("=== ").unwrap().split("=== ") {
        let (name, pane) = entry.split_once('\n').unwrap();
        assert!(panes.insert(name, pane).is_none(), "duplicate: {name}");
    }
    assert_eq!(panes.len(), 50);
    let capture = |name: &str| {
        panes
            .get(name)
            .copied()
            .unwrap_or_else(|| panic!("missing: {name}"))
    };
    let verdict = |name: &str, pane: &str, active: bool| {
        let raw = screen::controls(pane);
        let measured = screen::ModalScan::Submit.measured_controls(pane);
        assert_eq!(
            [
                screen::modal(pane),
                screen::focus_modal(pane),
                screen::ModalScan::Clear.blocked(pane),
                raw.selector,
                raw.modal,
                measured.selector,
                measured.modal,
                judge_pane(ShadowProvider::Claude, pane) == PaneVerdict::Modal,
            ],
            [active; 8],
            "{name}"
        );
        measured.matched_line
    };
    let live = |name: &str, body: Option<&str>| {
        let pane = capture(name);
        assert_eq!(verdict(name, pane, false), None, "{name}");
        assert_eq!(
            screen::read(pane).composer,
            body.map_or(Composer::Empty, |s| Composer::Text(vec![s.to_owned()])),
            "{name}"
        );
        assert_eq!(screen::typed_body(pane).as_deref(), body, "{name}");
    };
    for width in [43, 60, 76] {
        for kind in [
            "help",
            "hooks",
            "mcp",
            "memory",
            "permissions",
            "plugin",
            "resume",
            "rewind",
            "skills",
            "status",
            "tasks",
            "usage",
        ] {
            let name = format!("w{width}-{kind}");
            let matched = match (width, kind) {
                (_, "memory") | (76, "plugin") => "Enter to select",
                (_, "rewind") => "Esc to cancel",
                _ => "Overlay panel",
            };
            assert_eq!(
                verdict(&name, capture(&name), true),
                Some(matched),
                "{name}"
            );
        }
        for kind in ["idle", "agents", "context"] {
            live(&format!("w{width}-{kind}"), None);
        }
    }
    for (name, body) in [
        ("nm-idle", None),
        ("nm43-idle", None),
        ("nm-typed", Some("붙여 둔 글입니다")),
        ("nm43-typed", Some("붙여 둔 글입니다")),
        ("stop-nm", Some("하나부터 스물까지 한 줄에 하나씩 세어 줘")),
    ] {
        live(name, body);
    }
    let pane = capture("w43-idle");
    let bar = "▔".repeat(43);
    assert_eq!(
        verdict("bar < bottom", &format!("{bar}\n{pane}"), false),
        None
    );
    assert_eq!(
        verdict("bottom < bar", &format!("{pane}{bar}\n"), true),
        Some("Overlay panel")
    );
}
