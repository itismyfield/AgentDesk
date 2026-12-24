use super::*;

fn catalog(provider: &str) -> HashMap<String, ProviderAuthProfileDef> {
    ["a", "b", "c"]
        .into_iter()
        .map(|id| {
            (
                id.into(),
                ProviderAuthProfileDef {
                    provider: provider.into(),
                    ..ProviderAuthProfileDef::default()
                },
            )
        })
        .collect()
}

#[test]
fn every_isolated_provider_works_without_configuration() {
    for id in super::super::EXTRA_ACCOUNT_PROVIDER_IDS {
        let provider = intern_provider(id).unwrap();
        let mut catalog = catalog(id);
        catalog.insert(
            "foreign".into(),
            ProviderAuthProfileDef {
                provider: "gemini".into(),
                ..Default::default()
            },
        );
        assert_eq!(
            FallbackPolicy::default().candidates(&provider, "b", &catalog),
            ["b", "a", "c"]
        );
        assert_eq!(
            FallbackPolicy::default().candidates(&provider, "default", &catalog),
            ["default", "a", "b", "c"]
        );
    }
}

#[test]
fn explicit_fallback_then_priority_then_remainder_are_deduplicated() {
    let mut policy = FallbackPolicy {
        fallback_profile: Some("c".into()),
        priority: vec!["c".into(), "b".into(), "default".into()],
        ..Default::default()
    };
    let catalog = catalog("codex");
    assert_eq!(
        policy.candidates(&ProviderKind::Codex, "a", &catalog),
        ["a", "c", "b", "default"]
    );
    policy.include_remaining = false;
    policy.priority.clear();
    assert_eq!(
        policy.candidates(&ProviderKind::Codex, "a", &catalog),
        ["a", "c"]
    );
    policy.enabled = false;
    assert_eq!(
        policy.candidates(&ProviderKind::Codex, "a", &catalog),
        ["a"]
    );
}

#[test]
fn invalid_or_cross_provider_policy_fails_closed() {
    let catalog = catalog("codex");
    let mut policy = FallbackPolicy {
        fallback_profile: Some("typo".into()),
        ..Default::default()
    };
    assert!(policy.validate(&ProviderKind::Codex, &catalog).is_err());
    policy.fallback_profile = Some("a".into());
    assert!(policy.validate(&ProviderKind::Claude, &catalog).is_err());
    assert!(
        policy
            .validate(&ProviderKind::Antigravity, &catalog)
            .is_err()
    );
    policy.cooldown_secs = 0;
    assert!(policy.validate(&ProviderKind::Codex, &catalog).is_err());
    assert!(serde_yaml::from_str::<FallbackPolicy>("prioritty: [a]").is_err());
}

#[test]
fn exhaustion_switches_before_launch_and_unknown_usage_is_eligible() {
    let mut router = Router::default();
    let candidates = vec!["a".into(), "b".into(), "c".into()];
    assert_eq!(
        router
            .select("codex", 1, &candidates, 100, |id| id != "a")
            .as_deref(),
        Some("b")
    );
    // Healthy sticky account avoids crossing homes on each new request.
    assert_eq!(
        router
            .select("codex", 1, &candidates, 101, |_| true)
            .as_deref(),
        Some("b")
    );
    assert_eq!(
        router
            .select("claude", 1, &candidates, 101, |_| true)
            .as_deref(),
        Some("a")
    );
    assert_eq!(
        router
            .select("codex", 2, &candidates, 101, |_| true)
            .as_deref(),
        Some("a")
    );
}

#[test]
fn a_changed_candidate_list_resets_the_selection() {
    let mut router = Router::default();
    let candidates = vec!["a".into(), "b".into()];
    router.select("opencode", 1, &candidates, 100, |_| true);
    assert_eq!(
        router
            .select("opencode", 1, &["b".into()], 101, |_| true)
            .as_deref(),
        Some("b")
    );
}

#[test]
fn no_eligible_account_never_falls_back_to_a_pressured_primary() {
    let mut router = Router::default();
    let candidates = vec!["a".into(), "b".into()];
    assert_eq!(
        router.select("codex", 71, &candidates, 100, |_| false),
        None
    );
    assert_eq!(router.select("codex", 71, &[], 100, |_| true), None);
}

#[test]
fn session_launch_uses_configured_primary_when_all_accounts_are_pressured() {
    let mut router = Router::default();
    let candidates = vec!["work".into(), "backup".into()];
    assert_eq!(
        router.select_for_launch("claude", 72, &candidates, 100, |id| id == "backup"),
        Some("backup".into())
    );
    assert_eq!(
        router.select_for_launch("claude", 72, &candidates, 101, |_| false),
        Some("work".into())
    );
    assert_eq!(
        router.select_for_launch("claude", 72, &candidates, 102, |_| true),
        Some("work".into())
    );
    assert_eq!(
        router.select_for_launch("claude", 73, &["default".into()], 101, |_| false),
        Some("default".into())
    );
    assert_eq!(
        router.select_for_launch("claude", 74, &[], 101, |_| true),
        None
    );
}

#[test]
fn launch_preview_matches_real_fallback_without_touching_routes() {
    let mut router = Router::default();
    let candidates = vec!["work".into(), "backup".into()];
    let route = ("claude".to_string(), 82);
    assert_eq!(
        router.preview_for_launch("claude", 82, &candidates, 100, |_| true),
        Some("work".into())
    );
    assert!(router.routes.is_empty());
    router.select_for_launch("claude", 82, &candidates, 101, |id| id == "backup");
    let before = router.routes.get(&route).unwrap();
    assert_eq!(
        router.preview_for_launch("claude", 82, &candidates, 102, |_| true),
        Some("backup".into())
    );
    assert_eq!(
        router.preview_for_launch("claude", 82, &candidates, 102, |_| false),
        Some("work".into())
    );
    assert_eq!(
        router.preview_for_launch("claude", 82, &["work".into(), "other".into()], 102, |_| {
            true
        }),
        Some("work".into())
    );
    let expired = 101 + 86400;
    assert_eq!(
        router.preview_for_launch("claude", 82, &candidates, expired, |_| true),
        Some("work".into())
    );
    assert_eq!(before.selected, "backup");
    assert_eq!(before.touched_at, 101);
    assert_eq!(
        router.select_for_launch("claude", 82, &candidates, expired, |_| true),
        Some("work".into())
    );
}
