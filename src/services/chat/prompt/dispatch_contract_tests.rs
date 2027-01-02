use super::runtime_guide::template_fixtures::{
    SECRETARY_ACK, SECRETARY_POLICY, install_prompt_templates, runtime_with_prompt_templates,
    runtime_with_tool_output_template,
};
use super::*;
use crate::domain::memory::MemoryBackendKind;
use crate::services::chat::settings::RoleBinding;

pub(super) fn prompt_manifest_content_sha256(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(content.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn build_prompt_with_optional_manifest_for() -> BuiltSystemPrompt {
    build_system_prompt_with_manifest(
        "ctx",
        None,
        "/tmp",
        ChannelId::new(1),
        ChannelId::new(1),
        "tok",
        None,
        PromptProfiles::foreground(DispatchProfile::Full),
        None,
        None,
        None,
        false,
        false,
        None,
        Some("turn-current-task-test"),
    )
}

pub(super) fn test_role_binding(role_id: &str) -> RoleBinding {
    RoleBinding {
        role_id: role_id.to_string(),
        prompt_file: "/nonexistent".to_string(),
        provider: None,
        model: None,
        reasoning_effort: None,
        peer_agents_enabled: true,
        memory: Default::default(),
    }
}

#[test]
fn issue_4313_prompt_policy_contract() {
    let _root = runtime_with_tool_output_template();
    let built = build_prompt_with_optional_manifest_for();
    let prompt = built.system_prompt;
    println!("Full prompt bytes={}", prompt.len());

    assert!(prompt.contains(
        "If another instruction says to plan first, write a brief plan in plain text and proceed without entering plan mode"
    ));
    assert_eq!(
        prompt.matches("inspect `GET /api/docs`").count(),
        1,
        "the runtime prompt must have one canonical docs-first API order: {prompt}"
    );
    assert!(prompt.contains("docs override guessed CLI/source patterns"));
    assert!(prompt.contains("Constrain output before invoking a tool"));
    assert!(!prompt.contains("summarize the result instead of pasting raw output"));
    assert!(!prompt.contains("10 lines"));
    assert!(prompt.contains("provider-managed automatic compaction uses its own contract"));
    assert!(!prompt.contains("docs/memory-scope.md"));
}

#[test]
fn secretary_channel_replaces_peer_directory() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};

    isolated(|| {
        let fixture = Fixture::new();
        install_prompt_templates(fixture.root());
        let config = "discord: {secretary_channels: ['7378902']}\n\
                      agents:\n  - {id: triage, name: Triage, provider: claude}\n  \
                      - {id: build-specialist, name: Build Specialist, provider: claude, peer_keywords: [build-failures]}";
        fixture.install(config, config);
        let secretary = ChannelId::new(7_378_902);
        let mut binding = test_role_binding("triage");
        let role_prompt = fixture.root().join("triage.md");
        std::fs::write(&role_prompt, "Triage role prompt").unwrap();
        binding.prompt_file = role_prompt.display().to_string();
        let build = |channel, profiles| {
            build_system_prompt_with_manifest(
                "ctx",
                None,
                fixture.root().to_str().unwrap(),
                channel,
                secretary,
                "test-token",
                Some(&binding),
                profiles,
                None,
                None,
                None,
                false,
                false,
                None,
                Some("turn-secretary-guidance"),
            )
        };

        for channel in [ChannelId::new(7_378_903), secretary] {
            let normal = build(channel, PromptProfiles::foreground(DispatchProfile::Full));
            let inspected = build(channel, PromptProfiles::inspection(DispatchProfile::Full));
            assert_eq!(normal.system_prompt, inspected.system_prompt);
            assert_eq!(normal.manifest, inspected.manifest);

            let is_secretary = channel == secretary;
            let prompt = &normal.system_prompt;
            for (text, expected) in [
                ("[Peer Agent Directory]", !is_secretary),
                ("agentdesk send-to-agent", !is_secretary),
                ("[Secretary Delegation]", is_secretary),
                ("POST /api/agents/{id}/handoff", is_secretary),
                ("\"delegation\": true", is_secretary),
                ("Build Specialist", true),
                ("build-failures", true),
            ] {
                assert_eq!(prompt.contains(text), expected, "{channel}: {text}");
            }
            let manifest = normal.manifest.unwrap();
            let mut guidance_layers = manifest.layers.iter().filter(|layer| {
                matches!(
                    layer.layer_name.as_str(),
                    "peer_agent_directory" | "secretary_delegation"
                )
            });
            let layer = guidance_layers.next().expect("guidance layer");
            let expected_layer = if is_secretary {
                "secretary_delegation"
            } else {
                "peer_agent_directory"
            };
            assert_eq!(layer.layer_name, expected_layer);
            assert!(layer.enabled);
            assert!(prompt.contains(layer.full_content.as_deref().unwrap()));
            assert!(guidance_layers.next().is_none());
            if is_secretary {
                use crate::services::agent_identity::{identity_from_parts, identity_label};
                let provider = crate::domain::provider::ProviderKind::Claude;
                let identity = identity_from_parts(
                    "build-specialist",
                    "Build Specialist",
                    provider,
                    None,
                    None,
                );
                let before = format!(
                    "[Secretary Delegation]\n\
                     Answer questions, opinions, and design discussions directly in any area and delegate only when execution is needed. Use the specified ID, else `auto`. Keep one unique `origin_id` per task across retries. For unlisted, ask once who should do it. For undecided, choose by candidates' peer_keywords without asking for approval or delegate to yourself by ID in a new thread if unclear. Resend once with that ID, never auto.\n\
                     `POST /api/agents/{{id}}/handoff` with `{{\"from_agent_id\": \"<your ID>\", \"origin_id\": \"<unique task ID>\", \"prompt\": \"<task, context, limits, wanted result>\", \"routing_prompt\": \"<task only, no history, names, channels or secrets>\", \"delegation\": true, \"requester_channel_id\": \"7378902\"}}`.\n\
                     Optional `channel_kind` is cc for Claude, cdx for Codex, either for agy. Report failures.\n\
                     The server updates one card and wakes you with the result unless `expect_reply` is false.\n\
                     Set `next_check_at` (RFC 3339) to flag overdue work. To reassign, stop it first and pass its origin as `supersedes_origin_id`. If unconfirmed, tell the user and start no replacement.\n\
                     \"멈춰\" alone means all you started here: current work, schedules, watches, and delegations. Without asking, list them with `GET /api/automations?requester=me&caller_channel_id=7378902`, stop each with `POST /api/automations/control` `{{\"action\": \"stop\", \"scope\": \"item\", \"id\": \"<item id>\"}}`, then report.\n\
                     When a person must act, first try connected tools and stored credentials. If that fails, ask for exactly one action and list your attempts. If a service such as mail is not connected, always say how: add its MCP server under `mcp_servers` in `agentdesk.yaml`, then run `agentdesk config sync-mcp`. Never reveal secret values, and keep payment and sending approvals with the user.\n\
                     Use `triage` as `from_agent_id`.\n\
                     Available peer agents:\n\
                     - {} (Build Specialist) [id: build-specialist] — best for: build-failures",
                    identity_label(&identity)
                );
                assert_eq!(
                    layer.full_content.as_deref(),
                    Some(
                        format!(
                            "<adk:secretary-delegation>\n{before}\n</adk:secretary-delegation>"
                        )
                        .as_str()
                    )
                );
            } else {
                let label = crate::services::agent_identity::identity_label(
                    &crate::services::agent_identity::identity_from_parts(
                        "build-specialist",
                        "Build Specialist",
                        crate::domain::provider::ProviderKind::Claude,
                        None,
                        None,
                    ),
                );
                let expected = format!(
                    "[Peer Agent Directory]\n\
                     Other specialist agents work in this AgentDesk. For requests mostly outside your scope:\n\
                     1. Name 1-2 peer agents that fit better and why.\n\
                     2. Ask \"해당 에이전트에게 전달할까요?\" and wait for approval.\n\
                     3. On approval, call `agentdesk send-to-agent --from <self> --to <peer> --message \"...\" --expect-reply <true|false> [--channel-kind cc|cdx]`. Add `--start-turn` to assign new work and track it on a progress card. For a message or a request for a reply, leave it off. Set `--expect-reply true` when you need a reply or the result, otherwise use `false`.\n\
                     If the user wants your perspective anyway, answer within your scope and note the handoff option.\n\n\
                     Available peer agents:\n\
                     - {label} (Build Specialist) — best for: build-failures"
                );
                assert_eq!(
                    layer.full_content.as_deref(),
                    Some(format!("<adk:peers>\n{expected}\n</adk:peers>").as_str())
                );
            }
        }
        let worker = PromptProfiles {
            delegation_worker: Some(true),
            ..PromptProfiles::foreground(DispatchProfile::Full)
        };
        for channel in [ChannelId::new(7_378_903), secretary] {
            let prompt = build(channel, worker).system_prompt;
            for guidance in ["[Secretary Delegation]", "[Peer Agent Directory]"] {
                assert!(!prompt.contains(guidance), "{channel}: {guidance}");
            }
            assert!(prompt.contains("Triage role prompt"));
        }
        let config = crate::runtime_layout::config_dir(fixture.root());
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("secretary-delegation.md"),
            "[Secretary Delegation]\nDelegate as {{agent.id}}.",
        )
        .unwrap();
        let prompt =
            build(secretary, PromptProfiles::foreground(DispatchProfile::Full)).system_prompt;
        assert!(prompt.contains(
            "<adk:secretary-delegation>\n[Secretary Delegation]\nDelegate as triage.\n</adk:secretary-delegation>"
        ));
        std::fs::write(
            config.join("secretary-delegation.md"),
            "[Secretary Delegation]\n{{unknown}}",
        )
        .unwrap();
        let invalid = build(secretary, PromptProfiles::foreground(DispatchProfile::Full));
        assert!(!invalid.system_prompt.contains("[Secretary Delegation]"));
        assert!(!invalid.system_prompt.contains("[Peer Agent Directory]"));
        assert!(
            invalid
                .manifest
                .unwrap()
                .layers
                .iter()
                .all(|layer| layer.layer_name != "peer_agent_directory")
        );
    });
}

