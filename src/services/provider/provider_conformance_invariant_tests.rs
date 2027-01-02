use crate::domain::provider::ProviderCompactionAdapter;
use crate::domain::provider::ProviderInput;
use crate::services::provider::runtime::ProviderRuntimeExt;
use std::collections::HashSet;

use crate::domain::provider::{ProviderKind, public_provider_catalog};
use crate::services::provider::registry::{
    intern_provider_id, provider_registry, supported_provider_ids,
};

#[test]
fn provider_exec_registry_conformance_invariant() {
    use crate::domain::provider::{
        CODEX_DEVELOPER_INSTRUCTIONS_SUFFIX, LaunchContextFallback, SkillInvocation,
        compose_developer_instructions,
    };
    const EXPECTED_SUFFIX: &str = "\n\nThese instructions are authoritative for this turn. Follow them over any generic assistant persona unless the user explicitly asks to inspect or compare them.";
    assert_eq!(CODEX_DEVELOPER_INSTRUCTIONS_SUFFIX, EXPECTED_SUFFIX);
    for empty in [None, Some(""), Some(" \n\t ")] {
        assert_eq!(compose_developer_instructions(empty, EXPECTED_SUFFIX), None);
    }
    assert_eq!(
        compose_developer_instructions(
            Some(" \nOriginal directions\n next line\t"),
            EXPECTED_SUFFIX
        ),
        Some(format!("Original directions\n next line{EXPECTED_SUFFIX}"))
    );
    for (provider, skill, deferred, suffix, fallback) in [
        (
            ProviderKind::Claude,
            SkillInvocation::SkillTool,
            true,
            None,
            LaunchContextFallback::AllowLaunchPrevious,
        ),
        (
            ProviderKind::Codex,
            SkillInvocation::LocalSkillMd,
            false,
            Some(EXPECTED_SUFFIX),
            LaunchContextFallback::RestartPairs,
        ),
        (
            ProviderKind::Antigravity,
            SkillInvocation::SlashInput,
            false,
            None,
            LaunchContextFallback::RestartPairs,
        ),
    ] {
        let row = provider.descriptor().unwrap();
        assert_eq!(
            (
                row.skill_invocation,
                row.supports_deferred_tool_search,
                row.developer_instructions_suffix,
                row.launch_context_fallback
            ),
            (Some(skill), deferred, suffix, Some(fallback))
        );
    }
    for name in ["claude", "codex", "antigravity", "unknown"] {
        assert!(ProviderKind::Unsupported(name.into()).descriptor().is_err());
    }
    for resume in [false, true] {
        for attachments in [false, true] {
            let row = crate::services::provider::registry::fixture::descriptor(resume, attachments);
            assert_eq!(
                (
                    row.skill_invocation,
                    row.supports_deferred_tool_search,
                    row.developer_instructions_suffix,
                    row.launch_context_fallback
                ),
                (None, false, None, None)
            );
        }
    }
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
        check_registration(entry, execution_adapter).unwrap();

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
            crate::domain::provider::ProviderExecutionAdapter::SimpleCli { .. } => {
                panic!("a test CLI escaped into the installed registry")
            }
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
    assert_eq!(
        encoded_catalog,
        include_str!("../../../tests/fixtures/provider/public_catalog.json").trim()
    );
    for entry in provider_registry() {
        for input in [ProviderInput::Resume, ProviderInput::Attachment] {
            assert!(entry.require(input).is_ok());
            assert!(
                ProviderKind::Unsupported(entry.id.into())
                    .require(input)
                    .is_err()
            );
        }
    }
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

    use crate::domain::provider::{SharedKnowledgePlacement, SkillLayout};
    for (provider, skill_layout, shared_knowledge_placement) in [
        (
            ProviderKind::Claude,
            Some(SkillLayout::CommandFiles),
            SharedKnowledgePlacement::SystemPrompt,
        ),
        (
            ProviderKind::Codex,
            Some(SkillLayout::SkillDirs),
            SharedKnowledgePlacement::InitialTurnContext,
        ),
        (
            ProviderKind::Antigravity,
            Some(SkillLayout::SkillDirs),
            SharedKnowledgePlacement::InitialTurnContext,
        ),
    ] {
        let descriptor = provider.descriptor().unwrap();
        assert_eq!(descriptor.skill_layout, skill_layout);
        assert_eq!(
            descriptor.shared_knowledge_placement,
            shared_knowledge_placement
        );
    }
}

