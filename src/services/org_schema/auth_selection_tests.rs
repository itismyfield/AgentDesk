use crate::domain::provider::ProviderKind;
use crate::domain::provider_auth_profile::{FallbackPolicy, ProfileOverrides};
use crate::services::chat::org_schema::*;
use crate::services::chat::org_schema::{
    configured_launch_profile_for_test as configured_launch_profile,
    launch_overlay_parts_for_test as launch_overlay_parts,
};
use crate::services::provider_auth_profile::ProviderAuthProfileDef;
use crate::services::provider_auth_profile::fallback::FallbackPolicyRuntime;
use adk_runtime::services::org_catalog::AuthCatalogSnapshot;
use std::collections::HashMap;

#[test]
fn switching_provider_uses_the_turn_account_and_preserves_the_original_binding() {
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &path);
    let writer = path.join(".adk/profiles/claude/writer");
    let work = path.join(".adk/profiles/codex/work");
    std::fs::create_dir_all(&writer).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let schema = serde_json::json!({
        "version": 1,
        "provider_auth_profiles": {
            "writer": {"provider": "claude", "home": writer},
            "work": {"provider": "codex", "home": work}
        },
        "provider_auth_primary_profiles": {"codex": "work"},
        "agents": {"author": {"display_name": "Author", "provider": "claude", "auth_profile": "writer"}},
        "channels": {"by_id": {
            "42": {"agent": "author", "auth_profile": "writer"},
            "43": {"agent": "author", "provider": "codex", "auth_profile": "writer"}
        }}
    });
    let snapshot = AuthCatalogSnapshot::from(parse_org_schema(&schema.to_string()).unwrap());
    let launch = |provider, channel| {
        launch_overlay_parts(
            Some(&snapshot),
            &provider,
            Some(channel),
            Some("author"),
            &snapshot.profiles,
        )
        .map(|(overlay, _)| overlay.home)
    };
    assert_eq!(launch(ProviderKind::Codex, 42).unwrap(), Some(work));
    assert_eq!(launch(ProviderKind::Claude, 42).unwrap(), Some(writer));
    assert!(
        launch(ProviderKind::Codex, 43)
            .unwrap_err()
            .contains("does not match turn provider")
    );
}