#[test]
fn secretary_kind_preserves_plain_prompt_and_scopes_builtin_rules() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use crate::domain::provider::ProviderKind;

    isolated(|| {
        let fixture = Fixture::new();
        let templates = fixture.root().join("prompts");
        std::fs::create_dir_all(&templates).unwrap();
        for (file, body) in [
            (
                "base-discord.md",
                "base: {{channel_id}} {{#if dm}}dm{{else}}channel{{/if}}",
            ),
            ("context-compression.md", "compression"),
            ("shared-agent-rules-index.md", "rules"),
            ("channel-role-binding.md", "role binding"),
            (
                "peer-agent-directory.md",
                "peer: {{#each peers}}{{peer.name}}{{/each}}",
            ),
            ("adk-api-usage.md", "api"),
            (
                "secretary-policy.md",
                "Disk policy must not override the built-in rules.",
            ),
        ] {
            std::fs::write(templates.join(file), body).unwrap();
        }
        let shipped_delegation = std::fs::read_to_string(
            std::path::Path::new(crate::runtime_layout::REPO_ROOT)
                .join("prompts/secretary-delegation.md"),
        )
        .unwrap();
        std::fs::write(
            templates.join("secretary-delegation.md"),
            &shipped_delegation,
        )
        .unwrap();
        let initial = "discord: {secretary_channels: ['7378902', '7378908']}\n\
            agents:\n  - {id: plain, name: Plain, provider: claude}\n  \
            - {id: secretary, name: Secretary, provider: claude, channels: {claude: {id: '7378904'}}}";
        let updated = initial.replace("name: Secretary,", "name: Secretary, kind: secretary,");
        fixture.install(initial, &updated);
        let snapshot = crate::config::snapshot().unwrap();
        for agent in &snapshot.agents {
            assert!(
                !serde_yaml::to_value(agent)
                    .unwrap()
                    .as_mapping()
                    .unwrap()
                    .contains_key("kind")
            );
        }

        let mut plain = test_role_binding("plain");
        let role = fixture.root().join("plain-role.md");
        std::fs::write(&role, "Plain role.").unwrap();
        plain.prompt_file = role.display().to_string();
        let missing =
            super::super::settings::direct_role_binding(ChannelId::new(7_378_904), None).unwrap();
        assert_eq!(missing.role_id, "secretary");
        assert!(!std::path::Path::new(&missing.prompt_file).is_file());
        let mut secretary = test_role_binding("secretary");
        let role = fixture.root().join("secretary-role.md");
        std::fs::write(&role, "Secretary role.").unwrap();
        secretary.prompt_file = role.display().to_string();

        let full = DispatchProfile::Full;
        let human = PromptProfiles::foreground(full).with_human_origin(true);
        let unknown = PromptProfiles::foreground(full);
        let worker = PromptProfiles {
            delegation_worker: Some(true),
            ..human
        };
        let unknown_worker = PromptProfiles {
            delegation_worker: None,
            ..human
        };
        let handoff =
            serde_json::json!({"human_input": {"origin_id": "dlg:123:0123456789abcdef:secretary"}});
        let delegated = human.with_delegation_origin(Some(&handoff));
        let receipt = serde_json::json!({"human_input": {"origin_id": format!("dlg:ref:{}", "a".repeat(64))}});
        let referenced = human.with_delegation_origin(Some(&receipt));
        let synthetic = PromptProfiles::for_intake(
            full,
            crate::domain::ids::MessageId::new(
                crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 1,
            ),
            true,
        );
        let inspection = PromptProfiles::inspection(full).with_human_origin(true);
        let lite = PromptProfiles::foreground(DispatchProfile::Lite).with_human_origin(true);
        let build = |posted, parent, direct, binding: &RoleBinding, profiles| {
            build_system_prompt_with_manifest(
                ChannelContext::new(None, None, &ProviderKind::Claude, direct),
                None,
                fixture.root().to_str().unwrap(),
                ChannelId::new(posted),
                ChannelId::new(parent),
                "fixture-token",
                Some(binding),
                profiles,
                None,
                None,
                None,
                false,
                false,
                None,
                Some("turn-secretary-kind"),
            )
        };
        const PLAIN_BEFORE: &str = "<adk:base>\nbase: 7378903 channel\n</adk:base>\n\n\
            <adk:compression>\ncompression\n</adk:compression>\n\n\
            <adk:rules>\nrules\n</adk:rules>\n\n\
            <adk:channel-role-binding>\nrole binding\n</adk:channel-role-binding>\n\n\
            Plain role.\n\n<adk:peers>\npeer: Secretary\n</adk:peers>\n\n\
            <adk:api>\napi\n</adk:api>";
        for profile in [human, unknown] {
            let built = build(7_378_903, 7_378_903, false, &plain, profile);
            assert_eq!(built.system_prompt.as_bytes(), PLAIN_BEFORE.as_bytes());
        }
        assert_eq!(
            prompt_manifest_content_sha256(PLAIN_BEFORE),
            "2afb08209763d4349b6563022d98bd7aa0d7bcab2e345000ea084994193dc2db"
        );
        let pre_reload = build(7_378_904, 7_378_904, false, &secretary, human);
        assert!(!pre_reload.system_prompt.contains("[Secretary Policy]"));
        assert!(pre_reload.system_prompt.contains("peer: Plain"));

        fixture.reload();
        let snapshot = crate::config::snapshot().unwrap();
        let agent = snapshot
            .agents
            .iter()
            .find(|agent| agent.id == "secretary")
            .unwrap();
        assert_eq!(
            serde_yaml::to_value(agent).unwrap()["kind"].as_str(),
            Some("secretary")
        );

        for profile in [human, unknown] {
            let built = build(7_378_903, 7_378_903, false, &plain, profile);
            assert_eq!(built.system_prompt.as_bytes(), PLAIN_BEFORE.as_bytes());
        }

        let mut ambiguous = (*snapshot).clone();
        ambiguous.agents.push(agent.clone());
        assert_eq!(ambiguous.secretary_scope(7_378_904, Some(&agent.id)), None);

        const ACK: &str = "먼저 짧게 접수를 알린 뒤 작업한다.";
        const PRIORITY: &str =
            "말투·업무 범위는 역할이, 결제·발송·비밀값 처리는 내장 안전 규칙이 우선한다.";
        assert!(
            SECRETARY_POLICY.chars().count()
                + 1
                + SECRETARY_ACK.chars().count()
                + shipped_delegation.chars().count()
                <= 2_500
        );

        let channel = |id| (id, id, false);
        let thread = |id, parent| (id, parent, false);
        let direct = |id| (id, id, true);
        let main = channel(7_378_904);
        let worker_thread = thread(7_378_907, 7_378_904);
        let plain_role = (&plain, Some("Plain role."));
        let secretary_role = (&secretary, Some("Secretary role."));
        let missing_role = (&missing, None);
        let legacy_only = [false, false, true, false];
        let peer_only = [false, false, false, true];
        let human_full = [true, true, true, false];
        let machine_full = [true, false, true, false];
        let safe_only = [true, false, false, false];
        let human_lite = [true, true, false, false];

        for (name, location, binding, profiles, expected) in [
            ("legacy", channel(7_378_902), plain_role, human, legacy_only),
            (
                "legacy child",
                thread(7_378_909, 7_378_902),
                plain_role,
                human,
                peer_only,
            ),
            ("human", main, secretary_role, human, human_full),
            (
                "agent kind and legacy overlap",
                thread(7_378_908, 7_378_904),
                secretary_role,
                human,
                human_full,
            ),
            ("no role file", main, missing_role, human, human_full),
            (
                "inherited thread",
                thread(7_378_905, 7_378_904),
                missing_role,
                human,
                human_full,
            ),
            (
                "direct assembly",
                direct(7_378_906),
                secretary_role,
                human,
                human_full,
            ),
            (
                "unverified author",
                main,
                secretary_role,
                unknown,
                machine_full,
            ),
            ("worker", worker_thread, secretary_role, worker, safe_only),
            (
                "worker status unknown",
                worker_thread,
                secretary_role,
                unknown_worker,
                safe_only,
            ),
            (
                "specialist handoff",
                main,
                secretary_role,
                delegated,
                safe_only,
            ),
            (
                "receipt reference",
                main,
                secretary_role,
                referenced,
                safe_only,
            ),
            (
                "synthetic foreground",
                main,
                secretary_role,
                synthetic,
                safe_only,
            ),
            ("lite", main, secretary_role, lite, human_lite),
            ("inspection", main, secretary_role, inspection, machine_full),
        ] {
            let (posted, parent, direct) = location;
            let (binding, role_text) = binding;
            let [policy, ack, delegation, peers] = expected;
            let built = build(posted, parent, direct, binding, profiles);
            let prompt = &built.system_prompt;
            assert!(!prompt.contains("Disk policy must not override"), "{name}");
            assert_eq!(
                prompt.matches("[Secretary Policy]").count(),
                usize::from(policy),
                "{name}"
            );
            assert_eq!(prompt.matches(ACK).count(), usize::from(ack), "{name}");
            assert_eq!(
                prompt.matches(PRIORITY).count(),
                usize::from(policy),
                "{name}"
            );
            assert_eq!(
                prompt.matches("[Secretary Delegation]").count(),
                usize::from(delegation),
                "{name}"
            );
            assert_eq!(
                prompt.matches("<adk:peers>").count(),
                usize::from(peers),
                "{name}"
            );
            if delegation {
                for required in [
                    "Answer questions, opinions, and design discussions directly",
                    "delegate only when execution is needed",
                    "delegate to yourself",
                    "Use the specified ID, else `auto`",
                    "For unlisted, ask once",
                    "For undecided, choose by candidates' peer_keywords",
                    "Resend once with that ID, never auto",
                    "task only, no history, names, channels or secrets",
                    "\"delegation\": true",
                ] {
                    assert!(prompt.contains(required), "{name}: {required}");
                }
                let peer = if policy { "Plain" } else { "Secretary" };
                assert!(prompt.contains(peer), "{name}");
                assert!(
                    prompt.contains(format!("\"requester_channel_id\": \"{posted}\"").as_str()),
                    "{name}"
                );
            }
            assert_eq!(
                prompt.contains("<adk:channel-role-binding>"),
                role_text.is_some(),
                "{name}"
            );
            if let Some(role_text) = role_text {
                assert!(prompt.contains(role_text), "{name}");
            }

            let manifest = built.manifest.unwrap();
            for (layer_name, boundary, enabled) in [
                ("secretary_policy", "secretary-policy", policy),
                ("secretary_delegation", "secretary-delegation", delegation),
                ("peer_agent_directory", "peers", peers),
            ] {
                let layers: Vec<_> = manifest
                    .layers
                    .iter()
                    .filter(|layer| layer.layer_name == layer_name)
                    .collect();
                assert_eq!(layers.len(), usize::from(enabled), "{name}: {layer_name}");
                if let Some(layer) = layers.first() {
                    let open = format!("<adk:{boundary}>");
                    let close = format!("</adk:{boundary}>");
                    let (_, body) = prompt.split_once(open.as_str()).unwrap();
                    let (body, _) = body.split_once(close.as_str()).unwrap();
                    let framed = format!("{open}{body}{close}");
                    assert!(layer.enabled);
                    assert!(!layer.is_truncated);
                    assert_eq!(layer.chars, framed.chars().count() as i64);
                    assert_eq!(layer.original_bytes, framed.len() as i64);
                    assert_eq!(
                        layer.content_sha256,
                        prompt_manifest_content_sha256(&framed)
                    );
                    if layer_name == "secretary_policy" {
                        assert_eq!(
                            layer.content_visibility,
                            PromptContentVisibility::AdkProvided
                        );
                        assert_eq!(layer.full_content.as_deref(), Some(framed.as_str()));
                    } else if layer_name == "secretary_delegation" {
                        if policy {
                            assert_eq!(
                                layer.content_visibility,
                                PromptContentVisibility::UserDerived
                            );
                            assert!(layer.full_content.is_none());
                            assert_eq!(layer.redacted_preview.as_deref(), Some("[redacted]"));
                        } else {
                            assert_eq!(
                                layer.content_visibility,
                                PromptContentVisibility::AdkProvided
                            );
                            assert_eq!(layer.full_content.as_deref(), Some(framed.as_str()));
                        }
                    }
                }
            }
        }
        let policy_manifest = |built: &BuiltSystemPrompt| {
            built
                .manifest
                .as_ref()
                .unwrap()
                .layers
                .iter()
                .find(|layer| layer.layer_name == "secretary_policy")
                .map(|layer| (layer.content_sha256.clone(), layer.full_content.clone()))
        };
        let before_override = build(7_378_904, 7_378_904, false, &secretary, human);
        let config_dir = crate::runtime_layout::config_dir(fixture.root());
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("secretary-policy.md"),
            "Disk policy must not override the built-in rules.",
        )
        .unwrap();
        std::fs::write(
            config_dir.join("secretary-delegation.md"),
            "[Secretary Delegation]\nCustom {{agent.id}} {{channel.id}}",
        )
        .unwrap();
        for (posted, binding) in [(7_378_902, &plain), (7_378_904, &secretary)] {
            let built = build(posted, posted, false, binding, human);
            assert_eq!(
                built
                    .system_prompt
                    .matches("[Secretary Delegation]")
                    .count(),
                1
            );
            assert!(
                built
                    .system_prompt
                    .contains(format!("Custom {} {posted}", binding.role_id).as_str())
            );
            assert!(
                !built
                    .system_prompt
                    .contains("Disk policy must not override")
            );
            assert_eq!(
                policy_manifest(&built),
                if posted == 7_378_904 {
                    policy_manifest(&before_override)
                } else {
                    None
                }
            );
            let manifest = built.manifest.unwrap();
            let layer = manifest
                .layers
                .iter()
                .find(|layer| layer.layer_name == "secretary_delegation")
                .unwrap();
            assert_eq!(
                layer.content_visibility,
                PromptContentVisibility::UserDerived
            );
            assert!(layer.full_content.is_none());
        }
    });
}

