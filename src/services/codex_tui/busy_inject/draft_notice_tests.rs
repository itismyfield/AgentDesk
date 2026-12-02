use super::draft_may_be_present;

const HINT: &str = "\x1b[2mAsk Codex to do anything\x1b[0m";

fn compact(body: &str, footer: &str) -> String {
    format!("Fixture output\n\n› {body}\n\n  {footer}\n")
}

#[test]
fn dim_suggestions_stay_empty_with_an_opaque_or_not_yet_drawn_footer() {
    for (name, capture) in [
        (
            "footer without context marker",
            compact(HINT, "gpt-5.5 xhigh · /fixture/workspace"),
        ),
        (
            "footer not yet drawn",
            format!("Fixture startup\n\n› {HINT}\n"),
        ),
        (
            "different dim suggestion",
            compact(
                "\x1b[2mUse /skills to list available skills\x1b[0m",
                "opaque footer",
            ),
        ),
        (
            "wrapped dim suggestion",
            compact(
                "\x1b[2mAsk Codex to do\x1b[0m\n  \x1b[2manything\x1b[0m",
                "gpt-5.5 xhigh · /fixture/workspace",
            ),
        ),
        (
            "dim style carried across rows",
            compact(
                "\x1b[2mAsk Codex to do\n  anything\x1b[0m",
                "gpt-5.5 xhigh · /fixture/workspace",
            ),
        ),
    ] {
        assert!(!draft_may_be_present(&capture), "{name}");
    }
}
