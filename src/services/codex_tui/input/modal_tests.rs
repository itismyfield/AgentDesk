use super::*;

const STATUS: &str = "gpt-5.4 · Fast off · Context 100% left";

#[test]
fn historical_prose_is_broad_display_evidence_not_delivery_evidence() {
    let rows = [
        "Earlier output mentioned Sign in to Codex as an example.",
        "",
        "› draft",
        "",
        STATUS,
    ];
    let judge = ModalJudge::new(&rows);
    assert!(judge.display());
    assert!(!judge.ready_header());
    assert!(!judge.guarded(Some(2)));
    assert!(!judge.owned_overlay(true));

    let rows = ["Approval required", "› 1. Allow", "  2. Deny", STATUS];
    let judge = ModalJudge::new(&rows);
    assert!(judge.display());
    assert!(judge.ready_header());
    assert!(judge.guarded(Some(1)));
}

#[test]
fn broad_scan_stops_after_fourteen_nonempty_rows() {
    for (filler, expected) in [(13, true), (14, false)] {
        let pane = format!("Sign in\n{}", "\nbody\n".repeat(filler));
        let rows: Vec<_> = pane.lines().collect();
        assert_eq!(pane_shows_codex_interactive_modal(&pane), expected);
        assert_eq!(ModalJudge::new(&rows).display(), expected);
    }
}

#[test]
fn overlay_variants_do_not_change_display_or_completion_scopes() {
    let rows = ["› /compact", "", "› /compact", STATUS];
    let completion = ModalJudge::new(&rows);
    assert!(completion.owned_overlay(true));
    assert!(!completion.owned_overlay(false));
    assert!(!completion.display());

    let rows = [
        "enter select · esc back",
        "  ← for agents · ? for shortcuts",
    ];
    let footer = ModalJudge::new(&rows);
    assert!(footer.display());
    assert!(footer.owned_overlay(true));
    assert!(footer.owned_overlay(false));

    let rows = [
        "Press a number to choose · esc to dismiss ·",
        "type to continue",
        "› draft",
        STATUS,
    ];
    let banner = ModalJudge::new(&rows);
    assert!(banner.dismissible_banner());
    assert!(banner.action_banner_above(2));
    assert!(!banner.display());
    assert!(!banner.owned_overlay(true));
}

#[test]
fn startup_requires_selected_numbered_menu_in_last_forty_physical_rows() {
    let menu =
        "Update available\n\x1b[32m❯\x1b[0m 1. Update now (runs npm install)\n2. Skip for now";
    assert_eq!(
        startup_modal(menu).map(|(reason, _)| reason),
        Some("update")
    );
    assert!(startup_modal(&menu.replace("1.", "1)")).is_none());
    assert!(startup_modal(&format!("{menu}{}", "\n".repeat(39))).is_none());
    assert!(startup_modal(&format!("{menu}\n> draft")).is_none());
    assert!(startup_modal("Update available in the other window").is_none());
}