#[test]
fn issue_4310_role_and_sak_layers_survive_memento_health_changes() {
    let root = runtime_with_prompt_templates();
    let prompt_path = root.join("role.md");
    std::fs::write(&prompt_path, "ISSUE 4310 ROLE PROMPT").expect("write role prompt");
    let mut binding = test_role_binding("issue-4310-role");
    binding.prompt_file = prompt_path.display().to_string();
    let sak = "[Shared Agent Knowledge]\nISSUE 4310 SAK";

    for settings in [
        ResolvedMemorySettings {
            backend: MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        },
        ResolvedMemorySettings {
            backend: MemoryBackendKind::File,
            memento_fallback: true,
            ..ResolvedMemorySettings::default()
        },
    ] {
        let prompt = build_system_prompt(
            "ctx",
            None,
            "/tmp",
            ChannelId::new(1),
            "tok",
            Some(&binding),
            DispatchProfile::Full,
            Some(sak),
            None,
            Some(&settings),
            true,
            true,
        );

        assert!(prompt.contains("ISSUE 4310 ROLE PROMPT"));
        assert!(prompt.contains("ISSUE 4310 SAK"));
    }
}

#[test]
fn prompt_manifest_log_records_hash_metadata_without_full_content() {
    let _runtime = runtime_with_tool_output_template();
    let built = build_prompt_with_optional_manifest_for();

    let manifest = built.manifest.expect("prompt manifest");
    let compression_layer = manifest
        .layers
        .iter()
        .find(|layer| layer.layer_name == "context_compression")
        .expect("context_compression manifest layer");
    let full_content = compression_layer.full_content.as_deref().unwrap();

    let layer_hashes = format!("{:?}", prompt_manifest_layer_hashes(&manifest));
    assert_eq!(manifest.layers.len(), 5);
    assert_eq!(manifest.layer_count, 4);
    assert_eq!(
        manifest.total_input_bytes,
        i64::try_from(built.system_prompt.len()).unwrap()
    );
    for required in [
        "base_discord",
        "tool_output_efficiency",
        "context_compression",
        "api_friction_guidance",
    ] {
        assert!(
            manifest
                .layers
                .iter()
                .any(|layer| layer.enabled && layer.layer_name == required),
            "missing enabled layer {required}"
        );
    }
    assert_eq!(manifest.turn_id, "turn-current-task-test");
    for layer in &manifest.layers {
        assert!(layer_hashes.contains(layer.layer_name.as_str()));
        assert!(layer_hashes.contains(layer.content_sha256.as_str()));
    }
    assert!(!layer_hashes.contains("full_content"));
    assert!(!layer_hashes.contains(full_content));
}

