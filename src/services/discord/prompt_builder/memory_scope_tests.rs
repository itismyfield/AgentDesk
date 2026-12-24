use super::*;
use std::fs;
use std::path::{Path, PathBuf};

fn full_memento_prompt(
    current_path: &Path,
    channel_id: u64,
    role_binding: Option<&RoleBinding>,
) -> String {
    let _runtime = runtime_with_tool_output_template();
    let current_path = current_path.to_string_lossy().replace('\\', "/");
    let settings = ResolvedMemorySettings {
        backend: MemoryBackendKind::Memento,
        ..ResolvedMemorySettings::default()
    };
    build_system_prompt(
        "ctx",
        &[],
        &current_path,
        ChannelId::new(channel_id),
        "tok",
        role_binding,
        DispatchProfile::Full,
        None,
        None,
        Some(role_binding.map_or(&settings, |binding| &binding.memory)),
        true,
        true,
    )
}

#[test]
fn full_memento_prompt_carries_tool_feedback_contract() {
    // Full dispatch with Memento MCP must carry the tool_feedback contract.
    let prompt = full_memento_prompt(Path::new("/tmp/agentdesk"), 1, None);

    assert!(
        prompt.contains("[Proactive Memory Guidance]"),
        "Full+memento prompt must include the proactive memory guidance block, got: {prompt}"
    );
    assert!(
        prompt.contains(
            "feedback contract: only when `recall`/`context` results guide a decision or are \
             clearly wrong, call `mcp__memento__tool_feedback` once"
        ),
        "Full+memento prompt must carry the conditional tool_feedback contract, got: {prompt}"
    );
    assert!(!prompt.contains("in the same turn you use"));
    assert!(prompt.contains("required: `tool_name`, `relevant`, `sufficient`"));
    assert!(prompt.contains("optional: `search_event_id`, `fragment_judgments`"));
    // Deferred-tool loading instruction.
    assert!(prompt.contains("ToolSearch `select:mcp__memento__tool_feedback`"));
    // #5168: the model owns its own recall now — the Full prompt must not carry
    // the automatic-recall ownership claim any more.
    assert!(
        !prompt.contains("Do not call `context` or `recall`"),
        "#5168: the do-not-call-context instruction must be gone, got: {prompt}"
    );
}

fn agentdesk_checkout(root: &Path) -> PathBuf {
    let checkout = root.join("AgentDesk");
    let docs = checkout.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("source-of-truth.md"), "").unwrap();
    std::fs::write(docs.join("memory-scope.md"), "").unwrap();
    checkout
}

