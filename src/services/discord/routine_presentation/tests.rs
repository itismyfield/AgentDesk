use super::*;

#[test]
fn i8117_policy_and_exact_terminal_negative_matrix() {
    for (provider, source, process, c1) in [
        (ProviderKind::Claude, Some("routine"), true, true),
        (ProviderKind::Claude, Some("routine"), false, false),
        (ProviderKind::Claude, Some("api"), true, false),
        (ProviderKind::Claude, Some("scheduled_message"), true, false),
        (ProviderKind::Claude, None, true, false),
        (ProviderKind::Codex, Some("routine"), true, false),
        (ProviderKind::Antigravity, Some("routine"), true, false),
    ] {
        let mut policy = RoutinePresentation::at_start(&provider, source, process);
        assert_eq!(policy.holds_body(), c1);
        policy.observe_terminal(" NO_reply \n");
        assert_eq!(
            policy.terminal_presentation(),
            if c1 {
                TerminalPresentation::NoVisibleResult
            } else {
                TerminalPresentation::Full
            }
        );
    }
    for result in [
        "NO_REPLY を引用",
        "normal NO_REPLY",
        "",
        "normal\nNO_REPLY",
        "[tool] NO_REPLY",
    ] {
        let mut policy =
            RoutinePresentation::at_start(&ProviderKind::Claude, Some("routine"), true);
        assert_eq!(policy.terminal_presentation(), TerminalPresentation::Full);
        policy.observe_terminal(result);
        assert_eq!(
            policy.terminal_presentation(),
            TerminalPresentation::Full,
            "{result:?}"
        );
    }
    for result in ["NO_REPLY NO_REPLY", "NO_REPLY\nno_reply"] {
        let mut policy =
            RoutinePresentation::at_start(&ProviderKind::Claude, Some("routine"), true);
        policy.observe_terminal(result);
        assert_eq!(
            policy.terminal_presentation(),
            TerminalPresentation::NoVisibleResult,
            "{result:?}"
        );
    }
    let mut duplicate = RoutinePresentation::at_start(&ProviderKind::Claude, Some("routine"), true);
    duplicate.observe_terminal("NO_REPLY");
    duplicate.observe_terminal("NO_REPLY");
    assert_eq!(
        duplicate.terminal_presentation(),
        TerminalPresentation::Full
    );
}

#[test]
fn i8216_final_only_needs_an_explicit_routine_thread() {
    for (source, explicit, final_only) in [
        (Some("routine"), true, true),
        (Some("routine"), false, false),
        (None, true, false),
        (Some("api"), true, false),
    ] {
        let mut policy = RoutinePresentation::at_start(&ProviderKind::Codex, source, true)
            .show_final_only(&ProviderKind::Codex, explicit);
        policy.observe_message("진행");
        policy.observe_message("\n\n최종");
        policy.observe_terminal("진행\n\n최종");
        assert_eq!(policy.holds_body(), final_only);
        let expected = if final_only {
            "최종"
        } else {
            "진행\n\n최종"
        };
        assert_eq!(policy.final_body("진행\n\n최종"), expected);
    }
}

#[test]
fn i8216_claude_terminal_result_outranks_an_earlier_message() {
    let mut policy = RoutinePresentation::at_start(&ProviderKind::Claude, Some("routine"), true)
        .show_final_only(&ProviderKind::Claude, true);
    policy.observe_message("보고");
    policy.observe_terminal("NO_REPLY");
    assert_eq!(
        policy.terminal_presentation(),
        TerminalPresentation::NoVisibleResult
    );
    assert_eq!(policy.result_status(), NO_REPLY_RESULT_STATUS);
}