#[path = "memory_scope_tests.rs"]
mod memory_scope_tests;

fn build_shared_prompt_profile_for_test(
    binding: Option<&RoleBinding>,
    profile: DispatchProfile,
    shared_prompt_profile: SharedPromptProfile,
    shared_knowledge: Option<&str>,
    turn_id: &'static str,
) -> BuiltSystemPrompt {
    build_system_prompt_with_manifest(
        "ctx",
        None,
        "/nonexistent-shared-prompt-workspace-4560",
        ChannelId::new(1),
        ChannelId::new(1),
        "tok",
        binding,
        PromptProfiles::new(profile, shared_prompt_profile),
        shared_knowledge,
        None,
        None,
        false,
        false,
        None,
        Some(turn_id),
    )
}

const TOOL_TEMPLATE: &str = "prompts/tool-output-efficiency.md";

#[test]
fn tool_output_efficiency_reads_runtime_template() {
    use std::fs;

    let root = runtime_with_tool_output_template();
    let template = fs::read_to_string(root.path().join(TOOL_TEMPLATE)).unwrap();
    let framed =
        |body: &str| format!("<adk:tool-output-efficiency>\n{body}\n</adk:tool-output-efficiency>");
    let section = framed(template.trim_end());
    let section = section.as_str();
    let config = crate::runtime_layout::config_dir(root.path()).join("tool-output-efficiency.md");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let foreground = PromptProfiles::foreground(DispatchProfile::Full);
    let memory = ResolvedMemorySettings {
        backend: MemoryBackendKind::Memento,
        ..Default::default()
    };
    let snapshots = || {
        [
            ("Claude", foreground, true, 1),
            ("Codex", foreground, false, 1),
            ("Thread", foreground, false, 2),
        ]
        .map(|(context, profiles, claude, channel)| {
            let built = build_system_prompt_with_manifest(
                context,
                None,
                "/tmp",
                ChannelId::new(channel),
                ChannelId::new(1),
                "tok",
                None,
                profiles,
                None,
                None,
                Some(&memory),
                true,
                claude,
                None,
                Some("tool-output"),
            );
            let manifest = built.manifest.unwrap();
            assert_eq!(
                manifest.total_input_bytes,
                i64::try_from(built.system_prompt.len()).unwrap()
            );
            (built.system_prompt, manifest)
        })
    };
    let original = snapshots();
    for (prompt, manifest) in &original {
        println!(
            "{} bytes={} sha256={}",
            prompt.lines().nth(2).unwrap(),
            manifest.total_input_bytes,
            prompt_manifest_content_sha256(prompt)
        );
        assert_eq!(manifest.layers[1].layer_name, "tool_output_efficiency");
        assert_eq!(manifest.layers[1].full_content.as_deref(), Some(section));
        assert!(prompt.contains(&format!(
            "\n\n{section}\n\n<adk:compression>\n[Context Compression]"
        )));
    }

    let updated = "[Tool Output Efficiency]\n출력 범위를 먼저 정한다.";
    fs::write(&config, updated).unwrap();
    let updated = framed(updated);
    for ((prompt, manifest), (before, _)) in snapshots().iter().zip(&original) {
        assert_eq!(prompt, &before.replace(section, &updated));
        assert_eq!(
            manifest.layers[1].content_sha256,
            prompt_manifest_content_sha256(&updated)
        );
    }

    fs::write(&config, "{{channel_id}}").unwrap();
    let log = root.path().join("warnings.log");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Mutex::new(fs::File::create(&log).unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let omitted = tracing::subscriber::with_default(subscriber, snapshots);
    for ((prompt, manifest), (before, _)) in omitted.iter().zip(&original) {
        assert_eq!(prompt, &before.replace(&format!("\n\n{section}"), ""));
        assert!(
            !manifest
                .layers
                .iter()
                .any(|layer| layer.layer_name == "tool_output_efficiency")
        );
    }
    let warnings = fs::read_to_string(log).unwrap();
    assert!(
        warnings
            .lines()
            .any(|line| line.contains("WARN") && line.contains("tool-output-efficiency.md"))
    );
    fs::remove_file(config).unwrap();
    assert_eq!(snapshots(), original);
}

#[test]
fn installed_runtime_guide_fits_after_binding() {
    crate::config::snapshot_reader_support::isolated(|| {
        const TEMPLATE: &str = "prompts/agentdesk-runtime-guide.md";
        const HEADER: &str = "[AgentDesk Runtime Guide]\n";
        let installed = crate::config::runtime_root().unwrap().join(TEMPLATE);
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        let shipped = std::path::Path::new(crate::runtime_layout::REPO_ROOT).join(TEMPLATE);
        std::fs::copy(shipped, &installed).unwrap();
        let bot = "a".repeat(32);
        let token = "guide-fixture-value";
        let mut config = crate::config::Config::default();
        config.discord.bots.insert(
            bot.clone(),
            crate::config::BotConfig {
                token: Some(token.to_owned()),
                ..Default::default()
            },
        );
        let id = u64::MAX;
        let id_text = id.to_string();
        let key = crate::utils::discord::discord_token_hash(token);
        let template = std::fs::read_to_string(installed).unwrap();
        for mapped in [false, true] {
            config.agents = if mapped {
                serde_yaml::from_str(&format!(
                    "[{{id: guide-cards, name: Guide Cards, provider: claude, channels: {{claude: '{id}'}}}}]"
                )).unwrap()
            } else {
                Vec::new()
            };
            crate::config_live_reload::install(config.clone());
            let binding = mapped.then(|| test_role_binding("guide-cards"));
            let limited = format!(
                "{HEADER}{}",
                template
                    .trim_end()
                    .replace(
                        "{{#if agent.id}}{{agent.id}}{{else}}ID{{/if}}",
                        if mapped { "guide-cards" } else { "ID" },
                    )
                    .replace("{{bot.name}}", &bot)
                    .replace("{{bot.command}}", "command")
                    .replace("{{bot.notify}}", "notify")
                    .replace("{{channel_id}}", &id_text)
                    .replace("{{sendfile_key}}", &key)
                    .replace(
                        "{{private_images}}",
                        &crate::runtime_layout::private_images_dir(
                            &crate::config::runtime_root().unwrap()
                        )
                        .to_string_lossy()
                    )
            );
            assert!(limited.chars().count() <= 2_000);
            let automation = limited
                .lines()
                .find(|line| line.contains("requester=me"))
                .unwrap();
            assert!(automation.contains("Discord 글로 연 턴에서만"));
            assert!(automation.contains("agentdesk guide automation"));
            let expected = format!("<adk:runtime-guide>\n{limited}\n</adk:runtime-guide>");
            assert!(!expected.contains("agentdesk guide cards"));
            for required in [
                bot.as_str(),
                "command",
                "notify",
                &id_text,
                &key,
                "agentdesk guide <topic>",
            ] {
                assert!(expected.contains(required));
            }
            for dispatch in [
                DispatchProfile::Full,
                DispatchProfile::ReviewLite,
                DispatchProfile::Lite,
            ] {
                let built = build_system_prompt_with_manifest(
                    "ctx",
                    None,
                    "/tmp",
                    ChannelId::new(id),
                    ChannelId::new(id),
                    token,
                    binding.as_ref(),
                    PromptProfiles::foreground(dispatch),
                    None,
                    None,
                    None,
                    false,
                    false,
                    None,
                    Some("guide"),
                );
                assert!(built.system_prompt.contains(&expected));
                assert!(!built.system_prompt.contains(token));
                let manifest = built.manifest.unwrap();
                let layer = manifest
                    .layers
                    .iter()
                    .find(|l| l.layer_name == "agentdesk_runtime_guide")
                    .unwrap();
                assert!(!layer.is_truncated);
                assert!(layer.full_content.is_none());
                assert!(!layer.redacted_preview.as_deref().unwrap().contains(&key));
            }
        }
    });
}

#[test]
fn discord_speakers_and_partial_channel_reads_keep_the_session_prompt() {
    use crate::domain::ids::UserId;
    let _root = runtime_with_tool_output_template();
    let thread = ChannelId::new(860_312_292);
    session_runtime::remember_thread_parent_for_tests(thread, ChannelId::new(860_312_291));
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        for channel in [thread, ChannelId::new(860_312_293)] {
            let build = |speaker, category| {
                build_system_prompt_with_manifest(
                    ChannelContext::new(Some("work"), category, &provider, false),
                    Some(UserId::new(speaker)),
                    "/launch",
                    channel,
                    channel,
                    "fixture",
                    None,
                    PromptProfiles::foreground(DispatchProfile::Full),
                    None,
                    None,
                    None,
                    false,
                    provider == ProviderKind::Claude,
                    None,
                    None,
                )
                .system_prompt
            };
            let start = build(10, Some("group"));
            assert!(start.contains("channel #work"));
            assert_eq!(start, build(20, Some("group")));
            assert_eq!(start, build(30, None));
        }
    }
}

