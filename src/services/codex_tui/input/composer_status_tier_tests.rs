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
