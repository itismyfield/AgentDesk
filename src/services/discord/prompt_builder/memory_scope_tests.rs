use super::*;
use std::fs;
use std::path::Path;

#[test]
fn memory_group_full_dispatch_prompt_uses_role_scoped_group() {
    let _runtime = runtime_with_tool_output_template();
    let mut binding = test_role_binding("ch-td");
    binding.memory.backend = MemoryBackendKind::Memento;
    binding.memory.memory_group = Some("cookingheart".into());
    let prompt = build_system_prompt(
        "ctx",
        &[],
        "/fixture/ch-td",
        ChannelId::new(4242),
        "tok",
        Some(&binding),
        DispatchProfile::Full,
        None,
        None,
        Some(&binding.memory),
        true,
        false,
    );
    assert!(prompt.contains("read=`workspace=cookingheart, agentId=ch-td`"));
    assert!(prompt.contains("default write (private)=`workspace=cookingheart, agentId=ch-td`"));
    assert!(prompt.contains("group shared=`workspace=cookingheart, agentId=default`"));
    assert!(prompt.contains("global=`agentId=default` (omit workspace)"));
    assert!(!prompt.contains("agent-private="));
}

#[test]
fn registered_template_binding_rejects_missing_context() {
    let root = runtime_with_tool_output_template();
    let config = crate::runtime_layout::config_dir(root.path());
    fs::create_dir_all(&config).unwrap();
    let file = "agentdesk-runtime-guide.md";
    let guide = config.join(file);
    let tool = config.join("tool-output-efficiency.md");
    let build = |role: Option<&RoleBinding>| {
        build_shared_prompt_profile_for_test(
            role,
            DispatchProfile::Full,
            SharedPromptProfile::Full,
            None,
            "registered-templates",
        )
    };
    let key = crate::utils::discord::discord_token_hash("tok");
    fs::copy(
        Path::new(crate::runtime_layout::REPO_ROOT)
            .join("prompts")
            .join(file),
        root.path().join("prompts").join(file),
    )
    .unwrap();
    assert!(
        build(None)
            .system_prompt
            .contains(&format!("--channel 1 --key {key}"))
    );
    let valid = "channel={{channel_id}} {{#if agent.id}}{{agent.id}}{{else}}unbound{{/if}} {{sendfile_key}}\n{{>tool-output-efficiency.md}}";
    fs::write(&guide, valid).unwrap();
    fs::write(&tool, "normal adjacent tool").unwrap();
    let good = build(None);
    let exact = format!(
        "<adk:runtime-guide>\n[AgentDesk Runtime Guide]\nchannel=1 unbound {key}\nnormal adjacent tool\n</adk:runtime-guide>"
    );
    assert!(good.system_prompt.contains(&format!(
        "{exact}\n\n<adk:tool-output-efficiency>\nnormal adjacent tool\n</adk:tool-output-efficiency>"
    )));
    assert_eq!(
        good.system_prompt
            .matches("<adk:tool-output-efficiency>")
            .count(),
        1
    );
    let manifest = good.manifest.unwrap();
    let layer = manifest
        .layers
        .iter()
        .find(|layer| layer.layer_name == "agentdesk_runtime_guide")
        .unwrap();
    assert_eq!(layer.content_sha256, prompt_manifest_content_sha256(&exact));
    assert!(!layer.redacted_preview.as_deref().unwrap().contains(&key));
    assert!(layer.full_content.is_none());
    let shared = crate::runtime_layout::shared_prompt_path(root.path());
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    fs::write(shared, "shared {{sendfile_key}}").unwrap();
    let role_path = root.path().join("role.md");
    fs::write(&role_path, "role {{custom.value}}").unwrap();
    let mut role = test_role_binding("{{channel_id}}");
    role.prompt_file = role_path.display().to_string();
    assert!(
        build(Some(&role))
            .system_prompt
            .contains("channel=1 {{channel_id}}")
    );
    let log = root.path().join("warnings.log");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Mutex::new(fs::File::create(&log).unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, || {
        for (body, role) in [
            ("{{unknown}}", Some(&role)),
            ("{{agent.id}}", None),
            ("{{#if agent.id}}{{misspelled}}{{/if}}", None),
            ("{{>agentdesk-runtime-guide.md}}", None),
            ("{{>../other.md}}", None),
            ("{{channel_id + 1}}", None),
            ("{{#if agent.id}}{{>unregistered.md}}{{/if}}", None),
            (
                "{{#if agent.id}}{{lookup this \"channel_id\"}}{{/if}}",
                None,
            ),
            ("{{> (lookup this \"part\")}}", None),
            ("{{{channel_id}}}", None),
        ] {
            fs::write(
                &guide,
                format!("private-marker {{{{sendfile_key}}}} {body}"),
            )
            .unwrap();
            let built = build(role);
            assert!(!built.system_prompt.contains("[AgentDesk Runtime Guide]"));
            assert!(built.system_prompt.contains("normal adjacent tool"));
            assert!(built.system_prompt.contains("[Context Compression]"));
            assert!(
                !built
                    .manifest
                    .unwrap()
                    .layers
                    .iter()
                    .any(|l| l.layer_name == "agentdesk_runtime_guide")
            );
            if role.is_some() {
                assert!(built.system_prompt.contains("shared {{sendfile_key}}"));
                assert!(built.system_prompt.contains("role {{custom.value}}"));
            }
        }
        fs::write(&guide, "## Keep\nvisible neighbor\n## Invalid\n{{missing}}").unwrap();
        let adjacent = build(None);
        assert!(adjacent.system_prompt.contains("visible neighbor"));
        assert!(!adjacent.system_prompt.contains("## Invalid"));
        fs::write(&guide, "## Begin\n{{#if agent.id}}\n## Guarded\nmust remain guarded\n## End\n{{missing}}{{/if}}").unwrap();
        let guarded = build(None);
        assert!(!guarded.system_prompt.contains("must remain guarded"));
        assert!(guarded.system_prompt.contains("normal adjacent tool"));
        fs::write(
            &guide,
            format!("{}{}", "{{#if agent.id}}".repeat(33), "{{/if}}".repeat(33)),
        )
        .unwrap();
        assert!(
            !build(None)
                .system_prompt
                .contains("[AgentDesk Runtime Guide]")
        );
        fs::write(&guide, valid).unwrap();
        for body in [
            "{{sendfile_key}}",
            "{{>tool-output-efficiency.md}}",
            "{{unknown}}",
        ] {
            fs::write(
                &tool,
                format!(
                    "tool-prefix\n<!-- profile: all -->\n{}{body}\n<!-- /profile -->",
                    "x".repeat(2_001)
                ),
            )
            .unwrap();
            let built = build(None);
            assert!(!built.system_prompt.contains("tool-prefix"));
            assert!(!built.manifest.unwrap().layers.iter().any(|l| matches!(
                l.layer_name.as_str(),
                "agentdesk_runtime_guide" | "tool_output_efficiency"
            )));
        }
    });
    let warnings = fs::read_to_string(log).unwrap();
    assert!(
        warnings
            .lines()
            .any(|l| l.contains(file) && l.contains("offset") && l.contains("misspelled"))
    );
    assert!(!warnings.contains(&key) && !warnings.contains("private-marker"));
}