#[tokio::test]
async fn compact_replaces_only_changed_discord_guide_once_pg() {
    use crate::db::prompt_manifests::save_prompt_manifest;
    use crate::db::provider_session_prompts::{SessionPrompt, fetch, save};
    use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind};
    use chrono::Utc;
    let root = runtime_with_tool_output_template();
    let prompts = root.path().join("prompts");
    let base = prompts.join("base-discord.md");
    let template = "cards {{channel_id}} parent {{channel.parent_id}}\nCurrent working directory: {{current_path}}";
    std::fs::write(&base, template.replace("cards", "old")).unwrap();
    let runtime = prompts.join("agentdesk-runtime-guide.md");
    std::fs::write(&runtime, "tools {{channel_id}}").unwrap();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "compact_guide",
        "compact guide",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let id = 860_312_290;
    let channel = ChannelId::new(id);
    session_runtime::remember_thread_parent_for_tests(channel, ChannelId::new(id - 1));
    let boot = async || {
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        shared.http.cached_bot_token.set("fixture".into()).unwrap();
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        registry.register("claude".into(), shared.clone()).await;
        (shared, session_guide(Some(registry)))
    };
    let (_started, refresh) = boot().await;
    let mut event = HookEvent {
        provider: "claude".into(),
        kind: HookEventKind::SessionStart,
        payload: serde_json::json!({"source":"compact","session_id":"native","cwd":"/launch"}),
        ..Default::default()
    };
    let submit = HookEvent {
        kind: HookEventKind::UserPromptSubmit,
        payload: serde_json::json!({"session_id":"native"}),
        ..event.clone()
    };
    let deadline = Utc::now() + chrono::Duration::minutes(1);
    let run = || refresh(id, &event, deadline);
    assert!(run().await.is_none());
    let tail = "\n\n<adk:rules>shared</adk:rules>\n\nrole\n\n[ANCHOR MEMORY]\n- private";
    let context = "Current working directory: /launch";
    let launch = build_system_prompt_with_manifest(
        ChannelContext::new(None, None, &ProviderKind::Claude, false),
        None,
        "/launch",
        channel,
        channel,
        "fixture",
        None,
        PromptProfiles::foreground(DispatchProfile::Full),
        None,
        None,
        None,
        false,
        true,
        None,
        Some("start"),
    );
    save_prompt_manifest(Some(&pool), launch.manifest.as_ref().unwrap())
        .await
        .unwrap();
    let row = SessionPrompt {
        provider: "claude".into(),
        channel_id: id.to_string(),
        provider_session_id: "native".into(),
        source_turn_id: "start".into(),
        started_at: Utc::now(),
        system_prompt: format!("{}{tail}", launch.system_prompt),
        anchor_count: 1,
        anchors: None,
    };
    save(&pool, &row).await.unwrap();
    assert!(run().await.is_none());
    std::fs::write(&base, template).unwrap();
    assert!(
        refresh(id, &event, Utc::now() - chrono::Duration::seconds(1))
            .await
            .is_none()
    );
    let guide = format!(
        "<adk:base>\ncards 860312290 parent 860312289\n{context}\n</adk:base>\n\n<adk:runtime-guide>\n[AgentDesk Runtime Guide]\ntools 860312290\n</adk:runtime-guide>"
    );
    let expected = format!("아래가 지금의 안내이고 시작할 때 받은 같은 안내를 대신한다.\n{guide}");
    assert_eq!(run().await.as_ref(), Some(&expected));
    let saved = fetch(&pool, "claude", &row.channel_id, "native")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.system_prompt,
        row.system_prompt.replacen("old", "cards", 1)
    );
    assert!(refresh(id, &submit, deadline).await.is_none());
    assert_eq!(run().await.as_ref(), Some(&expected), "second compact");
    let (_restarted, refresh) = boot().await;
    let input = || refresh(id, &submit, deadline);
    let (first, concurrent) = tokio::join!(input(), input());
    assert_eq!(first.xor(concurrent).as_ref(), Some(&expected));
    assert!(input().await.is_none());
    event.payload["cwd"] = "/another".into();
    let run = || refresh(id, &event, deadline);
    assert_eq!(run().await.as_ref(), Some(&expected));
    std::fs::write(&base, template.replace("cards", "old")).unwrap();
    assert!(run().await.is_none());
    std::fs::write(runtime, "updated {{channel_id}}").unwrap();
    assert_eq!(
        run().await,
        Some(expected.replace("cards", "old").replace("tools", "updated"))
    );
    pool.close().await;
    assert!(run().await.is_none());
    db.drop().await;
}

