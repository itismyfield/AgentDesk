#[cfg(test)]
mod tests {
    use crate::config::{Config, OnboardingConfig};
    use crate::domain::provider::ProviderKind;
    use crate::services::provider::runtime::ProviderRuntimeExt;

    fn parse(yaml: &str) -> OnboardingConfig {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn onboarding_yaml_omits_empty_section_and_preserves_guild_override() {
        for (onboarding, expected_override) in [("{}", None), ("{guild_id: '222'}", Some("222"))] {
            let config: Config = serde_yaml::from_str(&format!(
                "server: {{}}\ndiscord: {{guild_id: '111'}}\nonboarding: {onboarding}\n"
            ))
            .unwrap();
            assert_eq!(
                config.onboarding.effective_guild_id(&config.discord),
                expected_override.or(Some("111"))
            );

            let serialized = serde_yaml::to_value(&config).unwrap();
            let serialized_override = serialized
                .get("onboarding")
                .map(|onboarding| onboarding["guild_id"].as_str().unwrap());
            assert_eq!(serialized_override, expected_override);
        }
    }

    fn run_child(name: &str, marker: &str) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(marker, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success()
                && stdout
                    .lines()
                    .filter(|line| line.starts_with("test result:"))
                    .count()
                    == 1
                && stdout.lines().any(|line| line
                    .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
            "{name}: {}\n{stdout}\n{stderr}",
            output.status
        );
        eprintln!("isolated child verified: {name}; selected=1");
    }

    #[test]
    fn onboarding_routing_legacy_identity_survives_default_changes() {
        if std::env::var_os("ADK_LEGACY_IDENTITY_TEST_CHILD").is_none() {
            run_child(
                "services::provider::channel_rules::tests::onboarding_routing_legacy_identity_survives_default_changes",
                "ADK_LEGACY_IDENTITY_TEST_CHILD",
            );
            return;
        }
        let mut config = crate::config::Config::default();
        for default in ["claude", "codex", "antigravity"] {
            config.onboarding.default_provider = Some(default.into());
            crate::config_live_reload::install(config.clone());
            assert_eq!(
                crate::config_live_reload::default_channel_provider(),
                ProviderKind::from_str(default)
            );
            assert_eq!(
                crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name(
                    "AgentDesk-legacy-channel"
                ),
                Some((ProviderKind::Claude, "legacy-channel".into()))
            );
        }
    }

    #[test]
    fn onboarding_routing_empty_config_preserves_registry_behavior() {
        let config = parse("{}");
        assert_eq!(
            config.effective_default_provider(),
            Some(ProviderKind::Claude)
        );
        assert!(config.rule_warnings().is_empty());
    }

    #[test]
    fn onboarding_routing_installed_snapshot_controls_dispatch() {
        const CHILD: &str = "ADK_ONBOARDING_ROUTING_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            run_child(
                "services::provider::channel_rules::tests::onboarding_routing_installed_snapshot_controls_dispatch",
                CHILD,
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        std::fs::write(
            &path,
            "server: {}\nonboarding:\n  default_provider: codex\n",
        )
        .unwrap();
        crate::config_live_reload::install(crate::config::load_from_path(&path).unwrap());
        for name in ["dev", "dev-cc", "dev-ag", "dev-qw"] {
            assert!(ProviderKind::Codex.is_channel_supported(Some(name), false, None));
            assert!(!ProviderKind::Claude.is_channel_supported(Some(name), false, None));
            assert_eq!(
                ProviderKind::resolve_channel_provider(Some(name), Some(&ProviderKind::Claude)),
                Some(ProviderKind::Claude)
            );
        }
    }
}