fn assert_agentdesk_workspace_spelling(prompt: &str) {
    let policy = prompt
        .lines()
        .find(|line| line.starts_with("- full memory policy:"))
        .expect("the final prompt must include the AgentDesk memory policy");
    assert!(policy.contains("`docs/memory-scope.md`"));
    assert!(
        policy.contains(
            "For calls with a `workspace` field, use `workspace=agentdesk` when targeting the AgentDesk workspace."
        ),
        "expected the conditional lowercase workspace rule, got: {policy}"
    );
    assert!(policy.contains("Follow the scope hints. Omit `workspace` for global writes."));
    assert!(policy.contains("Never use `AgentDesk` as `workspace` or `agentId`."));
}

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
fn agentdesk_workspace_spelling_keeps_grouped_prompt_scope() {
    let root = tempfile::tempdir().unwrap();
    let checkout = agentdesk_checkout(root.path());
    let mut binding = test_role_binding("ch-td");
    binding.memory.backend = MemoryBackendKind::Memento;
    binding.memory.memory_group = Some("agentdesk".into());
    let prompt = full_memento_prompt(&checkout, 4242, Some(&binding));
    assert!(prompt.contains("read=`workspace=agentdesk, agentId=ch-td`"));
    assert!(prompt.contains("default write (private)=`workspace=agentdesk, agentId=ch-td`"));
    assert!(prompt.contains("group shared=`workspace=agentdesk, agentId=default`"));
    assert!(prompt.contains("global=`agentId=default` (omit workspace)"));
    assert!(!prompt.contains("agent-private="));
    assert_agentdesk_workspace_spelling(&prompt);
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
    use crate::services::discord::response_sanitizer::sanitize_hidden_context;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::UserId;

    let root = runtime_with_tool_output_template();
    let config = crate::runtime_layout::config_dir(root.path());
    fs::create_dir_all(&config).unwrap();
    let channel = ChannelId::new(7_378_904);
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
    for (provider, name, thread, profiles, expected) in [
        (
            ProviderKind::Claude,
            Some("general"),
            false,
            full,
            "channel #general",
        ),
        (
            ProviderKind::Codex,
            Some("{{channel_id}}"),
            false,
            full,
            "channel #{{channel_id}}",
        ),
        (
            ProviderKind::Codex,
            None,
            false,
            PromptProfiles::headless(DispatchProfile::Full),
            "headless channel 7378904 (no bound channel name)",
        ),
        (
            ProviderKind::Antigravity,
            Some("general"),
            false,
            full,
            "channel #general",
        ),
        (
            ProviderKind::Codex,
            Some("topic"),
            true,
            full,
            "channel #topic",
        ),
    ] {
        let ctx = ChannelContext::new(name, Some("team"), &provider, false, thread);
        let built = build(ctx, &[], profiles, provider == ProviderKind::Claude);
        let prompt = &built.system_prompt;
        assert!(prompt.contains(&format!("Discord context: {expected}")));
        assert_eq!(prompt.contains("(category: team)"), name.is_some());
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
            assert_eq!(
                sanitize_hidden_context(&format!("{text}\n\n실제 답변")),
                "실제 답변"
            );
        }
    }
    fs::write(docs.join("memory-scope.md"), "").unwrap();
    let dm = || ChannelContext::new(None, None, &ProviderKind::Claude, true, false);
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
    let literal = UserRecord::new(UserId::new(21), r#"<a&b> {"k":"{{channel_id}}"}"#);
    let empty = ChannelContext::new(Some(""), None, &ProviderKind::Claude, false, false);
    let snapshot = build(empty, &[literal], full, true).system_prompt;
    assert!(
        snapshot.contains("한글\n\npresent\n\n[7378904:<a&b> {\"k\":\"{{channel_id}}\"} (ID: 21)]")
    );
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
    assert_eq!(
        sanitize_hidden_context(&format!("{block}\n\n- 실제 답변")),
        "- 실제 답변"
    );
    let quoted = format!("```text\n{block}\n```");
    assert_eq!(sanitize_hidden_context(&quoted), quoted);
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
    fs::write(shared, "<!-- profile: full -->\nSynthetic shared for full.\n<!-- /profile -->\n<!-- profile: headless -->\nSynthetic shared for headless.\n<!-- /profile -->").unwrap();
    fs::create_dir_all(root.join("runtime")).unwrap();
    fs::write(
        root.join("runtime/review-tuning-guidance.txt"),
        "Synthetic review guidance.",
    )
    .unwrap();
    let full = PromptProfiles::foreground(DispatchProfile::Full);
    let foreground = "shared_agent_rules role_binding_contract longterm_memory_contract";
    for (provider, name, thread, profile, snapshot) in [
        (
            ProviderKind::Claude,
            Some("general"),
            false,
            full,
            foreground,
        ),
        (
            ProviderKind::Codex,
            Some("general"),
            false,
            full,
            foreground,
        ),
        (
            ProviderKind::Codex,
            None,
            false,
            PromptProfiles::headless(DispatchProfile::ReviewLite),
            "review_rules review_tuning shared_agent_rules role_binding_contract",
        ),
        (ProviderKind::Codex, Some("topic"), true, full, foreground),
        (
            ProviderKind::Antigravity,
            Some("general"),
            false,
            full,
            foreground,
        ),
        (
            ProviderKind::Claude,
            Some("general"),
            false,
            PromptProfiles::foreground(DispatchProfile::Lite),
            "lite_channel_rules",
        ),
    ] {
        let built = build_system_prompt_with_manifest(
            ChannelContext::new(name, Some("team"), &provider, false, thread),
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
                        | "review_tuning"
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
            built
                .system_prompt
                .contains("Synthetic shared for headless."),
            name.is_none()
        );
        println!(
            "{provider:?} name={name:?} profile={profile:?} thread={thread} prompt_manifest.total_input_bytes={}",
            manifest.total_input_bytes
        );
    }
}