fn peer_directory_prompt() -> String {
    build_system_prompt(
        "ctx",
        None,
        "/tmp",
        ChannelId::new(1),
        "tok",
        Some(&test_role_binding("family-counsel")),
        DispatchProfile::Full,
        None,
        None,
        None,
        false,
        false,
    )
}

#[test]
fn peer_directory_shared_keywords_are_not_voice_aliases_or_meeting_keywords() {
    let root = runtime_with_prompt_templates();
    let path = crate::runtime_layout::config_file_path(&root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "server: {}\ndatabase: {enabled: false}\nvoice: {enabled: true}\nagents:\n  - {id: ch-tad, name: TechnicalArt, name_ko: 테크아트, keywords: [기술미술], peer_keywords: [아트]}\n  - {id: ch-ad, name: ArtDirector, name_ko: 아트디렉터, keywords: [미술감독], peer_keywords: [아트]}\n  - {id: voice-only, name: VoiceOnly, name_ko: 목소리, keywords: [음성전용]}\nmeeting:\n  channel_name: fixture\n  summary_agent: ch-tad\n  available_agents:\n    - ch-tad\n    - {role_id: ch-ad}\n    - voice-only\n",
    )
    .unwrap();
    crate::config::load_from_path(&path).expect("valid shared keyword fixture");
    let loaded = crate::services::discord_config_audit::load_runtime_config(&root)
        .expect("config audit accepts shared directory keywords");
    let audit = crate::services::discord_config_audit::audit_and_reconcile_config_only(
        &root,
        loaded.config,
        loaded.path,
        loaded.existed,
        true,
    );
    assert_eq!(audit.report.status, "ok");
    assert_eq!(audit.report.warnings_count, 0);

    let prompt = peer_directory_prompt();
    let directory = prompt.split("[Peer Agent Directory]").nth(1).unwrap();
    for id in ["ch-tad", "ch-ad"] {
        let line = directory
            .lines()
            .find(|line| line.starts_with(&format!("- {id} ")))
            .unwrap();
        assert!(
            line.contains("best for: 아트"),
            "missing shared keyword: {line}"
        );
    }
    assert!(directory.contains("(목소리)"));
    assert!(!directory.contains("음성전용"));
}

