use super::ProviderKind;

#[test]
fn provider_tmux_name_preserves_sanitization_byte_budget_and_thread_suffix() {
    let cases = [
        ("", "AgentDesk-claude-"),
        ("Room:#1/a.b c_가", "AgentDesk-claude-Room--1-a-b-c_가"),
        (
            "01234567890123456789012345678901234567890123456789",
            "AgentDesk-claude-01234567890123456789012345678901234567890123",
        ),
        (
            "01234567890123456789012345678901234567890123456789-t1255500000250000000",
            "AgentDesk-claude-01234567890123456789012-t1255500000250000000",
        ),
        (
            "가나다라마바사아자차카타파하거",
            "AgentDesk-claude-가나다라마바사아자차카타파하",
        ),
        (
            "가나다라마바사아자차카타파하거-t1255500000250000000",
            "AgentDesk-claude-가나다라마바사-t1255500000250000000",
        ),
        (
            "01234567890123456789012345678901234567890123456789-tthread",
            "AgentDesk-claude-01234567890123456789012345678901234567890123",
        ),
    ];
    for (channel, expected) in cases {
        assert_eq!(
            ProviderKind::Claude.build_tmux_session_name(channel),
            expected
        );
    }
    assert_eq!(
        ProviderKind::Codex.build_tmux_session_name("dev-cdx"),
        "AgentDesk-codex-dev-cdx"
    );
    assert_eq!(
        ProviderKind::Antigravity.build_tmux_session_name("dev-ag"),
        "AgentDesk-antigravity-dev-ag"
    );
    let prefix = super::naming::tmux_session_prefix();
    for basis in [
        "dm-123456789012345678",
        "routine-cleanup-worker",
        "lane-t41",
        "AgentDesk-ops",
    ] {
        assert_eq!(
            ProviderKind::Claude.build_tmux_session_name(basis),
            format!("{prefix}-claude-{basis}")
        );
        assert_eq!(
            ProviderKind::Codex.build_tmux_session_name(basis),
            format!("{prefix}-codex-{basis}")
        );
    }
}

#[test]
fn terminal_kinds_round_trip_only_for_terminal_capable_providers() {
    use crate::domain::{runtime_handoff::RuntimeHandoffKind, unit_identity::ShadowProvider};

    for provider in super::provider_catalog()
        .iter()
        .map(|entry| entry.kind().expect("registered provider"))
        .chain([ProviderKind::Unsupported("unregistered".into())])
    {
        let expected = provider.supports_tui_hosting().then_some(&provider);
        let handoff = [RuntimeHandoffKind::ClaudeTui, RuntimeHandoffKind::CodexTui]
            .into_iter()
            .find(|kind| kind.permits(&provider));
        assert_eq!(handoff.is_some(), expected.is_some());
        assert_eq!(handoff.and_then(RuntimeHandoffKind::provider), expected);
        assert_eq!(
            ShadowProvider::parse(provider.as_str()).map(ShadowProvider::provider),
            expected
        );
    }
    assert_eq!(RuntimeHandoffKind::LegacyTmuxWrapper.provider(), None);
}