#[test]
fn moved_rule_templates_match_pre_move_bodies() {
    use crate::services::discord::prompt_builder::runtime_guide::{Bindings, render_section};
    use crate::services::discord::response_sanitizer::PromptSection;

    let _root = runtime_with_prompt_templates();
    let values = Bindings::default()
        .value("guidance", Some("Synthetic review guidance.".to_owned()))
        .value("rules", Some("Synthetic shared rules.".to_owned()));
    for (section, before, intended) in [
        (
            PromptSection::ReviewRules,
            "[Review Rules]\n- 한국어로 소통한다\n- 리뷰 결과는 GitHub issue 코멘트로 남긴다",
            &[
                ("한국어로 소통한다", "Communicate in Korean."),
                (
                    "리뷰 결과는 GitHub issue 코멘트로 남긴다",
                    "Leave review results as comments on the GitHub issue.",
                ),
            ][..],
        ),
        (
            PromptSection::ReviewTuning,
            "[Review Tuning — 과거 리뷰 정확도 기반 가이던스]\nSynthetic review guidance.",
            &[(
                "과거 리뷰 정확도 기반 가이던스",
                "Guidance Based on Past Review Accuracy",
            )],
        ),
        (
            PromptSection::LiteChannelRules,
            "[Lite Channel Rules]\n- 한국어로 간결하게 소통한다\n- 현재 요청에 필요한 범위만 확인하고 불필요한 파일 탐색을 피한다\n- 큰 변경이나 장시간 작업이 필요하면 먼저 범위와 다음 행동을 짧게 확인한다",
            &[
                (
                    "한국어로 간결하게 소통한다",
                    "Communicate concisely in Korean.",
                ),
                (
                    "현재 요청에 필요한 범위만 확인하고 불필요한 파일 탐색을 피한다",
                    "Inspect only what the current request requires and avoid unnecessary file exploration.",
                ),
                (
                    "큰 변경이나 장시간 작업이 필요하면 먼저 범위와 다음 행동을 짧게 확인한다",
                    "If the task requires a large change or prolonged work, briefly confirm the scope and next action first.",
                ),
            ],
        ),
        (
            PromptSection::SharedAgentRules,
            "[Shared Agent Rules]\nSynthetic shared rules.",
            &[],
        ),
        (
            PromptSection::RoleBinding,
            "[Channel Role Binding]\n\
             The following role definition is authoritative for this Discord channel.\n\
             Answer as this role and stay within its scope.\n\
             Do NOT override it with a generic assistant persona or by inferring a different role from repository files,\n\
             unless the user explicitly asks you to audit or compare role definitions.",
            &[],
        ),
        (
            PromptSection::LongtermMemory,
            "[Long-term Memory]\n\
             Available memory files for this agent. Use the Read tool to load full content when needed:",
            &[],
        ),
    ] {
        let after = apply_intended(before, intended);
        let rendered = render_section(section, &values).expect("registered template");
        assert_eq!(rendered.text, section.frame(&after));
    }
}

fn apply_intended(before: &str, intended: &[(&str, &str)]) -> String {
    intended.iter().fold(before.to_owned(), |text, (old, new)| {
        assert!(text.contains(old), "{old}");
        text.replace(old, new)
    })
}

#[test]
fn moved_base_template_matches_pre_move_body() {
    use crate::services::discord::prompt_builder::channel_vm::ChannelVm;
    use crate::services::discord::response_sanitizer::PromptSection;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::UserId;

    let _root = runtime_with_prompt_templates();
    let user = UserRecord::new(UserId::new(18), "one");
    let user = std::slice::from_ref(&user);
    let file_example = ("mod.rs:2700", "mod.rs");
    for (name, direct, headless, participants, context, listed, intended) in [
        (
            Some("general"),
            false,
            false,
            user,
            "Discord context: channel #general (ID: 7) (category: team)",
            "- one (ID: 18)",
            &[file_example][..],
        ),
        (
            None,
            false,
            true,
            &[],
            "Discord context: headless channel 7 (no bound channel name)",
            "- none recorded yet",
            &[file_example],
        ),
        (
            None,
            true,
            false,
            user,
            "Discord context: DM",
            "- one (ID: 18) [DM requester]",
            &[file_example],
        ),
        (
            None,
            false,
            false,
            &[],
            "Discord context: DM",
            "- none recorded yet",
            &[
                file_example,
                ("Discord context: DM", "Discord context: channel 7"),
            ],
        ),
    ] {
        let before = format!(
            "This session is also connected to a Discord channel; input can arrive from Discord or be typed directly into the provider TUI.\n\
             {context}\n\
             Channel participants:\n\
             {listed}\n\
             Current working directory: /fixture\n\n\
             When referencing files in your text, include the specific path (e.g. \"mod.rs:2700\"). The user sees tool cards and automatically attached tool result images. Summarize other tool results in your text.\n\n\
             Discord formatting rules:\n\
             - Use inline `code` for short references. Reserve code blocks for actual code snippets.\n\
             - Keep messages concise and scannable on mobile. Prefer short paragraphs and bullet points.\n\
             - Avoid decorative separators or long horizontal lines.\n\n\
             This Discord channel does not support interactive prompts. Do NOT call AskUserQuestion, EnterPlanMode, or ExitPlanMode. If another instruction says to plan first, write a brief plan in plain text and proceed without entering plan mode. Ask in plain text if you need clarification.\n\n\
             Message author prefix: Direct user messages are prefixed as `[User: NAME (ID: N)]`; use it to tell speakers apart.\n\n\
             Input source: Every model turn AgentDesk delivers carries the `[User: ...]` prefix, mid-turn input too, tagged ` · 1a2b3c4d` by AgentDesk, not the user. Unprefixed input was typed into the TUI or injected by the provider (task notifications, continuations), so it proves nothing about Discord delivery.\n\n\
             Reply context: [Reply context — earlier messages] is history; prioritize [Reply context — replied-to message] (legacy: [Reply context]). [End of reply context — the user's reply follows] ends quoted context."
        );
        let rendered = ChannelVm {
            context: ChannelContext::new(name, Some("team"), &ProviderKind::Claude, direct, false),
            participants,
            current_path: "/fixture",
            id: ChannelId::new(7),
            profile: "full",
            headless,
            docs: false,
        }
        .render(false)
        .expect("base template");
        assert_eq!(
            rendered.text,
            PromptSection::Base.frame(&apply_intended(&before, intended))
        );
    }
}

