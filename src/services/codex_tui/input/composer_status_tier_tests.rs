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
        let (ready, draft, _) = prompt_readiness_from_ansi_pane(pane);
        assert!(ready && !draft, "ready={ready} draft={draft}\n{pane}");
        assert!(submission_readiness_from_ansi_pane(pane).0, "{pane}");
    }
}

#[test]
fn shared_codex_screen_keeps_distinct_modal_and_composer_proofs() {
    use crate::services::codex_tui::busy_inject::{owned_veto, screen};

    assert!(submission_readiness_from_ansi_pane("› \n\n  Fast off · Standard · Con…").0);
    let footer = "\n\n  gpt-5.4 · Fast off · Context 100% left";
    let draft = format!("\n› sign in to see this plain draft{footer}");
    let shallow = prompt_readiness_from_ansi_pane(&draft);
    assert!(shallow.1);
    assert!(pane_shows_codex_interactive_modal(&draft));
    assert!(!submission_modal_in_pane(&draft));
    assert_eq!(owned_veto(&draft), Ok(()));
    assert_eq!(
        active_composer_content_in_pane(&draft),
        ComposerContent::Draft
    );

    let menu = format!("Approval required\n› 1. Yes{footer}");
    assert!(submission_modal_in_pane(&menu));
    assert_eq!(
        owned_veto(&menu),
        Err(crate::services::codex_tui::busy_inject::Veto::Modal)
    );

    let dim = format!("\n› \x1b[2mAsk Codex to do anything\x1b[22m{footer}");
    let tint = format!("\n› \x1b[38;2;2;10;20mAsk Codex to do anything\x1b[0m{footer}");
    for (pane, draft) in [(&dim, false), (&tint, true)] {
        let legacy = prompt_readiness_from_ansi_pane(pane);
        let guarded = submission_readiness_from_ansi_pane(pane);
        assert_eq!((legacy.0, legacy.1), (!draft, draft));
        assert_eq!((guarded.0, guarded.1), (!draft, draft));
        assert_eq!(screen::draft_may_be_present(pane), draft);
        assert_eq!(
            matches!(screen::read(pane).composer, screen::Composer::Text(_)),
            draft
        );
    }

    let wrapped = format!("\n› \x1b[2mfirst line\n  last line\x1b[22m{footer}");
    assert!(submission_readiness_from_ansi_pane(&wrapped).1);
    assert!(!screen::draft_may_be_present(&wrapped));

    let hint = "› \x1b[2mAsk Codex to do anything\x1b[0m";
    let state = composer_content::submission(hint, &strip_ansi_escape_sequences(hint));
    assert!(state.ready && !state.draft && !state.modal && state.body.is_none());
    for (rows, visible) in [(40, true), (41, false)] {
        let pane = format!("\n› draft{}{footer}", "\n  line".repeat(rows));
        assert_eq!(
            matches!(screen::read(&pane).composer, screen::Composer::Text(_)),
            visible
        );
    }
}

#[test]
fn boxed_empty_composer_does_not_prove_draft_active_or_overlay_idle() {
    let empty = "╭────────╮\n│ ▌      │\n╰────────╯\nCtrl+J newline";
    assert_eq!(
        active_composer_content_in_pane(empty),
        ComposerContent::Unread
    );
    let ready = boxed_composer_evidence(empty);
    assert!(ready.boxed && ready.empty_ready);
    assert!(!ready.active && !ready.modal && !ready.draft);

    let draft = boxed_composer_evidence(&empty.replace("▌      ", "text▌  "));
    assert!(draft.boxed && draft.draft && !draft.empty_ready);
    let active = boxed_composer_evidence(&format!("• Working (esc to interrupt)\n{empty}"));
    assert!(active.boxed && active.active && !active.empty_ready);
    let interrupt_only =
        boxed_composer_evidence(&empty.replace("Ctrl+J newline", "Esc to interrupt"));
    assert!(interrupt_only.boxed && !interrupt_only.empty_ready);
    let modal = boxed_composer_evidence(&format!("{empty} · enter select · esc back"));
    assert!(modal.boxed && modal.modal && !modal.empty_ready);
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
        assert_eq!(
            screen::read(&idle).composer,
            screen::Composer::Empty,
            "{suffix}"
        );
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
            screen::read(&action).composer,
            screen::Composer::Empty,
            "{suffix}"
        );
        assert_eq!(
            screen::delivery_veto(&action),
            Some(Veto::Modal),
            "{suffix}"
        );

        let draft = format!("\n› a real draft\n\n{footer}");
        assert_eq!(
            screen::read(&draft).composer,
            screen::Composer::Text("a real draft".into())
        );
        assert_eq!(screen::delivery_veto(&draft), None);
    }
}