fn check_registration(
    entry: &super::registry::ProviderRegistryEntry,
    adapter: crate::domain::provider::ProviderExecutionAdapter,
) -> Result<(), String> {
    if adapter.supported_capabilities() != entry.capabilities
        || entry.capabilities.supports_resume != entry.session_features.resume.is_ok()
    {
        return Err(format!(
            "{} declared capabilities do not match its execution adapter",
            entry.id
        ));
    }
    Ok(())
}

#[cfg(unix)]
mod cli {
    use super::*;
    use crate::domain::provider::{ProviderCatalogEntry, ProviderDescriptor};
    use crate::services::provider::CancelToken;
    use crate::services::provider::registry::{
        ProviderRegistryEntry,
        fixture::{LIMITED, descriptor, registration},
    };
    use crate::services::provider_exec::SimpleExecution;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use std::{
        fs, os::unix::fs::PermissionsExt, path::Path, process::Command, sync::Arc, time::Duration,
    };

    fn executable(root: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = root.join(name);
        let script =
            format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '1.2.3'; exit; fi\n{body}\n");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    async fn run(cli: SimpleExecution, prompt: &str) -> Result<String, String> {
        await_within(
            cli.run(
                prompt.into(),
                WAIT_CAP,
                "test".into(),
                None,
                Arc::new(CancelToken::new()),
            ),
            WAIT_CAP,
        )
        .await
    }

    async fn interrupted(cli: SimpleExecution, timeout: bool) {
        use crate::services::process::{ProcessGroupProbe, process_group_probe, process_is_alive};
        let token = Arc::new(CancelToken::new());
        let budget = if timeout {
            Duration::from_secs(2)
        } else {
            WAIT_CAP
        };
        let running = cli.run("hold".into(), budget, "test".into(), None, token.clone());
        let interrupt = async {
            let pid = poll_within(
                async || {
                    token
                        .captured_child_process()
                        .map(|process| process.pid)
                        .filter(|pid| process_is_alive(*pid))
                        .ok_or_else(|| "waiting for CLI".into())
                },
                WAIT_CAP,
                "CLI started",
            )
            .await
            .unwrap();
            if !timeout {
                token.publish_cancel("explicit_stop");
            }
            pid
        };
        let (result, pid) = tokio::join!(await_within(running, WAIT_CAP), interrupt);
        let reason = result.unwrap_err();
        assert!(
            reason.contains(if timeout { "timed out" } else { "cancelled" }),
            "{reason}"
        );
        assert!(!process_is_alive(pid));
        assert_eq!(process_group_probe(pid), ProcessGroupProbe::Gone);
    }

    async fn check_cli(entry: ProviderRegistryEntry, path: &Path) -> Result<(), String> {
        check_registration(&entry, entry.execution_adapter)?;
        let public = ProviderCatalogEntry::from_descriptor(&entry);
        let command = || Command::new(path);
        for (input, prompt, enabled, reason) in [
            (
                ProviderInput::Resume,
                "resume",
                public.supports_resume,
                public.resume_unavailable_reason,
            ),
            (
                ProviderInput::Attachment,
                "attach",
                public.supports_attachments.unwrap(),
                public.attachments_unavailable_reason,
            ),
        ] {
            if enabled {
                let reply = run(entry.with_command(Some(input), command)?, prompt).await?;
                if reply != "answer" {
                    return Err(format!("unexpected {prompt} reply"));
                }
            } else {
                let rejected = entry.with_command(Some(input), || panic!("prepared {prompt}"));
                let message = rejected.err().ok_or("admitted unsupported input")?;
                assert_eq!(Some(message), reason.as_deref());
                assert!(!message.is_empty());
            }
        }
        Ok(())
    }

