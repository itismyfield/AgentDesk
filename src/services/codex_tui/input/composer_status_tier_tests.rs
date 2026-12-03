use super::super::*;

// Post-turn captures whose status row names the service tier `Standard` instead of `Fast off`.
const DELETES_TAIL: &str = include_str!(
    "../../../../tests/fixtures/tui_input/codex-status-standard-tier-deletes-tail.ansi"
);
const WORKED_TAIL: &str = include_str!(
    "../../../../tests/fixtures/tui_input/codex-status-standard-tier-worked-tail.ansi"
);

#[test]
fn standard_tier_status_row_under_dim_composer_is_input_ready() {
    for pane in [DELETES_TAIL, WORKED_TAIL] {
        let (ready, draft, _) = prompt_readiness_from_ansi_pane(pane);
        assert!(ready && !draft, "ready={ready} draft={draft}\n{pane}");
        assert!(submission_readiness_from_ansi_pane(pane).0, "{pane}");
    }
}