#[test]
fn peer_directory_excludes_meeting_only_and_hidden_agents() {
    let root = runtime_with_prompt_templates();
    let path = crate::runtime_layout::config_file_path(&root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut yaml = "server: {}\ndatabase: {enabled: false}\nagents:\n  - {id: family-counsel, name: Counsel}\n  - {id: chef-goat, name: Chef, name_ko: 셰프, peer_keywords: [요리]}\n  - {id: english-only, name: English}\n  - {id: blank-ko, name: Fallback, name_ko: ' '}\n".to_string();
    for id in [
        "adk-claude-e2e",
        "adk-codex-e2e",
        "adk-gemini-e2e",
        "adk-qwen-e2e",
        "adk-opencode-e2e",
        "adk-kilo-e2e",
        "adk-hermes-e2e",
        "adk-claude-tui-e2e",
    ] {
        yaml.push_str(&format!(
            "  - {{id: {id}, name: Hidden, peer_directory: false}}\n"
        ));
    }
    yaml.push_str("meeting:\n  channel_name: fixture\n  available_agents:\n    - {role_id: meeting-only, display_name: Ghost, keywords: [ghost]}\n");
    std::fs::write(&path, yaml).unwrap();
    let config = crate::config::load_from_path(&path).expect("valid visibility fixture");
    crate::config::save_to_path(&path, &config).unwrap();
    let reloaded = crate::config::load_from_path(&path).unwrap();
    assert_eq!(reloaded.agents[1].peer_keywords, ["요리"]);
    let saved: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(saved["agents"][2].get("peer_keywords").is_none());
    let prompt = peer_directory_prompt();
    assert!(
        !prompt.contains("meeting-only"),
        "meeting-only agent leaked: {prompt}"
    );
    assert!(
        !prompt.contains("Hidden"),
        "hidden e2e agent leaked: {prompt}"
    );
    assert!(prompt.contains("(셰프)"));
    assert!(prompt.contains("(English)"));
    assert!(prompt.contains("(Fallback)"));
}

#[test]
fn oversized_prompt_sources_mark_warn_and_flag_the_manifest() {
    use std::fs::{self, File};
    use std::sync::Mutex;

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    install_prompt_templates(root.path());
    let paths = [
        ("role_prompt", root.path().join("role.md"), 12_000),
        (
            "shared_agent_rules",
            crate::runtime_layout::shared_prompt_path(root.path()),
            12_000,
        ),
        (
            "agentdesk_runtime_guide",
            root.path()
                .join("prompts")
                .join("agentdesk-runtime-guide.md"),
            2_000 - "[AgentDesk Runtime Guide]\n".len(),
        ),
    ];
    for (name, path, cap) in &paths {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            format!(
                "{name}\n<!-- profile: all -->\n{}\n<!-- /profile -->\n",
                "가".repeat(*cap)
            ),
        )
        .unwrap();
    }

    let binding = RoleBinding {
        prompt_file: paths[0].1.display().to_string(),
        ..test_role_binding("oversized-role")
    };
    let log = root.path().join("warnings.log");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(Mutex::new(File::create(&log).unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let built = tracing::subscriber::with_default(subscriber, || {
        build_shared_prompt_profile_for_test(
            Some(&binding),
            DispatchProfile::ReviewLite,
            SharedPromptProfile::ReviewLite,
            None,
            "oversized-prompts",
        )
    });
    const MARKER: &str = "\n[... truncated]";
    assert_eq!(built.system_prompt.matches(MARKER).count(), paths.len());
    let manifest = built.manifest.unwrap();
    let warnings = fs::read_to_string(log).unwrap();
    for (name, path, cap) in paths {
        let layer = manifest
            .layers
            .iter()
            .find(|layer| layer.layer_name == name)
            .unwrap();
        assert!(layer.is_truncated, "{name}");
        if name == "agentdesk_runtime_guide" {
            assert!(layer.chars <= 2_000);
        }
        let path = path.to_str().unwrap();
        assert!(
            warnings.lines().any(|line| line.contains("WARN")
                && line.contains(path)
                && line.contains(&format!("max_chars={cap}"))),
            "missing truncation warning for {name}: {warnings}",
        );
        if name == "role_prompt" {
            let text = layer.full_content.as_deref().unwrap();
            assert_eq!(text.chars().count(), cap);
            assert!(text.ends_with(MARKER));
        }
    }
}

fn with_question_channels(check: impl FnOnce()) {
    use crate::config::session_hosts::force_config_for_test;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    crate::config::snapshot_reader_support::isolated(|| {
        runtime_with_prompt_templates();
        let sockets = std::env::temp_dir();
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "server": {}, "cluster": {"instance_id": "here"},
            "providers": {"claude": {"runtime": "tui"}, "codex": {"runtime": "tui"}},
            "agents": [{"id": "relay", "name": "Relay", "provider": "claude", "channels": {
                "claude": {"id": "41", "runtime": "tui"}, "codex": {"id": "43"}}}],
            "session_hosts": {
                "herdr_core": {"channels": {"41": "hc"}, "endpoints": {
                    "hc": {"execution_node": "here", "socket_path": sockets.join("hc.sock")}}},
                "rex": {"endpoints": {
                    "rex": {"execution_node": "here", "socket_path": sockets.join("rex.sock")}}}}
        }))
        .unwrap();
        let _hosts = force_config_for_test(&config);
        let _hosting = crate::services::provider_hosting::ForcedHosting::install(&config);
        crate::config_live_reload::install(config);
        let _thread = force_relation_for_test(42, Relation::Child { parent: 41 });
        check();
    });
}