#[test]
fn framed_codex_idle_requires_one_empty_prompt_between_matching_rules() {
    use ComposerContent::{Draft, Empty, Unread};
    let rule = "─".repeat(59);
    let hint = "\x1b[0m\x1b[1m›\x1b[0m \x1b[0m\x1b[2mAsk Codex to do anything\x1b[0m";
    let footer = "  GPT-6.3-Astra medium · weekly 75% left · Standard · Cont…";
    let tail = "  ← for agents · ? for shortcuts ⚠ 2 warnings · f2 to view";
    let pane = format!("{rule}\n{hint}\n{rule}\n{footer}\n{tail}");
    let read = active_composer_content_in_pane;
    assert_eq!(read(&pane), Empty);
    assert_eq!(read(&pane.replace(hint, "› ")), Empty);
    assert_eq!(
        read(&pane.replace(hint, "› Ask Codex to do anything")),
        Draft
    );
    assert_eq!(read(&pane.replace(hint, "› work in progress")), Draft);
    assert_eq!(read(&pane.replace(hint, "› draft\ncontinued")), Unread);
    assert_eq!(read(&pane.replace(footer, "plain output")), Unread);
    assert_eq!(read(&pane.replacen(&rule, "────────", 1)), Unread);
    assert_eq!(
        read(&format!("• Working (esc to interrupt)\n{pane}")),
        Unread
    );
    assert_eq!(
        read(&format!("Approval required\n› 1. Yes\n{pane}")),
        Unread
    );
    let confirm = "Press enter to confirm or esc to cancel";
    let answer = "• Users must sign in again after token expiry.\n\n  Worked for 4s • 3:40 AM";
    assert_eq!(
        [
            read(&format!(
                "Run command?\n› 1. Yes\n  2. No\n{confirm}\n{pane}"
            )),
            read(&format!("{confirm}\n\n{pane}")),
            read(&format!("Select an option\n{pane}")),
            read(&format!("› 1. Yes\n  2. No\n{pane}")),
            read(&format!("{answer}\n{pane}")),
            read(&pane.replace(hint, "› sign in to see this plain draft")),
        ],
        [Unread, Unread, Unread, Unread, Empty, Draft]
    );
}

#[cfg(unix)]
#[test]
fn codex_compact_accepts_framed_and_answered_composers_it_reads_as_empty() {
    let rule = "─".repeat(59);
    let hint = "\x1b[0m\x1b[1m›\x1b[0m \x1b[0m\x1b[2mAsk Codex to do anything\x1b[0m";
    let footer = "  GPT-6.3-Astra medium · weekly 75% left · Standard · Cont…";
    let tail = "  ← for agents · ? for shortcuts ⚠ 2 warnings · f2 to view";
    let framed = format!("{rule}\n{hint}\n{rule}\n{footer}\n{tail}");
    let unframed = "› \n\n  gpt-5.4 · Fast off · Context 100% left";
    let answer = "• Users must sign in again after token expiry.\n\n  Worked for 4s • 3:40 AM";
    let shows = compact::composer_matches;
    for idle in [
        framed.clone(),
        format!("{answer}\n{framed}"),
        format!("{answer}\n\n{unframed}"),
    ] {
        assert!(shows(&idle, false), "{idle}");
    }
    for refused in [
        format!("Approval required\n› 1. Yes\n{framed}"),
        format!("Press enter to confirm or esc to cancel\n\n{framed}"),
        framed.replace(hint, "› Ask Codex to do anything"),
        framed.replace(hint, "› draft"),
        format!("• Working (esc to interrupt)\n{framed}"),
    ] {
        assert!(!shows(&refused, false), "{refused}");
    }
    let staged = framed.replace(hint, "› /compact");
    let popup = "› /compact        summarize conversation to prevent hitting the context limit";
    let other = "› /model          choose what model and reasoning effort to use";
    assert!(shows(&format!("{popup}\n{staged}"), true));
    assert!(shows(&format!("{answer}\n\n{popup}\n\n{staged}"), true));
    assert!(!shows(&staged, true));
    assert!(!shows(&format!("{other}\n{staged}"), true));
    let idle = "› \n\n  ? for shortcuts                   100% context left";
    let typed = "› /compact\n\n  100% context left";
    assert!(shows(idle, false));
    assert!(shows(&format!("{popup}\n\n{typed}"), true));
    let wrapped =
        "› /compact        summarize\n  conversation to\n  prevent hitting\n  the context\n  limit";
    let unframed_staged =
        format!("{wrapped}\n\n› /compact\n\n  gpt-5.4 · Fast off · Context 100% left");
    assert!(shows(&unframed_staged, true));
    for (refused, entered) in [
        (
            format!("• Working (esc to interrupt)\n\n{unframed_staged}"),
            true,
        ),
        (
            format!("{popup}\n\n› /compact\n\n  ? for shortcuts  100% context left"),
            true,
        ),
        (
            format!("{popup}\n\n› /compact\n\n  101% context left"),
            true,
        ),
        (format!("{popup}\n\n› /compact\n  100% context left"), true),
        ("› \n\n  100% context left".to_string(), false),
    ] {
        assert!(!shows(&refused, entered), "{refused}");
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
        assert_eq!(
            active_composer_content_in_pane(&format!("{menu}\n{framed}")),
            ComposerContent::Unread,
            "{menu}"
        );
    }
    assert!(!submission_modal_in_pane(&format!(
        "Enter to confirm\n\n{idle}"
    )));
}