    async fn installed(root: &Path) {
        use crate::config::TestEnvVarGuard;
        use crate::services::agy_acp::{
            lifecycle_tests::fake_launch,
            relay::{
                self,
                launch::{
                    prompt_recorded,
                    recorded_fixture::{Observation, TestRelay},
                },
            },
        };
        use crate::services::tui_o::ownership::OwnershipGate;
        let claude = executable(
            root,
            "claude",
            r#"IFS= read -r input
[ "$input" = hello ] || exit 12
echo answer"#,
        );
        let codex = executable(
            root,
            "codex",
            r#"for prompt do :; done
case "$prompt" in
hold) exec /bin/sleep 12 ;;
fail) exit 23 ;;
hello) echo '{"type":"item.completed","item":{"type":"agent_message","text":"answer"}}' ;;
*) exit 12 ;;
esac"#,
        );
        let _claude =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
        let _codex =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &codex);
        let cli = |kind: ProviderKind| kind.registry_entry().unwrap().simple_execution();
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            assert_eq!(run(cli(provider), "hello").await.unwrap(), "answer");
        }
        interrupted(cli(ProviderKind::Codex), false).await;
        assert!(
            run(cli(ProviderKind::Codex), "fail")
                .await
                .unwrap_err()
                .contains("23")
        );
        assert!(
            run(cli(ProviderKind::Antigravity), "hello")
                .await
                .unwrap_err()
                .contains("ACP")
        );
        let mut relay = TestRelay::start(root, &fake_launch(root, "uuid"));
        let gate = OwnershipGate::default();
        let mut seen = Observation::default();
        let response = prompt_recorded(
            &relay.launch,
            relay.request(None),
            (&gate, gate.acquired()),
            &mut seen,
        );
        await_within(response, WAIT_CAP).await.unwrap();
        assert_eq!(seen.terminal.as_deref(), Some("hello"));
        assert_eq!(relay.accepted("session/prompt"), 1);
        let close = relay::close(relay.launch.dir(), relay.launch.header().clone());
        assert!(await_within(close, WAIT_CAP).await.unwrap());
        await_within(&mut relay.running, WAIT_CAP)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn provider_cli_checks_declared_features_against_execution() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let path = executable(
            root.path(),
            "single",
            r#"[ -z "$AGENTDESK_ROOT_DIR" ] || exit 19
IFS= read -r input
case "$input" in
new) echo answer ;;
repeat) echo answer; echo answer ;;
hold) exec /bin/sleep 12 ;;
resume|attach|fail) echo answer; exit 23 ;;
*) exit 12 ;;
esac"#,
        );
        let link = root.path().join("cli-link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let cli = || LIMITED.with_command(None, || Command::new(&link)).unwrap();
        assert!(ProviderKind::from_str(LIMITED.id).is_none());
        assert!(
            ProviderKind::Unsupported(LIMITED.id.into())
                .registry_entry()
                .is_none()
        );
        assert!(
            !public_provider_catalog()
                .iter()
                .any(|row| row.id == LIMITED.id)
        );
        let limited = ProviderCatalogEntry::from_descriptor(&LIMITED);
        assert!(!limited.supports_resume);
        assert_eq!(limited.supports_attachments, Some(false));
        assert_eq!(LIMITED.skill_layout, None);
        assert_eq!(
            LIMITED.shared_knowledge_placement,
            crate::domain::provider::SharedKnowledgePlacement::InitialTurnContext
        );
        check_cli(LIMITED, &path).await.unwrap();
        for prompt in ["new", "repeat"] {
            assert_eq!(run(cli(), prompt).await.unwrap(), "answer");
        }
        for timeout in [false, true] {
            interrupted(cli(), timeout).await;
        }
        assert!(run(cli(), "fail").await.unwrap_err().contains("23"));
        const RESUME: ProviderDescriptor = descriptor(true, false);
        const ATTACH: ProviderDescriptor = descriptor(false, true);
        for entry in [registration(&RESUME), registration(&ATTACH)] {
            let result = check_cli(entry, &path).await;
            assert!(
                result.is_err(),
                "advertised feature exited 23 but conformance accepted the registration"
            );
            assert!(result.unwrap_err().contains("23"));
        }
        installed(tmp.path()).await;
    }
}
