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
        let handoff = provider.terminal_kind();
        assert_eq!(handoff.is_some(), expected.is_some());
        assert_eq!(handoff.and_then(RuntimeHandoffKind::provider), expected);
        assert_eq!(
            ShadowProvider::parse(provider.as_str()).map(ShadowProvider::provider),
            expected
        );
    }
    for (raw, expected) in [
        (" Claude  ", Some(ShadowProvider::Claude)),
        ("cOdEx", Some(ShadowProvider::Codex)),
        ("antigravity", None),
        (" AGY ", None),
        ("claude-code", None),
        ("", None),
        ("other", None),
    ] {
        let handoff = ProviderKind::from_str(raw).and_then(|p| p.terminal_kind());
        assert_eq!(
            handoff.and_then(RuntimeHandoffKind::shadow_provider),
            expected,
            "{raw}"
        );
        assert_eq!(
            expected.and_then(|p| p.provider().terminal_kind()),
            handoff,
            "{raw}"
        );
    }
    for raw in super::retired_provider_ids() {
        assert!(ProviderKind::from_str(raw).is_none());
    }
    assert_eq!(
        RuntimeHandoffKind::LegacyTmuxWrapper.shadow_provider(),
        None
    );
    assert_eq!(RuntimeHandoffKind::LegacyTmuxWrapper.provider(), None);
    for (provider, expected) in [
        (ProviderKind::Claude, false),
        (ProviderKind::Codex, false),
        (ProviderKind::Antigravity, true),
        (ProviderKind::Unsupported("antigravity".into()), false),
    ] {
        assert_eq!(provider.stream_only(), expected);
    }
    assert!(ProviderKind::stream_only_canonical_id("antigravity"));
    for id in ["agy", "Antigravity", " antigravity ", "unknown", ""] {
        assert!(!ProviderKind::stream_only_canonical_id(id));
    }
    for id in ["claude", "codex"] {
        assert!(ProviderKind::supports_tui_hosting_canonical_id(id), "{id}");
    }
    for id in ["antigravity", "Claude", " claude ", "agy", "unknown", ""] {
        assert!(!ProviderKind::supports_tui_hosting_canonical_id(id), "{id}");
    }
}

#[test]
fn catalog_preserves_provider_labels_model_choices_and_credential_names() {
    let expected = [
        (
            ProviderKind::Claude,
            (
                "기본값, 추천 Claude 모델, 직접 입력한 모델 이름",
                &[][..],
                None,
                0xD97706,
                "claude",
                &["ANTHROPIC_API_KEY"][..],
                "Claude",
                true,
            ),
        ),
        (
            ProviderKind::Codex,
            (
                "기본값, 이 컴퓨터의 Codex 목록, 직접 입력한 모델 이름",
                &[
                    ("gpt-5-codex", "gpt-5-codex"),
                    ("o3", "o3"),
                    ("o4-mini", "o4-mini"),
                ][..],
                Some("Codex 채널에 없는 것: 자리를 비운 사이 요약, 예약 글 안내"),
                0x10B981,
                "codex",
                &["OPENAI_API_KEY"][..],
                "Codex",
                true,
            ),
        ),
        (
            ProviderKind::Antigravity,
            (
                "기본값, 최근 agy 모델 목록, 직접 입력한 모델 이름",
                &[][..],
                Some(
                    "Antigravity 채널 미지원: 빠른 모드, 하위 에이전트 카드, 백그라운드 작업 완료 카드(종료까지 턴 유지), 부재중 요약, 예약 글 안내, 터미널 직접 입력, 읽기 도구 전용 채널",
                ),
                0x7C3AED,
                "agy",
                &["NVIDIA_API_KEY"][..],
                "agy",
                false,
            ),
        ),
    ];
    for (provider, values) in expected {
        let entry = provider.descriptor().unwrap();
        assert_eq!(
            (
                entry.model_hint,
                entry.model_aliases,
                entry.help_limits,
                entry.card_color,
                entry.capabilities.binary_name,
                entry.credential_env_keys,
                entry.short_name,
                entry.session_features.fast.is_ok()
            ),
            values
        );
        assert_eq!(
            ProviderKind::canonical_short_name(provider.as_str()),
            Some(entry.short_name)
        );
    }
    for name in ["unknown", "CLAUDE", " codex ", "agy"] {
        assert_eq!(ProviderKind::canonical_short_name(name), None);
    }
    assert_eq!(super::default_channel_provider(), ProviderKind::Claude);
    assert_eq!(
        super::curated_model_aliases_for_source(super::ModelCatalogSource::CuratedAndGatewayCache)
            .len(),
        8
    );
    assert!(
        super::curated_model_aliases_for_source(super::ModelCatalogSource::LocalModelsCache)
            .is_empty()
    );
    assert_eq!(
        super::provider_auth_check_argv("claude"),
        Some(super::CLAUDE_AUTH_CHECK)
    );
    assert_eq!(
        super::provider_auth_check_argv("codex"),
        Some(super::CODEX_AUTH_CHECK)
    );
    assert_eq!(
        super::provider_auth_check_argv("agy"),
        Some(&["agy", "login", "--status"][..])
    );
    assert_eq!(super::provider_auth_check_argv("unknown"), None);
    assert_eq!(ProviderKind::Claude.doctor_check_id(), "provider_claude");
    assert_eq!(ProviderKind::Codex.doctor_check_id(), "provider_codex");
    assert_eq!(
        ProviderKind::Antigravity.doctor_check_id(),
        "provider_antigravity"
    );
    assert_eq!(
        ProviderKind::Unsupported("claude".into()).doctor_check_id(),
        "provider_unsupported"
    );
}
