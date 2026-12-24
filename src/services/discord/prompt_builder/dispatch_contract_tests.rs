use super::manifest::{prompt_manifest_content_sha256, recovery_context_manifest_layer};
use super::runtime_guide::template_fixtures::{
    SECRETARY_ACK, SECRETARY_POLICY, install_prompt_templates, runtime_with_prompt_templates,
    runtime_with_tool_output_template,
};
use super::*;
use crate::db::prompt_manifests::PromptContentVisibility;
use crate::domain::memory::MemoryBackendKind;
use crate::services::discord::settings::RoleBinding;
use crate::services::observability::recovery_audit::{
    RecoveryAuditRecord, recovery_context_sha256,
};

fn build_prompt_with_optional_manifest_for() -> BuiltSystemPrompt {
    build_system_prompt_with_manifest(
        "ctx",
        &[],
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
        None,
        Some("turn-current-task-test"),
    )
}

fn test_role_binding(role_id: &str) -> RoleBinding {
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
    assert!(prompt.contains("one standalone `API_FRICTION: {...}` final-response line"));
    assert!(prompt.contains("provider-managed automatic compaction uses its own contract"));
    assert!(!prompt.contains("docs/memory-scope.md"));
    assert!(
        prompt.len() < 3_053,
        "fixed Full prompt must shrink from the measured 3,053-byte baseline, got {}",
        prompt.len()
    );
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
                &[],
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
                let provider = crate::services::provider::ProviderKind::Claude;
                let identity = identity_from_parts(
                    "build-specialist",
                    "Build Specialist",
                    provider,
                    None,
                    None,
                );
                let before = format!(
                    "[Secretary Delegation]\n\
                     Answer questions, opinions, and design discussions directly in any agent's area, and delegate only when execution is needed, such as code changes, issue registration, or incident repair. For work that needs another specialist, choose the best fit using the agents' roles and keywords, even when the user leaves the recipient unspecified. Delegate without asking the user to select or approve the recipient. If no agent with a handoff mailbox clearly fits, delegate to yourself: put your own agent ID in the path, and the server runs the work in a new thread under your identity while you stay free here.\n\
                     To delegate, call `POST /api/agents/{{id}}/handoff` with the selected agent ID in the path. Send JSON such as `{{\"from_agent_id\": \"<your agent ID>\", \"prompt\": \"<task and necessary context>\", \"channel_kind\": \"cc\", \"delegation\": true, \"requester_channel_id\": \"7378902\"}}`.\n\
                     Use the target's configured handoff mailbox (`cc` for Claude or `cdx` for Codex). Include the requested result and relevant constraints in `prompt`. The server handles delegation cards. Report a failed handoff to the user.\n\
                     The server always posts one result card. Choose who reports the details with `report_by`: `server_card` (default, the card carries them), `secretary` (you are woken once to report them), or `worker_direct` (the worker reports them). Do not repeat details that another reporter owns.\n\
                     Set `next_check_at` (RFC 3339) when a late result matters; you are woken once if the work has not ended by then. To hand the same work to another worker, stop the earlier delegation first and pass its origin as `supersedes_origin_id`; if the server cannot confirm the stop, do not start a replacement and tell the user.\n\
                     When a person must act, first try the connected tools and stored credentials. Only if that fails, ask for exactly one action and list the methods already tried. Never reveal secret values, and keep payment and sending approvals with the user.\n\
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
                        crate::services::provider::ProviderKind::Claude,
                        None,
                        None,
                    ),
                );
                let before = format!(
                    "[Peer Agent Directory]\n\
                     Other specialist agents work in this AgentDesk. For requests mostly outside your scope:\n\
                     1. Name 1-2 peer agents that fit better and why.\n\
                     2. Ask \"해당 에이전트에게 전달할까요?\" and wait for approval.\n\
                     3. On approval, call `agentdesk send-to-agent --from <self> --to <peer> --message \"...\" --expect-reply <true|false> [--channel-kind cc|cdx]` to forward context via the announce bot so the peer intake_gate can trigger. Use `true` when a reply is needed, otherwise `false`.\n\
                     If the user wants your perspective anyway, answer within your scope and note the handoff option.\n\n\
                     Available peer agents:\n\
                     - {label} (Build Specialist) — best for: build-failures"
                );
                let after = before.replace("the announce bot", "the command bot");
                assert_ne!(after, before);
                assert_eq!(
                    layer.full_content.as_deref(),
                    Some(format!("<adk:peers>\n{after}\n</adk:peers>").as_str())
                );
            }
        }
        let worker = PromptProfiles {
            delegation_worker: Some(true),
            ..PromptProfiles::headless(DispatchProfile::Full)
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
    use crate::services::discord::response_sanitizer::sanitize_hidden_context;
    use crate::services::provider::ProviderKind;

    isolated(|| {
        let fixture = Fixture::new();
        let templates = fixture.root().join("prompts");
        std::fs::create_dir_all(&templates).unwrap();
        for (file, body) in [
            (
                "base-discord.md",
                "base: {{channel_id}} {{#if dm}}dm{{else}}{{#if thread}}thread{{else}}channel{{/if}}{{/if}}",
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
            super::super::settings::resolve_role_binding(ChannelId::new(7_378_904), None).unwrap();
        assert_eq!(missing.role_id, "secretary");
        assert!(!std::path::Path::new(&missing.prompt_file).is_file());
        let mut secretary = test_role_binding("secretary");
        let role = fixture.root().join("secretary-role.md");
        std::fs::write(&role, "Secretary role.").unwrap();
        secretary.prompt_file = role.display().to_string();

        let full = DispatchProfile::Full;
        let human = PromptProfiles::foreground(full).with_human_origin(true);
        let unknown = PromptProfiles::foreground(full);
        let headless = PromptProfiles::headless(full).with_human_origin(true);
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
            poise::serenity_prelude::MessageId::new(
                crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 1,
            ),
            true,
        );
        let inspection = PromptProfiles::inspection(full).with_human_origin(true);
        let lite = PromptProfiles::foreground(DispatchProfile::Lite).with_human_origin(true);
        let build = |posted, parent, direct, thread, binding: &RoleBinding, profiles| {
            build_system_prompt_with_manifest(
                ChannelContext::new(None, None, &ProviderKind::Claude, direct, thread),
                &[],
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
            let built = build(7_378_903, 7_378_903, false, false, &plain, profile);
            assert_eq!(built.system_prompt.as_bytes(), PLAIN_BEFORE.as_bytes());
        }
        assert_eq!(
            prompt_manifest_content_sha256(PLAIN_BEFORE),
            "2afb08209763d4349b6563022d98bd7aa0d7bcab2e345000ea084994193dc2db"
        );
        let pre_reload = build(7_378_904, 7_378_904, false, false, &secretary, human);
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
            let built = build(7_378_903, 7_378_903, false, false, &plain, profile);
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

        let channel = |id| (id, id, false, false);
        let thread = |id, parent| (id, parent, false, true);
        let direct = |id| (id, id, true, false);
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
            (
                "headless or routine",
                main,
                secretary_role,
                headless,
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
            let (posted, parent, direct, thread) = location;
            let (binding, role_text) = binding;
            let [policy, ack, delegation, peers] = expected;
            let built = build(posted, parent, direct, thread, binding, profiles);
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
                    assert_eq!(
                        sanitize_hidden_context(&format!("{framed}\n\nPublic answer.")),
                        "Public answer.",
                        "{name}"
                    );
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
        let before_override = build(7_378_904, 7_378_904, false, false, &secretary, human);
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
            let built = build(posted, posted, false, false, binding, human);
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
    let temp = runtime_with_prompt_templates();
    let prompt_path = temp.path().join("role.md");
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
            &[],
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
fn issue_4313_agentdesk_prompt_has_single_policy_owner() {
    let _runtime = runtime_with_tool_output_template();
    let binding = test_role_binding("project-agentdesk");
    let prompt = build_system_prompt(
        "ctx",
        &[],
        crate::runtime_layout::REPO_ROOT,
        ChannelId::new(1),
        "tok",
        Some(&binding),
        DispatchProfile::Full,
        None,
        None,
        Some(&ResolvedMemorySettings {
            backend: MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        }),
        true,
        true,
    );

    for (needle, owner) in [
        ("inspect `GET /api/docs`", "ADK API Usage"),
        ("targeted `rg`", "Tool Output Efficiency"),
        ("docs/memory-scope.md", "Proactive Memory Guidance"),
    ] {
        assert_eq!(
            prompt.matches(needle).count(),
            1,
            "{needle} must be owned once by {owner}: {prompt}"
        );
    }
    assert!(prompt.contains("docs/source-of-truth.md"));
}

#[test]
fn prompt_manifest_log_records_hash_metadata_without_full_content() {
    // The `info!("recorded prompt manifest", ...)` call logs the manifest's
    // `turn_id`/`channel_id`/`layer_count` plus the `?layer_hashes` field whose
    // value is the Debug render of `prompt_manifest_layer_hashes(...)`. Asserting
    // on that pure value (instead of capturing subscriber output) is
    // deterministic — a global tracing callsite-interest race in the 3k-test
    // binary otherwise leaves a captured buffer empty under parallel execution.
    let _runtime = runtime_with_tool_output_template();
    let built = build_prompt_with_optional_manifest_for();

    let manifest = built.manifest.expect("prompt manifest");
    let compression_layer = manifest
        .layers
        .iter()
        .find(|layer| layer.layer_name == "context_compression")
        .expect("context_compression manifest layer");
    let full_content = compression_layer.full_content.as_deref().unwrap();

    // Exactly the metadata logged at info level — no full_content field exists.
    let layer_hashes = format!("{:?}", prompt_manifest_layer_hashes(&manifest));
    assert_eq!(manifest.layers.len(), 6);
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
    // The logged hash list must never carry the body or any sensitive fragment.
    assert!(!layer_hashes.contains("full_content"));
    assert!(!layer_hashes.contains(full_content));
}

#[test]
fn full_prompt_manifest_records_shared_knowledge_and_longterm_catalog() {
    let _runtime = runtime_with_prompt_templates();
    let binding = test_role_binding("manifest-inventory-agent");
    let built = build_system_prompt_with_manifest(
        "ctx",
        &[],
        "/tmp",
        ChannelId::new(1),
        ChannelId::new(1),
        "tok",
        Some(&binding),
        PromptProfiles::foreground(DispatchProfile::Full),
        Some("[Shared Agent Knowledge]\nimportant invariant"),
        Some("- memory.md: durable fact"),
        None,
        false,
        false,
        None,
        None,
        Some("turn-layer-inventory"),
    );

    for line in crate::services::discord::response_sanitizer::PRELUDE_HEADER_LINES
        .iter()
        .skip(1)
    {
        assert!(
            built.system_prompt.lines().any(|l| l.trim() == *line),
            "sanitizer prelude line drifted from the prompt: {line}"
        );
    }
    let manifest = built.manifest.expect("prompt manifest");
    for (name, expected_fragment) in [
        (
            "base_discord",
            "This session is also connected to a Discord channel;",
        ),
        (
            "base_discord",
            "Input source: Every model turn AgentDesk delivers",
        ),
        ("shared_knowledge", "important invariant"),
        ("longterm_catalog", "durable fact"),
    ] {
        let layer = manifest
            .layers
            .iter()
            .find(|layer| layer.layer_name == name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert!(layer.enabled, "{name} should describe injected content");
        let recorded = layer
            .full_content
            .as_deref()
            .or(layer.redacted_preview.as_deref())
            .expect("recorded content");
        assert!(recorded.contains(expected_fragment));
    }
    assert_eq!(
        manifest.layer_count as usize,
        manifest.layers.iter().filter(|layer| layer.enabled).count()
    );
}

#[test]
fn recovery_context_layer_records_audit_sha_and_redacted_preview_only() {
    let raw_context = "Alice: email alice@example.com token=secret-value\nAgent: recovered";
    let audit_record = RecoveryAuditRecord {
        id: 7,
        created_at: chrono::Utc::now(),
        channel_id: "42".to_string(),
        session_key: Some("agentdesk-session".to_string()),
        source: "discord_recent".to_string(),
        message_count: 2,
        max_chars_per_message: 300,
        authors: vec!["Alice".to_string(), "Agent".to_string()],
        redacted_preview: "Alice: email ***@*** token=***\nAgent: recovered".to_string(),
        content_sha256: recovery_context_sha256(raw_context),
        consumed_by_turn_id: Some("discord:42:99".to_string()),
    };

    let layer = recovery_context_manifest_layer(Some(&RecoveryContextManifestInput {
        raw_context,
        audit_record: Some(&audit_record),
    }))
    .expect("recovery layer");

    assert_eq!(layer.layer_name, "recovery_context");
    assert!(layer.enabled);
    assert_eq!(layer.source.as_deref(), Some("Discord recent N messages"));
    assert_eq!(
        layer.reason.as_deref(),
        Some("provider-native resume failed")
    );
    assert_eq!(
        layer.content_visibility,
        PromptContentVisibility::UserDerived
    );
    assert_eq!(layer.content_sha256, audit_record.content_sha256);
    assert_eq!(
        layer.redacted_preview.as_deref(),
        Some(audit_record.redacted_preview.as_str())
    );
    assert!(layer.full_content.is_none());
    assert!(
        !layer
            .redacted_preview
            .as_deref()
            .unwrap()
            .contains("secret-value")
    );
    assert!(
        !layer
            .redacted_preview
            .as_deref()
            .unwrap()
            .contains("alice@example.com")
    );
}

#[test]
fn recovery_context_layer_rejects_audit_sha_mismatch() {
    let audit_record = RecoveryAuditRecord {
        id: 7,
        created_at: chrono::Utc::now(),
        channel_id: "42".to_string(),
        session_key: None,
        source: "discord_recent".to_string(),
        message_count: 1,
        max_chars_per_message: 300,
        authors: vec!["Alice".to_string()],
        redacted_preview: "Alice: hello".to_string(),
        content_sha256: "wrong-sha".to_string(),
        consumed_by_turn_id: Some("discord:42:99".to_string()),
    };

    let error = recovery_context_manifest_layer(Some(&RecoveryContextManifestInput {
        raw_context: "Alice: hello",
        audit_record: Some(&audit_record),
    }))
    .expect_err("mismatched audit sha should fail");

    assert!(error.contains("sha256 mismatch"));
}

#[path = "memory_scope_tests.rs"]
mod memory_scope_tests;

fn build_codex_memento_prompt_for_issue_4309() -> BuiltSystemPrompt {
    let _runtime = runtime_with_prompt_templates();
    let settings = ResolvedMemorySettings {
        backend: MemoryBackendKind::Memento,
        ..ResolvedMemorySettings::default()
    };
    build_system_prompt_with_manifest(
        "ctx",
        &[],
        "/tmp/agentdesk",
        ChannelId::new(1),
        ChannelId::new(1),
        "tok",
        None,
        PromptProfiles::foreground(DispatchProfile::Full),
        None,
        None,
        Some(&settings),
        true,
        false,
        None,
        None,
        Some("turn-codex-memento-contract-4309"),
    )
}

#[test]
fn review_lite_prompt_keeps_review_contract_while_trimming_full_sections() {
    use super::super::settings::RoleBinding;

    // Keep this Full-only section-size contract independent from the ambient
    // file-backed shared prompt; profile routing has its own fixture matrix.
    let _runtime = runtime_with_prompt_templates();
    let binding = RoleBinding {
        role_id: "project-agentdesk".to_string(),
        prompt_file: "/nonexistent".to_string(),
        provider: None,
        model: None,
        reasoning_effort: None,
        peer_agents_enabled: true,
        memory: Default::default(),
    };
    let shared_knowledge = Some("[Shared Agent Knowledge]\n".repeat(80));
    let longterm_catalog = Some("- memory.md: detailed operational memory\n".repeat(80));

    let full_prompt = build_system_prompt(
        "ctx",
        &[],
        "/tmp",
        ChannelId::new(1),
        "tok",
        Some(&binding),
        DispatchProfile::Full,
        shared_knowledge.as_deref(),
        longterm_catalog.as_deref(),
        Some(&ResolvedMemorySettings {
            backend: MemoryBackendKind::File,
            ..ResolvedMemorySettings::default()
        }),
        false,
        false,
    );
    let review_prompt = build_system_prompt(
        "ctx",
        &[],
        "/tmp",
        ChannelId::new(1),
        "tok",
        Some(&binding),
        DispatchProfile::ReviewLite,
        shared_knowledge.as_deref(),
        longterm_catalog.as_deref(),
        Some(&ResolvedMemorySettings {
            backend: MemoryBackendKind::File,
            ..ResolvedMemorySettings::default()
        }),
        false,
        false,
    );

    assert!(review_prompt.contains("[Review Rules]"));
    assert!(!review_prompt.contains("[Shared Agent Knowledge]"));
    assert!(!review_prompt.contains("[Long-term Memory]"));
    assert!(!review_prompt.contains("[Proactive Memory Guidance]"));

    let review_words = review_prompt.split_whitespace().count();
    let full_words = full_prompt.split_whitespace().count();
    if std::env::var_os("AGENTDESK_PRINT_REVIEW_LITE_BASELINE").is_some() {
        eprintln!(
            "review_lite_prompt_baseline review_chars={} review_words={} full_chars={} full_words={}",
            review_prompt.len(),
            review_words,
            full_prompt.len(),
            full_words
        );
    }
    assert!(review_words * 2 < full_words);
}

#[test]
fn fresh_codex_turn_receives_provider_portable_memento_contract() {
    let built = build_codex_memento_prompt_for_issue_4309();
    let provider = crate::services::provider::ProviderKind::Codex;
    let fresh_system_prompt = crate::services::provider::system_prompt_for_provider_turn(
        &provider,
        None,
        &built.system_prompt,
    )
    .expect("fresh Codex turns must receive the assembled system prompt");
    let folded = crate::services::codex::compose_codex_developer_instructions(
        Some(fresh_system_prompt),
        None,
    )
    .expect("Codex must fold a non-empty system prompt into developer instructions");

    assert!(folded.contains("[Proactive Memory Guidance]"));
    assert!(folded.contains("mcp__memento__tool_feedback"));
    assert!(
        !folded.contains(
            "If the tool is deferred, load it first via ToolSearch \
             `select:mcp__memento__tool_feedback`."
        ),
        "Codex developer instructions must omit the Claude-only ToolSearch clause: {folded}"
    );
}

#[test]
fn review_lite_and_lite_prompts_omit_tool_feedback_contract() {
    let _runtime = runtime_with_prompt_templates();
    // #4306: the tool_feedback contract lives inside the Full-only Proactive
    // Memory Guidance block. ReviewLite/Lite must show zero output change — the
    // whole block (and thus the contract) stays absent even with the memento
    // backend selected and the MCP available. #5168: the compact
    // recall-ownership override that used to survive on these profiles is gone
    // with path A, so these profiles now carry no memory block at all.
    let settings = ResolvedMemorySettings {
        backend: MemoryBackendKind::Memento,
        ..ResolvedMemorySettings::default()
    };

    for profile in [DispatchProfile::ReviewLite, DispatchProfile::Lite] {
        let prompt = build_system_prompt(
            "ctx",
            &[],
            "/tmp/agentdesk",
            ChannelId::new(1),
            "tok",
            None,
            profile,
            None,
            None,
            Some(&settings),
            true,
            true,
        );
        assert!(
            !prompt.contains("[Proactive Memory Guidance]"),
            "{profile:?} prompt must not include the proactive memory guidance block, got: {prompt}"
        );
        assert!(
            !prompt.contains("mcp__memento__tool_feedback"),
            "{profile:?} prompt must not carry the tool_feedback contract, got: {prompt}"
        );
        assert!(
            !prompt.contains("[Memory Recall Ownership]"),
            "#5168: AgentDesk no longer claims ownership of automatic recall, got: {prompt}"
        );
        assert!(
            !prompt.contains("Do not call `context` or `recall`"),
            "#5168: the do-not-call-context instruction must be gone, got: {prompt}"
        );
    }
}

fn build_shared_prompt_profile_for_test(
    binding: Option<&RoleBinding>,
    profile: DispatchProfile,
    shared_prompt_profile: SharedPromptProfile,
    shared_knowledge: Option<&str>,
    turn_id: &'static str,
) -> BuiltSystemPrompt {
    build_system_prompt_with_manifest(
        "ctx",
        &[],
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
        None,
        Some(turn_id),
    )
}

const TOOL_TEMPLATE: &str = "prompts/tool-output-efficiency.md";

#[test]
fn tool_output_efficiency_echo_is_filtered_after_template_edits() {
    use super::super::response_sanitizer::sanitize_hidden_context;

    let root = runtime_with_tool_output_template();
    let config = crate::runtime_layout::config_dir(root.path()).join("tool-output-efficiency.md");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    for (replacement, expected) in [
        (None, "[Tool Output Efficiency]"),
        (
            Some("[다른 효율 규칙]\n새 문구"),
            "[다른 효율 규칙]\n새 문구",
        ),
    ] {
        if let Some(text) = replacement {
            std::fs::write(&config, text).unwrap();
        }
        let prompt = build_prompt_with_optional_manifest_for().system_prompt;
        let (_, tail) = prompt.split_once("</adk:base>\n\n").unwrap();
        let (block, _) = tail.split_once("\n\n<adk:compression>").unwrap();
        assert!(block.contains(expected), "{block}");
        assert_eq!(
            sanitize_hidden_context(&format!("{block}\n\n실제 답변")),
            "실제 답변"
        );
        let quoted = format!("```text\n{block}\n```");
        assert_eq!(sanitize_hidden_context(&quoted), quoted);
    }
}

#[test]
fn runtime_guide_echo_is_filtered_after_template_edits() {
    use super::super::response_sanitizer::sanitize_hidden_context;

    let root = runtime_with_prompt_templates();
    let guide = root.path().join("prompts/agentdesk-runtime-guide.md");
    for body in [
        "## 도구\n\n새 안내 문단입니다.\n\n1. 첫 단계\n2. 둘째 단계",
        "머리말 없는 안내\n\n표시 이름을 먼저 확인합니다.",
    ] {
        std::fs::write(&guide, body).unwrap();
        let prompt = build_prompt_with_optional_manifest_for().system_prompt;
        let (_, tail) = prompt.split_once("</adk:base>\n\n").unwrap();
        let (block, _) = tail.split_once("\n\n<adk:tool-output-efficiency>").unwrap();
        assert!(block.contains(body), "{block}");
        assert_eq!(
            sanitize_hidden_context(&format!("{block}\n\n실제 답변")),
            "실제 답변"
        );
        let quoted = format!("```text\n{block}\n```");
        assert_eq!(sanitize_hidden_context(&quoted), quoted);
    }
}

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
    let headless = PromptProfiles::headless(DispatchProfile::Full);
    let memory = ResolvedMemorySettings {
        backend: MemoryBackendKind::Memento,
        ..Default::default()
    };
    let snapshots = || {
        [
            ("Claude", foreground, true, 1),
            ("Codex", foreground, false, 1),
            ("Headless", headless, false, 1),
            ("Thread", foreground, false, 2),
        ]
        .map(|(context, profiles, claude, channel)| {
            let built = build_system_prompt_with_manifest(
                context,
                &[],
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
fn runtime_guide_is_rendered_for_new_discord_sessions() {
    const HEADER: &str = "[AgentDesk Runtime Guide]\n";
    let root = runtime_with_prompt_templates();
    let guide = root.path().join("prompts/agentdesk-runtime-guide.md");
    let build = |dispatch, shared| {
        build_shared_prompt_profile_for_test(None, dispatch, shared, None, "guide-test")
    };
    let missing = build(DispatchProfile::Full, SharedPromptProfile::Full);
    assert!(!missing.system_prompt.contains(HEADER));

    let oversized = "가".repeat(2_000);
    let body = format!(
        "agentdesk discord-sendfile \"<filepath>\" --channel {{{{channel_id}}}} --key {{{{sendfile_key}}}}\n\
         <!-- profile: full -->\nFull guide.\n<!-- /profile -->\n\
         <!-- profile: review-lite -->\nReview guide.\n<!-- /profile -->\n\
         <!-- profile: all -->\nOversized section {oversized}\n<!-- /profile -->\n"
    );
    std::fs::write(&guide, body).unwrap();

    let key = "discord_1a7674eb4ee78df7";
    for (dispatch, shared, expected, excluded) in [
        (
            DispatchProfile::Full,
            SharedPromptProfile::Full,
            "Full guide.",
            "Review guide.",
        ),
        (
            DispatchProfile::ReviewLite,
            SharedPromptProfile::ReviewLite,
            "Review guide.",
            "Full guide.",
        ),
    ] {
        let built = build(dispatch, shared);
        let (_, rendered) = built
            .system_prompt
            .split_once(HEADER)
            .expect("runtime guide");
        assert!(rendered.contains(&format!(
            "agentdesk discord-sendfile \"<filepath>\" --channel 1 --key {key}"
        )));
        assert!(rendered.contains(expected));
        assert!(!rendered.contains(excluded));
        assert!(!rendered.contains("Oversized section"));
        let section = rendered.split("\n\n").next().unwrap();
        let echoed = format!("<adk:runtime-guide>\n{HEADER}{section}\n\nvisible answer");
        assert_eq!(
            super::super::response_sanitizer::sanitize_hidden_context(&echoed),
            "visible answer"
        );
        let manifest = built.manifest.expect("prompt manifest");
        let mut layers = manifest
            .layers
            .iter()
            .filter(|layer| layer.layer_name == "agentdesk_runtime_guide");
        let layer = layers.next().expect("runtime guide layer");
        assert!(layer.enabled && layer.full_content.is_none());
        assert!(!layer.redacted_preview.as_deref().unwrap().contains(key));
        assert!(layers.next().is_none());
    }
    let headless = build(DispatchProfile::Full, SharedPromptProfile::Headless);
    assert!(!headless.system_prompt.contains(HEADER));

    let override_path =
        crate::runtime_layout::config_dir(root.path()).join(guide.file_name().unwrap());
    std::fs::create_dir_all(override_path.parent().unwrap()).unwrap();
    std::fs::write(&override_path, "Installation guide.").unwrap();
    let overridden = build(DispatchProfile::Full, SharedPromptProfile::Full);
    assert!(overridden.system_prompt.contains("Installation guide."));
    assert!(!overridden.system_prompt.contains("Full guide."));

    std::fs::write(&override_path, "Updated installation guide.").unwrap();
    let updated = build(DispatchProfile::Full, SharedPromptProfile::Full);
    assert!(
        updated
            .system_prompt
            .contains("Updated installation guide.")
    );

    std::fs::write(
        &guide,
        "## Tools\nShared tools.\n## Formatting\nDefault format.\n## Files\nShared files.",
    )
    .unwrap();
    std::fs::write(
        &override_path,
        "## Formatting\nSite format.\n## Local\nSite appendix.",
    )
    .unwrap();
    let merged = build(DispatchProfile::Full, SharedPromptProfile::Full);
    assert!(merged.system_prompt.contains(
        "## Tools\nShared tools.\n## Formatting\nSite format.\n## Files\nShared files.\n## Local\nSite appendix."
    ));
    assert!(!merged.system_prompt.contains("Default format."));
    std::fs::write(
        &override_path,
        "<!-- profile: full -->\n## Formatting\nSite format.\n<!-- /profile -->",
    )
    .unwrap();
    assert!(
        build(DispatchProfile::Full, SharedPromptProfile::Full)
            .system_prompt
            .contains("Site format.")
    );
    let lite = build(DispatchProfile::ReviewLite, SharedPromptProfile::ReviewLite);
    assert!(lite.system_prompt.contains("Default format."));
    assert!(!lite.system_prompt.contains("Site format."));
    std::fs::write(
        &override_path,
        format!("## Formatting\n{}", "가".repeat(2_000)),
    )
    .unwrap();
    let clipped = build(DispatchProfile::Full, SharedPromptProfile::Full);
    assert!(
        clipped
            .system_prompt
            .contains("## Tools\nShared tools.\n[... truncated]")
    );
    assert!(!clipped.system_prompt.contains(&"가".repeat(2_000)));
    for unresolved in ["{{agent.id}}", "{{custom.value}}"] {
        std::fs::write(&override_path, unresolved).unwrap();
        let missing = build(DispatchProfile::Full, SharedPromptProfile::Full);
        assert!(!missing.system_prompt.contains(HEADER));
        assert!(
            !missing
                .manifest
                .unwrap()
                .layers
                .iter()
                .any(|l| l.layer_name == "agentdesk_runtime_guide")
        );
    }

    let shared_path = crate::runtime_layout::shared_prompt_path(root.path());
    std::fs::create_dir_all(shared_path.parent().unwrap()).unwrap();
    std::fs::write(
        &shared_path,
        "Shared {{agent.id}} {{channel_id}} {{sendfile_key}}",
    )
    .unwrap();
    let role_path = root.path().join("role.md");
    std::fs::write(
        &role_path,
        "Role {{agent.id}} {{channel_id}} {{custom.value}}",
    )
    .unwrap();
    let mut binding = test_role_binding("guide-agent");
    binding.prompt_file = role_path.display().to_string();
    let bound = build_shared_prompt_profile_for_test(
        Some(&binding),
        DispatchProfile::Full,
        SharedPromptProfile::Full,
        None,
        "guide-bindings-test",
    );
    assert!(
        bound
            .system_prompt
            .contains("Shared guide-agent 1 {{sendfile_key}}")
    );
    assert!(
        bound
            .system_prompt
            .contains("Role guide-agent 1 {{custom.value}}")
    );
}

#[test]
fn installed_runtime_guide_fits_after_binding_and_is_absent_from_headless() {
    crate::config::snapshot_reader_support::isolated(|| {
        const TEMPLATE: &str = "prompts/agentdesk-runtime-guide.md";
        const HEADER: &str = "[AgentDesk Runtime Guide]\n";
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let installed = root.path().join(TEMPLATE);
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
        let (before_cards, rest) = template.split_once("{{#if channel.cards}}").unwrap();
        let (cards, after_cards) = rest.split_once("{{/if}}").unwrap();
        assert!(cards.contains("agentdesk guide cards"));
        for enabled in [false, true] {
            config.agents = serde_yaml::from_str(&format!(
                "[{{id: guide-cards, name: Guide Cards, provider: claude, \
                 channels: {{claude: {{id: '{id}', a2ui_enabled: {enabled}}}}}}}]"
            ))
            .unwrap();
            crate::config_live_reload::install(config.clone());
            let limited = format!(
                "{HEADER}{}",
                format!(
                    "{before_cards}{}{after_cards}",
                    if enabled { cards } else { "" }
                )
                .trim_end()
                .replace("{{bot.name}}", &bot)
                .replace("{{bot.command}}", "command")
                .replace("{{bot.notify}}", "notify")
                .replace("{{channel_id}}", &id_text)
                .replace("{{sendfile_key}}", &key)
            );
            assert!(limited.chars().count() <= 2_000);
            let expected = format!("<adk:runtime-guide>\n{limited}\n</adk:runtime-guide>");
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
                for (profiles, visible) in [
                    (PromptProfiles::foreground(dispatch), true),
                    (PromptProfiles::headless(dispatch), false),
                ] {
                    let built = build_system_prompt_with_manifest(
                        "ctx",
                        &[],
                        "/tmp",
                        ChannelId::new(id),
                        ChannelId::new(id),
                        token,
                        None,
                        profiles,
                        None,
                        None,
                        None,
                        false,
                        false,
                        None,
                        None,
                        Some("guide"),
                    );
                    assert_eq!(built.system_prompt.contains(&expected), visible);
                    assert_eq!(built.system_prompt.contains(HEADER), visible);
                    assert!(!built.system_prompt.contains(token));
                    let manifest = built.manifest.unwrap();
                    let layer = manifest
                        .layers
                        .iter()
                        .find(|l| l.layer_name == "agentdesk_runtime_guide");
                    assert_eq!(layer.is_some(), visible);
                    if let Some(layer) = layer {
                        assert!(!layer.is_truncated);
                        assert!(layer.full_content.is_none());
                        assert!(!layer.redacted_preview.as_deref().unwrap().contains(&key));
                        let echo = format!("{expected}\n\n사용자에게 보일 답");
                        assert_eq!(
                            super::super::response_sanitizer::sanitize_hidden_context(&echo),
                            "사용자에게 보일 답"
                        );
                    }
                }
            }
        }
    });
}

#[test]
fn shared_prompt_gate_on_selects_full_review_lite_and_headless_profiles() {
    let runtime_root = runtime_with_prompt_templates();
    let shared_prompt_path = crate::runtime_layout::shared_prompt_path(runtime_root.path());
    std::fs::create_dir_all(shared_prompt_path.parent().expect("shared prompt parent"))
        .expect("create shared prompt parent");
    let full_padding = "x".repeat(7_000);
    let raw = format!(
        "<!-- profile: all -->\nALL PROFILE SENTINEL 4560\n<!-- /profile -->\n\
         <!-- profile: full -->\n{full_padding}\nFULL PROFILE SENTINEL 4560\n<!-- /profile -->\n\
         <!-- profile: review-lite -->\nREVIEW PROFILE SENTINEL 4560\n<!-- /profile -->\n\
         <!-- profile: headless -->\nHEADLESS PROFILE SENTINEL 4560\n<!-- /profile -->\n"
    );
    std::fs::write(&shared_prompt_path, raw).expect("write shared prompt");
    let binding = test_role_binding("shared-prompt-gate-on-4560");

    for (dispatch_profile, shared_profile, included, excluded) in [
        (
            DispatchProfile::Full,
            SharedPromptProfile::Full,
            "FULL PROFILE SENTINEL 4560",
            [
                "REVIEW PROFILE SENTINEL 4560",
                "HEADLESS PROFILE SENTINEL 4560",
            ],
        ),
        (
            DispatchProfile::ReviewLite,
            SharedPromptProfile::ReviewLite,
            "REVIEW PROFILE SENTINEL 4560",
            [
                "FULL PROFILE SENTINEL 4560",
                "HEADLESS PROFILE SENTINEL 4560",
            ],
        ),
        (
            DispatchProfile::Full,
            SharedPromptProfile::Headless,
            "HEADLESS PROFILE SENTINEL 4560",
            ["FULL PROFILE SENTINEL 4560", "REVIEW PROFILE SENTINEL 4560"],
        ),
    ] {
        let built = build_shared_prompt_profile_for_test(
            Some(&binding),
            dispatch_profile,
            shared_profile,
            None,
            "turn-shared-prompt-gate-on-4560",
        );
        let expected_reason = format!("profile={}", shared_profile.as_str());
        let manifest = built.manifest.as_ref().expect("prompt manifest");
        let layer = manifest
            .layers
            .iter()
            .find(|layer| layer.layer_name == "shared_agent_rules")
            .expect("shared agent rules layer");

        assert_eq!(
            layer.source.as_deref(),
            Some("settings.load_shared_prompt_for_profile")
        );
        assert_eq!(layer.reason.as_deref(), Some(expected_reason.as_str()));
        assert!(built.system_prompt.contains("ALL PROFILE SENTINEL 4560"));
        assert!(built.system_prompt.contains(included));
        for sentinel in excluded {
            assert!(
                !built.system_prompt.contains(sentinel),
                "{shared_profile:?} leaked {sentinel}: {}",
                built.system_prompt
            );
        }
        assert_eq!(built.system_prompt.matches(included).count(), 1);
        assert_eq!(
            built
                .system_prompt
                .matches("[Shared Agent Rules]\n")
                .count(),
            1
        );
        assert_eq!(
            manifest
                .layers
                .iter()
                .filter(|layer| layer.layer_name == "shared_agent_rules")
                .count(),
            1
        );
        assert!(!built.system_prompt.contains("<!-- profile:"));
        assert!(!built.system_prompt.contains("[Shared Agent Rules Index]"));
    }
}

#[test]
fn file_backed_shared_rules_obey_prompt_section_dedupe() {
    let runtime_root = runtime_with_prompt_templates();
    let shared_prompt_path = crate::runtime_layout::shared_prompt_path(runtime_root.path());
    std::fs::create_dir_all(shared_prompt_path.parent().expect("shared prompt parent"))
        .expect("create shared prompt parent");
    let shared_rules = "\n\n[Shared Agent Rules]\nDEDUPED FILE RULES 4560";
    std::fs::write(&shared_prompt_path, "DEDUPED FILE RULES 4560\n").expect("write shared prompt");
    let binding = test_role_binding("shared-prompt-dedupe-4560");

    let built = build_shared_prompt_profile_for_test(
        Some(&binding),
        DispatchProfile::Full,
        SharedPromptProfile::Full,
        Some(shared_rules),
        "turn-shared-prompt-dedupe-4560",
    );
    let manifest = built.manifest.expect("prompt manifest");

    assert_eq!(
        built
            .system_prompt
            .matches(shared_rules.trim_start())
            .count(),
        1
    );
    assert_eq!(
        manifest
            .layers
            .iter()
            .filter(|layer| layer.layer_name == "shared_agent_rules")
            .count(),
        1
    );
    assert_eq!(
        manifest
            .layers
            .iter()
            .filter(|layer| layer.layer_name == "shared_knowledge")
            .count(),
        0
    );
}

#[test]
fn foreign_workspace_full_prompt_omits_repo_relative_doc_paths() {
    let _runtime = runtime_with_prompt_templates();
    let binding = test_role_binding("project-cookingheart");
    let prompt = build_system_prompt(
        "ctx",
        &[],
        "/nonexistent-foreign-workspace-4314", // no docs/*.md rooted here
        ChannelId::new(1),
        "tok",
        Some(&binding),
        DispatchProfile::Full,
        None,
        None,
        Some(&ResolvedMemorySettings {
            backend: MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        }),
        true,
        true,
    );

    assert!(
        prompt.contains("[Shared Agent Rules Index]"),
        "generic shared-rules block must stay, got: {prompt}"
    );
    assert!(
        prompt.contains("Full shared prompt source: the configured `shared_prompt`"),
        "configured shared-prompt source line must stay, got: {prompt}"
    );
    assert!(
        !prompt.contains("docs/source-of-truth.md"),
        "foreign workspace must not reference docs/source-of-truth.md, got: {prompt}"
    );
    assert!(
        !prompt.contains("docs/memory-scope.md"),
        "foreign workspace must not reference docs/memory-scope.md, got: {prompt}"
    );
}

fn peer_directory_prompt() -> String {
    build_system_prompt(
        "ctx",
        &[],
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
    let path = crate::runtime_layout::config_file_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "server: {}\ndatabase: {enabled: false}\nvoice: {enabled: true}\nagents:\n  - {id: ch-tad, name: TechnicalArt, name_ko: 테크아트, keywords: [기술미술], peer_keywords: [아트]}\n  - {id: ch-ad, name: ArtDirector, name_ko: 아트디렉터, keywords: [미술감독], peer_keywords: [아트]}\n  - {id: voice-only, name: VoiceOnly, name_ko: 목소리, keywords: [음성전용]}\nmeeting:\n  channel_name: fixture\n  summary_agent: ch-tad\n  available_agents:\n    - ch-tad\n    - {role_id: ch-ad}\n    - voice-only\n",
    )
    .unwrap();
    crate::config::load_from_path(&path).expect("valid shared keyword fixture");
    let loaded = crate::services::discord_config_audit::load_runtime_config(root.path())
        .expect("config audit accepts shared directory keywords");
    let audit = crate::services::discord_config_audit::audit_and_reconcile_config_only(
        root.path(),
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
    let path = crate::runtime_layout::config_file_path(root.path());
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
        "adk-e2e-orchestrator",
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
        (
            "review_tuning",
            root.path()
                .join("runtime")
                .join("review-tuning-guidance.txt"),
            2_000,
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

#[test]
fn card_channel_allows_buttons_but_excludes_question_tools() {
    crate::config::snapshot_reader_support::isolated(|| {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let path = "prompts/base-discord.md";
        std::fs::create_dir_all(root.path().join("prompts")).unwrap();
        std::fs::copy(
            std::path::Path::new(crate::runtime_layout::REPO_ROOT).join(path),
            root.path().join(path),
        )
        .unwrap();
        for enabled in [false, true] {
            let mut config = crate::config::Config::default();
            config.agents=serde_yaml::from_str(&format!("[{{id: relay, name: Relay, provider: claude, channels: {{claude: {{id: '41', a2ui_enabled: {enabled}}}}}}}]")).unwrap();
            crate::config_live_reload::install(config);
            let built = build_system_prompt_with_manifest(
                "ctx",
                &[],
                "/tmp",
                ChannelId::new(41),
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
                Some("guide"),
            );
            assert!(built.system_prompt.contains("Do NOT call AskUserQuestion"));
            assert_eq!(
                built
                    .system_prompt
                    .contains("agentdesk discord-sendcard for Discord buttons"),
                enabled
            );
            assert_eq!(
                built
                    .system_prompt
                    .contains("does not support interactive prompts"),
                !enabled
            );
        }
    });
}
