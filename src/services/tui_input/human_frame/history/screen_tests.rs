use super::*;

#[test]
fn pending_screen_matches_folded_body_and_ignores_other_providers() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let frame = super::super::idle("ann", "7", "please inspect\nthis body");
    register(
        ("claude", "folded-screen", "folded-row", "7"),
        transcript.path(),
        0,
        &frame,
    )
    .unwrap();
    assert!(screen_pending(
        "folded-screen",
        "[User: ann\n (ID: 7)] please in\nspect this body"
    ));
    assert!(!screen_pending(
        "folded-screen",
        "[User: ann (ID: 7)] another body"
    ));
    assert!(!screen_pending("another-screen", &frame));
    register(
        ("codex", "codex-screen", "codex-screen-row", "7"),
        transcript.path(),
        0,
        &frame,
    )
    .unwrap();
    assert!(!screen_pending("codex-screen", &frame));
}