#[test]
fn channel_templates_preserve_context_and_echo() {
    use crate::services::provider::ProviderKind;
    use adk_engine::services::routines::AttachRoutineBody;
    use poise::serenity_prelude::UserId;

    let root = runtime_with_tool_output_template();
    let config = crate::runtime_layout::config_dir(root.path());
    fs::create_dir_all(&config).unwrap();
    let channel = ChannelId::new(7_378_921);
    let parent = ChannelId::new(7_378_922);
    crate::services::channel_roles::config_projection::remember_thread_parent(channel, parent);
    let unnamed = format!("channel {channel}");
    let participant = UserRecord::new(UserId::new(18), "{{channel_id}}");
    let one = std::slice::from_ref(&participant);
    let full = PromptProfiles::foreground(DispatchProfile::Full);
    let inspecting = PromptProfiles::inspection(DispatchProfile::Full);
    let workspace = root.path().join("{{channel_id}}");
    let docs = workspace.join("docs");
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("source-of-truth.md"), "").unwrap();
    let role = test_role_binding("channel-fixture");
    let build = |context: ChannelContext,
                 participants: &[UserRecord],
                 profiles: PromptProfiles,
                 claude: bool| {
        let built = build_system_prompt_with_manifest(
            context,
            participants,
            workspace.to_str().unwrap(),
            channel,
            channel,
            "tok",
            Some(&role),
            profiles,
            None,
            None,
            None,
            false,
            claude,
            None,
            Some("channel-templates"),
        );
        let manifest = built.manifest.as_ref().unwrap();
        assert_eq!(
            manifest.total_input_bytes,
            i64::try_from(built.system_prompt.len()).unwrap()
        );
        built
    };
    for (provider, name, profiles, expected) in [
        (
            ProviderKind::Claude,
            Some("general"),
            full,
            "channel #general",
        ),
        (
            ProviderKind::Codex,
            Some("{{channel_id}}"),
            full,
            "channel #{{channel_id}}",
        ),
        (ProviderKind::Codex, None, full, unnamed.as_str()),
        (
            ProviderKind::Antigravity,
            Some("general"),
            full,
            "channel #general",
        ),
    ] {
        let ctx = ChannelContext::new(name, Some("team"), &provider, false);
        let built = build(ctx, &[], profiles, provider == ProviderKind::Claude);
        let prompt = &built.system_prompt;
        assert!(prompt.contains(&format!("Discord context: {expected}")));
        assert_eq!(prompt.contains("(category: team)"), name.is_some());
        let route = prompt
            .match_indices('{')
            .map(|(i, _)| serde_json::Deserializer::from_str(&prompt[i..]))
            .filter_map(|de| de.into_iter::<AttachRoutineBody>().next()?.ok())
            .find(|body| body.delivery_channel_id.is_some())
            .expect("main-channel reminder routing");
        assert_eq!(route.requester_channel_id, Some(channel.to_string()));
        assert_eq!(route.delivery_channel_id, Some(parent.to_string()));
        assert!(prompt.contains("- none recorded yet"));
        assert!(!prompt.contains("[DM requester]"));
        assert!(prompt.contains(workspace.to_str().unwrap()));
        assert!(prompt.contains("[Shared Agent Rules Index]"));
        assert!(!prompt.contains("docs/source-of-truth.md"));
        assert!(prompt.contains("[Context Compression]") && prompt.contains("[ADK API Usage]"));
        let manifest = built.manifest.unwrap();
        for layer in manifest.layers.iter().filter(|layer| {
            matches!(
                layer.layer_name.as_str(),
                "context_compression" | "shared_agent_rules" | "api_friction_guidance"
            )
        }) {
            let text = layer.full_content.as_deref().unwrap();
            assert!(prompt.contains(text));
        }
    }
    fs::write(docs.join("memory-scope.md"), "").unwrap();
    let dm = || ChannelContext::new(None, None, &ProviderKind::Claude, true);
    let normal = build(dm(), one, full, true);
    assert!(normal.system_prompt.contains("Discord context: DM"));
    assert!(
        normal
            .system_prompt
            .contains("{{channel_id}} (ID: 18) [DM requester]")
    );
    assert!(normal.system_prompt.contains("docs/source-of-truth.md"));
    let two = [
        UserRecord::new(UserId::new(19), "one"),
        UserRecord::new(UserId::new(20), "two"),
    ];
    let multi = build(dm(), &two, full, true).system_prompt;
    assert!(!multi.contains("[DM requester]"));
    assert!(multi.contains("- one (ID: 19)\n- two (ID: 20)"));
    for profile in [DispatchProfile::Lite, DispatchProfile::ReviewLite] {
        let built = build(dm(), one, PromptProfiles::foreground(profile), true);
        assert!(!built.system_prompt.contains("[Context Compression]"));
        assert!(!built.system_prompt.contains("[ADK API Usage]"));
    }
    let base = config.join("base-discord.md");
    let template = fs::read_to_string(root.path().join("prompts/base-discord.md")).unwrap();
    fs::write(
        &base,
        "한글\n{{#if channel.name}}\npresent\n{{/if}}\n{{#each participants}}[{{channel_id}}:{{participant.label}}]{{/each}}",
    )
    .unwrap();
    let name = r#"<a&b> {"k":"{{channel_id}}"}"#;
    let literal = UserRecord::new(UserId::new(21), name);
    let empty = ChannelContext::new(Some(""), None, &ProviderKind::Claude, false);
    let snapshot = build(empty, &[literal], full, true).system_prompt;
    assert!(snapshot.contains(&format!("한글\n\npresent\n\n[{channel}:{name} (ID: 21)]")));
    let custom = template
        .replace(template.lines().next().unwrap(), "새 서문")
        .replace("Discord context:", "대화:")
        .replace("[DM requester]", "[요청자]");
    fs::write(&base, &custom).unwrap();
    let edited = build(dm(), one, full, true);
    let (block, _) = edited
        .system_prompt
        .split_once("\n\n<adk:tool-output-efficiency>")
        .unwrap();
    assert!(block.contains("새 서문\n대화: DM") && block.contains("(ID: 18) [요청자]"));
    let manifest = edited.manifest.unwrap();
    assert_eq!(
        manifest.layers[0].content_sha256,
        prompt_manifest_content_sha256(block)
    );
    assert!(manifest.layers[0].full_content.is_none());
    fs::write(&base, "{{#each participants}}{{participant.bad}}{{/each}}").unwrap();
    for profiles in [inspecting, full] {
        let broken = build(dm(), &[], profiles, true);
        assert!(broken.system_prompt.contains("[Context Compression]"));
        assert!(
            !broken
                .manifest
                .unwrap()
                .layers
                .iter()
                .any(|layer| layer.layer_name == "base_discord")
        );
    }
    fs::remove_file(base).unwrap();
    assert_rule_snapshots(root.path(), channel);
}

