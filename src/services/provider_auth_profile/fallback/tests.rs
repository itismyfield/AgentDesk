use super::*;
use crate::services::provider_usage::auth_profiles::configured;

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
fn registered_but_unlisted_profiles_are_never_fallback_candidates() {
    for id in super::super::EXTRA_ACCOUNT_PROVIDER_IDS {
        let provider = intern_provider(id).unwrap();
        let catalog = catalog(id);
        let mut policy = FallbackPolicy::default();
        assert_eq!(policy.candidates(&provider, "a", &catalog), ["a"]);
        policy.priority = vec!["c".into()];
        assert_eq!(policy.candidates(&provider, "a", &catalog), ["a", "c"]);
    }
}

#[test]
fn explicit_fallback_then_priority_are_deduplicated() {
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
            .launch("codex", 1, &candidates, 100, false, |prior| configured(
                &candidates,
                prior,
                |id| id != "a"
            ))
            .as_deref(),
        Some("b")
    );
    assert_eq!(
        router
            .preferred("codex", 1, &candidates, 101, |prior| configured(
                &candidates,
                prior,
                |_| true
            ))
            .as_deref(),
        Some("b")
    );
    assert_eq!(
        router
            .preferred("claude", 1, &candidates, 101, |prior| configured(
                &candidates,
                prior,
                |_| true
            ))
            .as_deref(),
        Some("a")
    );
    assert_eq!(
        router
            .preferred("codex", 2, &candidates, 101, |prior| configured(
                &candidates,
                prior,
                |_| true
            ))
            .as_deref(),
        Some("a")
    );
}

#[test]
fn a_changed_candidate_list_resets_the_selection() {
    let mut router = Router::default();
    let candidates = vec!["a".into(), "b".into()];
    router.launch("opencode", 1, &candidates, 100, false, |prior| {
        configured(&candidates, prior, |_| true)
    });
    assert_eq!(
        router
            .preferred("opencode", 1, &["b".into()], 101, |prior| configured(
                &["b".into()],
                prior,
                |_| true
            ))
            .as_deref(),
        Some("b")
    );
}

#[test]
fn no_eligible_account_never_falls_back_to_a_pressured_primary() {
    let router = Router::default();
    let candidates = vec!["a".into(), "b".into()];
    assert_eq!(
        router.preferred("codex", 71, &candidates, 100, |prior| configured(
            &candidates,
            prior,
            |_| false
        )),
        None
    );
    assert_eq!(
        router.preferred("codex", 71, &[], 100, |prior| configured(
            &[],
            prior,
            |_| true
        )),
        None
    );
}

#[test]
fn session_launch_uses_configured_primary_when_all_accounts_are_pressured() {
    let mut router = Router::default();
    let candidates = vec!["work".into(), "backup".into()];
    assert_eq!(
        router.launch("claude", 72, &candidates, 100, false, |prior| configured(
            &candidates,
            prior,
            |id| id == "backup"
        )),
        Some("backup".into())
    );
    assert_eq!(
        router.launch("claude", 72, &candidates, 101, false, |prior| configured(
            &candidates,
            prior,
            |_| false
        )),
        Some("work".into())
    );
    assert_eq!(
        router.launch("claude", 72, &candidates, 102, false, |prior| configured(
            &candidates,
            prior,
            |_| true
        )),
        Some("work".into())
    );
    assert_eq!(
        router.launch("claude", 73, &["default".into()], 101, false, |prior| {
            configured(&["default".into()], prior, |_| false)
        }),
        Some("default".into())
    );
    assert_eq!(
        router.launch("claude", 74, &[], 101, false, |prior| configured(
            &[],
            prior,
            |_| true
        )),
        None
    );
}

#[test]
fn launch_preview_matches_real_fallback_without_touching_routes() {
    let mut router = Router::default();
    let candidates = vec!["work".into(), "backup".into()];
    let route = ("claude".to_string(), 82);
    assert_eq!(
        router.launch("claude", 82, &candidates, 100, true, |prior| configured(
            &candidates,
            prior,
            |_| true
        )),
        Some("work".into())
    );
    assert!(router.routes.is_empty());
    router.launch("claude", 82, &candidates, 101, false, |prior| {
        configured(&candidates, prior, |id| id == "backup")
    });
    let before = router
        .routes
        .get(&route)
        .map(|r| (r.selected.clone(), r.touched_at));
    assert_eq!(
        router.launch("claude", 82, &candidates, 102, true, |prior| configured(
            &candidates,
            prior,
            |_| true
        )),
        Some("backup".into())
    );
    assert_eq!(
        router.launch("claude", 82, &candidates, 102, true, |prior| configured(
            &candidates,
            prior,
            |_| false
        )),
        Some("work".into())
    );
    assert_eq!(
        router.launch(
            "claude",
            82,
            &["work".into(), "other".into()],
            102,
            true,
            |prior| configured(&["work".into(), "other".into()], prior, |_| { true })
        ),
        Some("work".into())
    );
    let expired = 101 + 86400;
    assert_eq!(
        router.launch(
            "claude",
            82,
            &candidates,
            expired,
            true,
            |prior| configured(&candidates, prior, |_| true)
        ),
        Some("work".into())
    );
    assert_eq!(before, Some(("backup".into(), 101)));
    assert_eq!(
        router
            .routes
            .get(&route)
            .map(|r| (r.selected.clone(), r.touched_at)),
        before
    );
    assert_eq!(
        router.launch("claude", 82, &candidates, expired, false, |prior| {
            configured(&candidates, prior, |_| true)
        }),
        Some("work".into())
    );
}
