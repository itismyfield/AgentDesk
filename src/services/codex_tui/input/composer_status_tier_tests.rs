use super::super::*;

// Post-turn captures whose status row names the service tier `Standard` instead of `Fast off`.
const DELETES_TAIL: &str = include_str!(
    "../../../../tests/fixtures/tui_input/codex-status-standard-tier-deletes-tail.ansi"
);
const WORKED_TAIL: &str = include_str!(
    "../../../../tests/fixtures/tui_input/codex-status-standard-tier-worked-tail.ansi"
);

#[test]
fn standard_tier_and_banner_fixtures_use_synthetic_author_id() {
    const BANNER: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-0.160.0-security-banner.ansi");
    const SYNTHETIC_AUTHOR_ID: &str = "100000000000000002";

    for (fixture, pane, expected_count) in [
        ("security banner", BANNER, 1),
        ("Standard deletes tail", DELETES_TAIL, 2),
        ("Standard worked tail", WORKED_TAIL, 2),
    ] {
        let mut count = 0;
        for author in pane.lines().flat_map(|line| line.split("[User: ").skip(1)) {
            let id = author
                .split_once(")]")
                .and_then(|(author, _)| author.rsplit_once(" (ID: "))
                .map(|(_, id)| id);
            assert!(
                id == Some(SYNTHETIC_AUTHOR_ID),
                "{fixture}: expected the synthetic Discord author ID"
            );
            count += 1;
        }
        assert_eq!(count, expected_count, "{fixture}: Discord author ID count");
    }
}

#[test]
fn standard_tier_status_row_under_dim_composer_is_input_ready() {
    for pane in [DELETES_TAIL, WORKED_TAIL] {
        assert!(
            pane_looks_ready_for_codex_prompt(&strip_ansi_escape_sequences(pane)),
            "{pane}"
        );
        assert!(submission_readiness_from_ansi_pane(pane).0, "{pane}");
    }
}

#[test]
fn shared_codex_screen_keeps_distinct_modal_and_composer_proofs() {
    use crate::services::codex_tui::busy_inject::admit;

    assert!(submission_readiness_from_ansi_pane("› \n\n  Fast off · Standard · Con…").0);
    let footer = "\n\n  gpt-5.4 · Fast off · Context 100% left";
    let draft = format!("\n› sign in to see this plain draft{footer}");
    assert!(pane_shows_codex_interactive_modal(&draft));
    assert!(!submission_modal_in_pane(&draft));
    assert_eq!(admit(&draft, true), Ok(()));

    let menu = format!("Approval required\n› 1. Yes{footer}");
    assert!(submission_modal_in_pane(&menu));
    assert_eq!(
        admit(&menu, true),
        Err(crate::services::codex_tui::busy_inject::Veto::Modal)
    );
}

#[test]
fn codex_history_cannot_authorize_delivery_through_an_approval() {
    use crate::services::codex_tui::busy_inject::{Veto, screen};
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;

    let status = "  gpt-5.4 · Fast off · Context 100% left";
    for (body, verdict, veto) in [
        (
            "› earlier request\n\nApproval required\n1. Yes\n2. No\nEnter to confirm · Esc to cancel",
            PaneVerdict::Modal,
            Some(Veto::Modal),
        ),
        (
            "› earlier request\n\n• Working (esc to interrupt)",
            PaneVerdict::NotReady,
            None,
        ),
        (
            "› earlier request\n output\n  wrapped",
            PaneVerdict::NotReady,
            None,
        ),
        (
            "──────────\n› notes\n\n  Approval required\n  • Working (esc to interrupt)\n──────────",
            PaneVerdict::Ready,
            None,
        ),
    ] {
        let pane = format!("{body}\n\n{status}\n  ← for agents");
        assert_eq!(
            (
                judge_pane(ShadowProvider::Codex, &pane),
                screen::delivery_veto(&pane)
            ),
            (verdict, veto),
            "{body}"
        );
    }
}

#[test]
fn codex_indented_menus_block_delivery_but_numbered_drafts_do_not() {
    use crate::services::codex_tui::busy_inject::{Veto, screen};
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;

    let observed = [
        "Run command?\n› 1. Yes\n  2. No\n  Enter to confirm · Esc to cancel",
        "  Update available · 0.160.0 → 9.9.9\n  Release notes: https://example.test\n› 1. Update now (runs `npm install -g @openai/codex`)\n  2. Skip\n  3. Skip until next version\n  enter continue · esc skip",
        "Select an option\n› 1) Continue\n  2) Cancel\n  Press enter to continue\n",
        "Welcome to Codex\n› 1. Sign in with ChatGPT\n  2. Use an API key",
        "› 1. write notes\n  2. send feedback",
    ]
    .map(|body| {
        let pane = format!("{body}\n\n  gpt-5.4 · Fast off · Context 100% left");
        (
            judge_pane(ShadowProvider::Codex, &pane),
            screen::delivery_veto(&pane),
        )
    });
    let modal = (PaneVerdict::Modal, Some(Veto::Modal));
    assert_eq!(
        observed,
        [modal, modal, modal, modal, (PaneVerdict::Ready, None)]
    );
}

#[test]
fn boxed_composer_keeps_active_and_modal_vetoes() {
    let empty = "╭────────╮\n│ ▌      │\n╰────────╯\nCtrl+J newline";
    let ready = boxed_composer_evidence(empty);
    assert!(ready.boxed && ready.ready);
    assert!(!ready.active && !ready.modal);

    let draft = boxed_composer_evidence(&empty.replace("▌      ", "text▌  "));
    assert!(draft.boxed && draft.ready);
    let active = boxed_composer_evidence(&format!("• Working (esc to interrupt)\n{empty}"));
    assert!(active.boxed && active.active && !active.ready);
    let interrupt_only =
        boxed_composer_evidence(&empty.replace("Ctrl+J newline", "Esc to interrupt"));
    assert!(interrupt_only.boxed && !interrupt_only.ready);
    let modal = boxed_composer_evidence(&format!("{empty} · enter select · esc back"));
    assert!(modal.boxed && modal.modal && !modal.ready);
}