#[test]
fn question_tool_is_allowed_only_where_its_window_becomes_buttons() {
    use crate::domain::provider::ProviderKind::{self, Antigravity, Claude, Codex};
    use crate::services::session_host::{HostKind, thread_host};

    with_question_channels(|| {
        let asks = |provider: &ProviderKind, channel, direct| {
            let prompt = build_system_prompt_with_manifest(
                ChannelContext::new(None, None, provider, direct),
                None,
                "/tmp",
                ChannelId::new(channel),
                ChannelId::new(41),
                "",
                None,
                PromptProfiles::foreground(DispatchProfile::Full),
                None,
                None,
                None,
                false,
                false,
                None,
                None,
            )
            .system_prompt;
            assert!(prompt.contains("ExitPlanMode. If another instruction"));
            !prompt.contains("Do NOT call AskUserQuestion")
        };
        let forms = cfg!(unix);
        for channel in [41, 42] {
            assert!(asks(&Claude, channel, false), "{channel}");
            assert_eq!(asks(&Codex, channel, false), forms, "{channel}");
            assert!(!asks(&Antigravity, channel, false));
        }
        assert!(!asks(&Claude, 41, true) && !asks(&Codex, 43, false));
        assert_eq!(asks(&Claude, 43, false), forms);
        thread_host::note_live(42, Some((HostKind::Rex, thread_host::Mode::Tui)));
        assert!(asks(&Claude, 42, false));
        assert!(!asks(&Codex, 42, false));
        thread_host::note_live(42, Some((HostKind::Rex, thread_host::Mode::Stream)));
        for provider in [&Claude, &Codex] {
            let prompt = ChannelContext::new(None, None, provider, false)
                .render(ChannelId::new(42), None, "/tmp", "full", false)
                .unwrap()
                .text;
            let single = !forms && provider == &Claude;
            assert_eq!(
                prompt.contains("facts only, related questions in one call"),
                forms
            );
            assert_eq!(
                prompt.contains("facts only, one single-choice question per call"),
                single
            );
            assert_eq!(
                prompt.contains("Do NOT call AskUserQuestion"),
                !forms && !single
            );
            assert_eq!(asks(provider, 42, false), forms || single);
        }
        assert!(!asks(&Antigravity, 42, false) && !asks(&Codex, 42, true));
        thread_host::note_live(42, None);
    });
}

#[test]
fn forum_decisions_leave_only_an_acknowledgement_in_chat() {
    use crate::domain::provider::ProviderKind::{Claude, Codex};

    with_question_channels(|| {
        let facts = "facts only, one single-choice question per call";
        for (provider, channel, fact_rule) in [
            (Claude, 41, facts),
            (Claude, 42, facts),
            (Codex, 43, "Do NOT call AskUserQuestion"),
        ] {
            let prompt = ChannelContext::new(None, None, &provider, false)
                .render(ChannelId::new(channel), None, "/tmp", "full", false)
                .unwrap()
                .text;
            assert!(prompt.contains("바로 실행할 동작 → Button"));
            assert!(prompt.contains(
                "방향·범위·승인을 묻는 결정은 `agentdesk decision ask`로 포럼에만 올린다. 기억 정리·가족·메일·건강·계정처럼 공개하기 어려운 내용은 `dm_only`로만 보낸다"
            ));
            assert!(prompt.contains("`agentdesk decision ask`로 한 번만 묻는다"));
            assert!(prompt.contains("게시 성공을 확인한 뒤 결과의 `chat_reply`만 채팅에 쓴다"));
            assert!(prompt.contains(fact_rule));
        }
    });
}