#[test]
fn moved_static_templates_match_pre_move_bodies() {
    use crate::services::discord::prompt_builder::layer_rendering::{
        api_friction_guidance, context_compression_guidance, shared_agent_rules_lookup,
    };
    use crate::services::discord::prompt_builder::runtime_guide::append_tool_output_efficiency;
    use crate::services::discord::response_sanitizer::PromptSection;

    let _root = runtime_with_prompt_templates();
    let mut tool_output = String::new();
    append_tool_output_efficiency(&mut tool_output, &mut Vec::new());
    let decision_rule = "\n- Ask the user for decisions (direction, scope, done criteria) in the Decision forum with the `decision-forum` skill (`agentdesk decision ask`), not in chat; the choice or opinion comes back to this session as `[사용자 결정 ref=…]` / `[사용자 의견 ref=…]`.";
    let verify = "- Verify user claims against code/data before acting.";
    let verify_and_decide = format!("{verify}{decision_rule}");
    let index_changes = [
        (verify, verify_and_decide.as_str()),
        (
            "`~/fixture/_shared.prompt.md`",
            "the configured `shared_prompt`",
        ),
    ];
    for (section, rendered, before, intended) in [
        (
            PromptSection::Compression,
            context_compression_guidance().unwrap().text,
            "[Context Compression]\n\
             Only when asked to write a continuation summary (`/compact`, handoff, recovery), use `Goal`, `Progress`, `Decisions`, `Files`, `Next`; provider-managed automatic compaction uses its own contract.\n\
             - Preserve latest intent, progress, decisions, unresolved blockers/failures, relevant files, and next action.\n\
             - Replace raw logs and stale tool chatter with [이전 결과 — 3줄 요약: cargo test failed in src/foo.rs because ...]; omit resolved repetition.",
            &[("src/foo.rs", "<source-file>")][..],
        ),
        (
            PromptSection::Api,
            api_friction_guidance(DispatchProfile::Full).unwrap().text,
            "[ADK API Usage]\n\
             Before ADK API work, inspect `GET /api/docs`, then `/api/docs/{group}/{category}`; docs override guessed CLI/source patterns. If missing or wrong, do not query the DB directly; emit one standalone `API_FRICTION: {...}` final-response line (endpoint, friction_type, summary, workaround, suggested_fix); runtime strips it.",
            &[],
        ),
        (
            PromptSection::Rules,
            shared_agent_rules_lookup(false).unwrap().text,
            "[Shared Agent Rules Index]\n\
             - Keep changes scoped, verified, and no broader than the current request.\n\
             - Verify user claims against code/data before acting.\n\
             - Full shared prompt source: `~/fixture/_shared.prompt.md`; read it only when the task needs the detailed shared policy.",
            &index_changes,
        ),
        (
            PromptSection::Rules,
            shared_agent_rules_lookup(true).unwrap().text,
            "[Shared Agent Rules Index]\n\
             - Keep changes scoped, verified, and no broader than the current request.\n\
             - Verify user claims against code/data before acting.\n\
             - Source-of-truth map: `docs/source-of-truth.md`; read it before editing prompts, config, skills, policies, or memory surfaces.\n\
             - Full shared prompt source: `~/fixture/_shared.prompt.md`; read it only when the task needs the detailed shared policy.",
            &index_changes,
        ),
        (
            PromptSection::ToolOutputEfficiency,
            tool_output,
            "[Tool Output Efficiency]\n\
             Constrain output before invoking a tool; a post-hoc summary cannot reclaim dumped context.\n\
             - Bash: use SQL LIMIT, targeted `rg`, or `head`; avoid broad grep and large tail counts\n\
             - Read/Grep: narrow ranges, globs, types, and head limits; do not dump whole files\n\
             - Keep only task-relevant output",
            &[("task-relevant output", "task-relevant output.")],
        ),
    ] {
        assert_eq!(rendered, section.frame(&apply_intended(before, intended)));
    }
}