#[test]
fn agent_shortcut_footer_keeps_owned_modal_and_blocking_action_visible() {
    use crate::services::codex_tui::busy_inject::{Veto, screen};

    let status = "  gpt-5.4 · Fast off · Context 100% left";
    for suffix in [
        " · ← for agents",
        " · ← for agents · ? for shortcuts  ⚠ 2 warnings · f2 to view",
        "\n  ← for agents · ? for shortcuts",
        "\n  ← for agents · ? for shortcuts · ⚠ 1 warning · f2 to view",
    ] {
        let footer = format!("{status}{suffix}");
        let idle = format!("\n› \n\n{footer}");
        assert_eq!(screen::delivery_veto(&idle), None, "{suffix}");
        assert!(submission_readiness_from_ansi_pane(&idle).0, "{suffix}");

        let select = format!("Select an option\n1. Continue\nenter to confirm\n› \n\n{footer}");
        assert!(submission_modal_in_pane(&select), "{suffix}");
        assert_eq!(
            screen::delivery_veto(&select),
            Some(Veto::Modal),
            "{suffix}"
        );
        let action = format!("Press enter to confirm or esc to cancel\n\n› \n\n{footer}");
        assert_eq!(
            screen::delivery_veto(&action),
            Some(Veto::Modal),
            "{suffix}"
        );

        let draft = format!("\n› a real draft\n\n{footer}");
        assert_eq!(screen::delivery_veto(&draft), None);
    }
}

#[test]
fn padded_codex_menu_vetoes_submission_without_rescanning_older_output() {
    use crate::services::codex_tui::busy_inject::{Veto, screen};
    let idle = "\n› \n\n  gpt-5.4 · Fast off · Context 100% left";
    let rule = "─".repeat(59);
    let framed =
        format!("{rule}\n› \n{rule}\n  gpt-5.4 · Fast off · Context 100% left\n  ← for agents");
    for menu in [
        "Select an option\n› 1. Continue\n  2. Cancel\nEnter to confirm · Esc to cancel\n",
        "Run command?\n› 1. Yes\n  2. No\n",
        "Press enter to confirm or esc to cancel\n",
    ] {
        let pane = format!("{menu}{idle}");
        assert!(submission_modal_in_pane(&pane), "{menu}");
        assert!(!submission_readiness_from_ansi_pane(&pane).0, "{menu}");
        assert_eq!(screen::delivery_veto(&pane), Some(Veto::Modal), "{menu}");
        assert!(submission_modal_in_pane(&format!("{menu}\n{framed}")));
    }
    let padded = "Run command?\n› 1. Yes\n  2. No\nEnter to confirm · Esc to cancel\n\n\n  gpt-5.4 · Fast off · Context 100% left";
    assert_eq!(screen::delivery_veto(padded), Some(Veto::Modal));
    assert!(!submission_modal_in_pane(&format!(
        "Enter to confirm\n\n{idle}"
    )));
}

#[test]
fn launch_and_submission_use_their_own_evidence_on_the_same_capture() {
    let status = "gpt-5.4 · Fast off · Context 100% left";
    for (capture, launch, submit, display) in [
        (
            String::from("╰────────╯\nCtrl+J newline"),
            true,
            false,
            false,
        ),
        (
            format!("Earlier output says sign in\n\n› draft\n\n{status}"),
            true,
            true,
            true,
        ),
        (
            format!(
                "Approval required\n› 1. Yes\n  2. No\n  Enter to confirm · Esc to cancel\n\n{status}"
            ),
            false,
            false,
            true,
        ),
        (
            format!("──────────\n› draft\n  • Working (esc to interrupt)\n──────────\n{status}"),
            false,
            true,
            false,
        ),
    ] {
        assert_eq!(
            pane_looks_ready_for_codex_prompt(&strip_ansi_escape_sequences(&capture)),
            launch,
            "{capture}"
        );
        assert_eq!(
            submission_readiness_from_ansi_pane(&capture).0,
            submit,
            "{capture}"
        );
        assert_eq!(
            crate::services::codex_tui::busy_inject::screen::read(&capture).modal,
            display,
            "{capture}"
        );
    }
}

#[test]
fn codex_windows_without_a_composer_are_modal_and_live_composers_are_not() {
    use crate::services::codex_tui::busy_inject::{Veto, screen};
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;

    let windows = include_str!("../../../../tests/fixtures/tui_input/codex-0.179.0-windows.txt");
    let quoted = windows.replace("please runcmd", "explain esc to cancel");
    for windows in [windows, quoted.as_str()] {
        let observed: Vec<_> = windows
            .split("=== ")
            .skip(1)
            .map(|window| {
                let (name, pane) = window.split_once('\n').unwrap();
                (
                    name,
                    judge_pane(ShadowProvider::Codex, pane) == PaneVerdict::Modal,
                    screen::delivery_veto(pane),
                    modal::startup_modal(pane).map(|(reason, _)| reason),
                )
            })
            .collect();
        assert_eq!(
            observed,
            [
                ("approval", true, Some(Veto::Modal), None),
                ("trust", true, Some(Veto::Modal), Some("folder trust")),
                ("idle", false, None, None),
                ("busy", false, None, None),
            ]
        );
    }
}