fn assert_rule_snapshots(root: &Path, channel: ChannelId) {
    use crate::services::provider::ProviderKind;

    let mut role = test_role_binding("fixture-role");
    let role_file = root.join("fixture-role.md");
    fs::write(&role_file, "Synthetic role {{agent.id}}.").unwrap();
    role.prompt_file = role_file.display().to_string();
    role.peer_agents_enabled = false;
    fs::copy(
        Path::new(crate::runtime_layout::REPO_ROOT).join("prompts/agentdesk-runtime-guide.md"),
        root.join("prompts/agentdesk-runtime-guide.md"),
    )
    .unwrap();
    let shared = crate::runtime_layout::shared_prompt_path(root);
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    fs::write(shared, "<!-- profile: full -->\nSynthetic shared for full.\n<!-- /profile -->\n<!-- profile: review-lite -->\nSynthetic shared for review.\n<!-- /profile -->").unwrap();
    let full = PromptProfiles::foreground(DispatchProfile::Full);
    let foreground = "shared_agent_rules role_binding_contract longterm_memory_contract";
    for (provider, name, profile, snapshot) in [
        (ProviderKind::Claude, Some("general"), full, foreground),
        (ProviderKind::Codex, Some("general"), full, foreground),
        (
            ProviderKind::Codex,
            None,
            PromptProfiles::foreground(DispatchProfile::ReviewLite),
            "review_rules shared_agent_rules role_binding_contract",
        ),
        (ProviderKind::Antigravity, Some("general"), full, foreground),
        (
            ProviderKind::Claude,
            Some("general"),
            PromptProfiles::foreground(DispatchProfile::Lite),
            "lite_channel_rules",
        ),
    ] {
        let built = build_system_prompt_with_manifest(
            ChannelContext::new(name, Some("team"), &provider, false),
            &[],
            "/fixture/i8690",
            channel,
            channel,
            "tok",
            Some(&role),
            profile,
            None,
            Some("- note.md"),
            None,
            false,
            provider == ProviderKind::Claude,
            None,
            Some("registered-rule-snapshot"),
        );
        let manifest = built.manifest.unwrap();
        let actual = manifest
            .layers
            .iter()
            .map(|layer| layer.layer_name.as_str())
            .filter(|name| {
                matches!(
                    *name,
                    "review_rules"
                        | "lite_channel_rules"
                        | "shared_agent_rules"
                        | "role_binding_contract"
                        | "longterm_memory_contract"
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(actual, snapshot);
        assert_eq!(
            built
                .system_prompt
                .contains("</adk:longterm-memory>\n- note.md"),
            snapshot.contains("longterm_memory_contract")
        );
        assert_eq!(
            manifest.total_input_bytes,
            i64::try_from(built.system_prompt.len()).unwrap()
        );
        assert_eq!(
            built.system_prompt.contains("Synthetic role fixture-role."),
            snapshot != "lite_channel_rules"
        );
        assert_eq!(
            built.system_prompt.contains("Synthetic shared for review."),
            name.is_none()
        );
        println!(
            "{provider:?} name={name:?} profile={profile:?} prompt_manifest.total_input_bytes={}",
            manifest.total_input_bytes
        );
    }
}
