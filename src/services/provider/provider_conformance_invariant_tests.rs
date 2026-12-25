use crate::domain::provider::ProviderCompactionAdapter;
use crate::services::provider::ProviderRuntimeExt;
use std::collections::HashSet;

use super::{
    ProviderKind, intern_provider_id, provider_registry, public_provider_catalog,
    supported_provider_ids,
};

#[test]
fn provider_exec_registry_conformance_invariant() {
    let mut provider_ids = HashSet::new();

    for entry in provider_registry() {
        assert!(
            provider_ids.insert(entry.id),
            "duplicate provider registry id: {}",
            entry.id
        );

        let provider = ProviderKind::from_str(entry.id).unwrap_or_else(|| {
            panic!("registry provider {} has no ProviderKind mapping", entry.id)
        });
        let execution_adapter = provider
            .execution_adapter()
            .unwrap_or_else(|| panic!("registry provider {} has no execution adapter", entry.id));

        assert_eq!(
            execution_adapter.provider_id(),
            entry.id,
            "{} execution adapter is wired to another provider",
            entry.id
        );
        assert_eq!(
            execution_adapter.supported_capabilities(),
            entry.capabilities,
            "{} declared capabilities do not match its execution adapter",
            entry.id
        );

        let compaction_adapter = provider
            .compaction_adapter()
            .unwrap_or_else(|| panic!("registry provider {} has no compaction adapter", entry.id));
        assert_eq!(
            compaction_adapter.provider_id(),
            entry.id,
            "{} compaction adapter is not provider-specific",
            entry.id
        );
        match compaction_adapter {
            ProviderCompactionAdapter::ClaudeEnvironment => {
                assert_eq!(
                    execution_adapter,
                    crate::domain::provider::ProviderExecutionAdapter::Claude
                );
                assert!(provider.compact_cli_config(80, 100_000).is_empty());
            }
            ProviderCompactionAdapter::CodexCli => {
                assert_eq!(
                    execution_adapter,
                    crate::domain::provider::ProviderExecutionAdapter::Codex
                );
                assert!(!provider.compact_cli_config(80, 100_000).is_empty());
            }
            ProviderCompactionAdapter::AgyRecorded => {
                assert!(matches!(
                    execution_adapter,
                    crate::domain::provider::ProviderExecutionAdapter::StreamJsonCli(_)
                ));
                assert!(provider.compact_cli_config(80, 100_000).is_empty());
            }
        }

        use crate::domain::provider::{SessionFile::*, SettingMethod::*, TuiSetting::*};
        let features = provider
            .session_feature(|f| Ok(*f))
            .expect("missing session feature row");
        let (files, effort, fast) = match execution_adapter {
            crate::domain::provider::ProviderExecutionAdapter::Claude => {
                (Projects, Hosted(LiveTui), Some(LiveTui))
            }
            crate::domain::provider::ProviderExecutionAdapter::Codex => {
                (Rollouts, Hosted(RelaunchTui), Some(RelaunchTui))
            }
            crate::domain::provider::ProviderExecutionAdapter::StreamJsonCli(
                crate::domain::provider::StreamJsonDialectId::Agy,
            ) => (Conversations, AcpOption, None),
        };
        assert_eq!(
            (features.transcript, features.resume, features.usage),
            (Ok(files), Ok(files), Ok(files))
        );
        assert_eq!(features, entry.session_features);
        assert_eq!(features.effort, Ok(effort));
        assert_eq!(features.compact, Ok(compaction_adapter));
        assert_eq!(features.fast.ok(), fast);
        if let Err(reason) = features.fast {
            assert!(!reason.is_empty());
        }
        assert_eq!(features.thinking, Ok("완성된 공개 생각 줄"));
        assert!(
            ProviderKind::Unsupported(entry.id.into())
                .session_feature(|f| f.transcript)
                .is_err()
        );

        let readiness_adapter = provider
            .readiness_adapter()
            .unwrap_or_else(|| panic!("registry provider {} has no readiness adapter", entry.id));
        assert_eq!(
            readiness_adapter.provider_id(),
            entry.id,
            "{} readiness must use a concrete provider adapter",
            entry.id
        );
    }

    assert!(
        !provider_ids.is_empty(),
        "provider registry must not be empty"
    );
    assert_eq!(
        supported_provider_ids(),
        vec!["claude", "codex", "antigravity"]
    );
    for provider_id in supported_provider_ids() {
        assert_eq!(
            intern_provider_id(&provider_id.to_ascii_uppercase()),
            Some(provider_id),
            "provider ids should canonicalize through the registry"
        );
    }

    let channels_yaml = concat!(
        "claude: ch-cc\n",
        "codex: ch-cdx\n",
        "gemini: ch-gm\n",
        "opencode: ch-oc\n",
        "future-cli: ch-future\n",
    );
    let channels: crate::config::AgentChannels =
        serde_yaml::from_str(channels_yaml).expect("provider-keyed channels should deserialize");
    assert_eq!(
        channels
            .get("codex")
            .and_then(crate::config::AgentChannelConfig::target)
            .as_deref(),
        Some("ch-cdx")
    );
    assert_eq!(
        channels
            .get("future-cli")
            .and_then(crate::config::AgentChannelConfig::target)
            .as_deref(),
        Some("ch-future"),
        "unknown provider keys must survive rolling upgrades"
    );
    let encoded_channels =
        serde_yaml::to_string(&channels).expect("provider-keyed channels should serialize");
    let reloaded_channels: crate::config::AgentChannels =
        serde_yaml::from_str(&encoded_channels).expect("saved channels should deserialize");
    assert_eq!(
        reloaded_channels
            .get("future-cli")
            .and_then(crate::config::AgentChannelConfig::target)
            .as_deref(),
        Some("ch-future"),
        "saving must keep unknown provider keys"
    );

    let mut normalized_channels = crate::config::AgentChannels::new();
    normalized_channels.insert(
        " CoDeX ",
        crate::config::AgentChannelConfig::from("ch-normalized"),
    );
    assert!(normalized_channels.contains_key("codex"));
    assert_eq!(
        normalized_channels.keys().collect::<Vec<_>>(),
        vec!["codex"]
    );
    let catalog = public_provider_catalog();
    assert_eq!(
        catalog
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        supported_provider_ids()
    );
    assert!(
        catalog
            .iter()
            .all(|entry| entry.supports_restricted_tool_policy == (entry.id != "antigravity"))
    );
    assert!(
        catalog
            .iter()
            .filter(|entry| entry.id != "antigravity")
            .all(|entry| entry.context_window_tokens.is_some())
    );
    let encoded_catalog = serde_json::to_string(&catalog).unwrap();
    for secret_field in ["credential_paths", "env_keys", "auth_check_argv"] {
        assert!(!encoded_catalog.contains(secret_field));
    }

    let expected_counterparts = [
        (ProviderKind::Claude, vec![ProviderKind::Codex]),
        (ProviderKind::Codex, vec![ProviderKind::Claude]),
    ];
    for (provider, mut expected) in expected_counterparts {
        expected.insert(1, ProviderKind::Antigravity);
        assert_eq!(provider.preferred_counterparts(), expected);
    }
    assert_eq!(
        ProviderKind::from_str(" AGY "),
        Some(ProviderKind::Antigravity)
    );
    assert_eq!(
        ProviderKind::from_channel_suffix("dev-ag"),
        Some(ProviderKind::Antigravity)
    );
    assert_eq!(
        ProviderKind::Antigravity.preferred_counterparts(),
        vec![ProviderKind::Codex, ProviderKind::Claude,]
    );
    let agy = catalog
        .iter()
        .find(|entry| entry.id == "antigravity")
        .unwrap();
    assert_eq!(agy.binary_name, "agy");
    assert_eq!(agy.execution_surface, "stream_json_cli");
    assert_eq!(agy.system_prompt_transport, "envelope");
    assert!(agy.supports_resume);
    assert!(!agy.supports_tool_stream);
    assert!(!agy.supports_tui_hosting);
    assert!(agy.context_window_tokens.is_none());
}

#[test]
fn antigravity_runtime_probe_resolves_its_cli_name() {
    let probe = ProviderKind::Antigravity
        .probe_runtime()
        .expect("Antigravity is a registered provider");
    assert_eq!(probe.resolution.requested_binary, "agy");
}