#[test]
fn normalized_selection_inputs_preserve_launch_and_fallback_results() {
    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let home_guard =
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home_path);
    let mut schema = parse_org_schema(
        "version: 1\nagents:\n  coder:\n    display_name: Coder\n    provider: codex\nchannels:\n  by_id:\n    '61018514':\n      agent: coder\n",
    ).unwrap();
    let catalog: HashMap<_, _> = ["a", "b", "c"]
        .into_iter()
        .map(|id| {
            let path = home_path.join(".adk/profiles/codex").join(id);
            std::fs::create_dir_all(&path).unwrap();
            (
                id.to_string(),
                ProviderAuthProfileDef {
                    provider: "codex".into(),
                    home: Some(path.display().to_string()),
                    ..Default::default()
                },
            )
        })
        .collect();
    let policies = [
        FallbackPolicy::default(),
        FallbackPolicy {
            enabled: false,
            ..Default::default()
        },
        FallbackPolicy {
            fallback_profile: Some("c".into()),
            priority: vec!["b".into(), "default".into(), "c".into()],
            ..Default::default()
        },
    ];
    let overrides = [
        None,
        Some(""),
        Some(" \t"),
        Some(" a "),
        Some("b"),
        Some(" default "),
    ];
    let normalized = [None, None, None, Some("a"), Some("b"), Some("default")];
    for primary in ["default", "c"] {
        schema.provider_auth_primary_profiles =
            Some(HashMap::from([("codex".into(), primary.into())]));
        for (channel_index, channel) in overrides.into_iter().enumerate() {
            for (agent_index, agent) in overrides.into_iter().enumerate() {
                schema
                    .channels
                    .as_mut()
                    .unwrap()
                    .by_id
                    .as_mut()
                    .unwrap()
                    .get_mut("61018514")
                    .unwrap()
                    .auth_profile = channel.map(str::to_string);
                schema.agents.get_mut("coder").unwrap().auth_profile = agent.map(str::to_string);
                let inputs = ProfileOverrides::new(channel, agent);
                assert_eq!(
                    (inputs.channel, inputs.agent),
                    (normalized[channel_index], normalized[agent_index])
                );
                let expected = normalized[channel_index]
                    .or(normalized[agent_index])
                    .unwrap_or(primary);
                for (policy_index, policy) in policies.iter().enumerate() {
                    schema
                        .provider_auth_fallbacks
                        .insert("codex".into(), policy.clone());
                    let (overlay, route) = launch_overlay_parts(
                        Some(&AuthCatalogSnapshot::from(&schema)),
                        &ProviderKind::Codex,
                        Some(61018514),
                        Some("coder"),
                        &catalog,
                    )
                    .unwrap();
                    assert_eq!(overlay.profile_id, expected);
                    let (channel_id, actual_policy) = route.unwrap();
                    assert_eq!(channel_id, 61018514);
                    let expected_candidates: Vec<&str> = match (policy_index, expected) {
                        (0 | 1, value) => vec![value],
                        (2, "default") => vec!["default", "c", "b"],
                        (2, "a") => vec!["a", "c", "b", "default"],
                        (2, "b") => vec!["b", "c", "default"],
                        (2, "c") => vec!["c", "b", "default"],
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        actual_policy.candidates(
                            &ProviderKind::Codex,
                            &overlay.profile_id,
                            &catalog
                        ),
                        expected_candidates
                    );
                }
            }
        }
    }
    schema.agents.insert(
        "other".into(),
        serde_yaml::from_str("display_name: Other\nauth_profile: a").unwrap(),
    );
    let profile = configured_launch_profile(
        Some(&AuthCatalogSnapshot::from(&schema)),
        &ProviderKind::Codex,
        Some(61018514),
        Some("other"),
    );
    assert_eq!(profile.as_deref(), Some("a"));
    schema.agents.get_mut("other").unwrap().auth_profile = Some("missing".into());
    assert!(
        launch_overlay_parts(
            Some(&AuthCatalogSnapshot::from(&schema)),
            &ProviderKind::Codex,
            Some(61018514),
            Some("other"),
            &catalog
        )
        .unwrap_err()
        .contains("unknown auth_profile")
    );
    assert!(
        launch_overlay_parts(
            Some(&AuthCatalogSnapshot::from(&schema)),
            &ProviderKind::Codex,
            None,
            Some("other"),
            &HashMap::new()
        )
        .is_err()
    );
    assert_eq!(
        launch_overlay_parts(None, &ProviderKind::Codex, None, None, &HashMap::new())
            .unwrap()
            .0
            .profile_id,
        "default"
    );
    drop(home_guard);
    drop(runtime);
}

#[test]
fn inherited_review_thread_launches_with_the_parent_providers_account() {
    use adk_runtime::services::channel_roles::config_projection::remember_thread_parent;
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let mut org = serde_json::json!({
        "version":1,
        "agents":{"owner":{"display_name":"Owner","provider":"claude","auth_profile":"first"}},
        "channels":{"by_id":{"820301":{"agent":"owner","provider":"codex","auth_profile":"second"}}}
    });
    for (provider, profile) in [("claude", "first"), ("codex", "second")] {
        let path = home.join(".adk/profiles").join(provider).join(profile);
        std::fs::create_dir_all(&path).unwrap();
        org["provider_auth_profiles"][profile] =
            serde_json::json!({"provider":provider,"home":path});
    }
    let path = crate::services::chat::runtime_store::org_schema_path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_yaml::to_string(&org).unwrap()).unwrap();
    remember_thread_parent(820302.into(), 820301.into());
    let preview = preview_resume_launch_overlay(&ProviderKind::Codex, 820302, Some("owner"), None);
    assert_eq!(preview.unwrap().profile_id, "second");
}