#[test]
fn moved_memory_template_matches_pre_move_bodies() {
    use crate::services::discord::prompt_builder::memory_guidance::proactive_memory_guidance;
    use crate::services::discord::response_sanitizer::PromptSection;

    let _root = runtime_with_tool_output_template();
    let memento = "[Proactive Memory Guidance]\n\
        `memento` memory is available. Use `recall` MCP tool for explicit past-context/error/config lookups; use `remember` MCP tool only for confirmed, previously unstored knowledge, including user preferences, personal or family facts, decision rationale, and reusable lessons. Amend existing facts for corrections; store nothing when there is no new knowledge. Do not copy canonical configuration or policy text.\n\
        - scope hints: ";
    let policy = "\n- full memory policy: `docs/memory-scope.md` (read before broad cleanup or scope changes). For calls with a `workspace` field, use `workspace=agentdesk` when targeting the AgentDesk workspace. Follow the scope hints. Omit `workspace` for global writes. Never use `AgentDesk` as `workspace` or `agentId`.";
    let feedback = "\n- feedback contract: only when `recall`/`context` results guide a decision or are clearly wrong, call `mcp__memento__tool_feedback` once (required: `tool_name`, `relevant`, `sufficient`; optional: `search_event_id`, `fragment_judgments`).";
    let deferred = " If the tool is deferred, load it first via ToolSearch `select:mcp__memento__tool_feedback`.";
    for (backend, fallback, group, docs, claude, before) in [
        (
            MemoryBackendKind::File,
            true,
            None,
            false,
            true,
            "[Proactive Memory Guidance — Fallback Mode]\n\
             memento is configured but unreachable; memory has degraded to the local fallback. Use `/api/memory/recall` for explicit past-context/error/config lookups. HOLD permanent writes: do NOT commit confirmed decisions, root causes, or config changes to the degraded store — record them with `remember` once memento recovers.".to_owned(),
        ),
        (
            MemoryBackendKind::File,
            false,
            None,
            false,
            true,
            "[Proactive Memory Guidance]\n\
             `local` memory is available. Use `/api/memory/recall` for explicit past-context/error/config lookups; use `/api/memory/remember` only for confirmed decisions, root causes, or config changes.".to_owned(),
        ),
        (
            MemoryBackendKind::Memento,
            false,
            Some("family"),
            false,
            true,
            format!("{memento}read=`workspace=family, agentId=ch-td`; default write (private)=`workspace=family, agentId=ch-td`; group shared=`workspace=family, agentId=default`; global=`agentId=default` (omit workspace).{feedback}{deferred}"),
        ),
        (
            MemoryBackendKind::Memento,
            false,
            None,
            true,
            false,
            format!("{memento}project=`workspace=agentdesk, agentId=default`; agent-private=`workspace=agentdesk-ch-td, agentId=ch-td`.{policy}{feedback}"),
        ),
    ] {
        let mut role = test_role_binding("ch-td");
        role.memory.memory_group = group.map(str::to_owned);
        let settings = ResolvedMemorySettings {
            backend,
            memento_fallback: fallback,
            ..ResolvedMemorySettings::default()
        };
        let rendered = proactive_memory_guidance(
            Some(&settings),
            ("/fixture/AgentDesk", docs),
            ChannelId::new(7_378_905),
            Some(&role),
            DispatchProfile::Full,
            true,
            claude,
        )
        .expect("memory template");
        assert_eq!(rendered.text, PromptSection::Memory.frame(&before));
    }
}
