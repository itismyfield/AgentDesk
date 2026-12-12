use super::dispatch_contract::render_dispatch_contract;
use super::manifest::{
    prompt_manifest_content_sha256, recovery_context_manifest_layer,
    truncate_prompt_manifest_preview,
};
use super::*;
use crate::db::prompt_manifests::PromptContentVisibility;
use crate::domain::memory::MemoryBackendKind;
use crate::services::discord::settings::RoleBinding;
use crate::services::observability::recovery_audit::{
    RecoveryAuditRecord, recovery_context_sha256,
};

fn build_prompt_with_manifest_for(
    current_task: &CurrentTaskContext<'_>,
    dispatch_type: Option<&str>,
) -> BuiltSystemPrompt {
    let _runtime = runtime_with_tool_output_template();
    build_prompt_with_optional_manifest_for(Some(current_task), dispatch_type)
}

fn build_prompt_with_optional_manifest_for(
    current_task: Option<&CurrentTaskContext<'_>>,
    dispatch_type: Option<&str>,
) -> BuiltSystemPrompt {
    build_system_prompt_with_manifest(
        "ctx",
        &[],
        "/tmp",
        ChannelId::new(1),
        ChannelId::new(1),
        "tok",
        None,
        false,
        PromptProfiles::foreground(DispatchProfile::Full),
        dispatch_type,
        current_task,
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
    let built = build_prompt_with_optional_manifest_for(None, Some("implementation"));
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
                false,
                profiles,
                None,
                None,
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
        }
    });
}

#[test]
fn issue_4310_role_and_sak_layers_survive_memento_health_changes() {
    let temp = tempfile::tempdir().expect("prompt dir");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(temp.path());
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
            false,
            DispatchProfile::Full,
            None,
            None,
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
        false,
        DispatchProfile::Full,
        Some("implementation"),
        None,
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
    let current_task = CurrentTaskContext {
        dispatch_id: Some("dispatch-log-secret"),
        card_title: Some("Instrument prompt manifest logging"),
        ..CurrentTaskContext::default()
    };
    let built = build_prompt_with_manifest_for(&current_task, Some("implementation"));

    let manifest = built.manifest.expect("prompt manifest");
    let dispatch_layer = manifest
        .layers
        .iter()
        .find(|layer| layer.layer_name == "dispatch_contract")
        .expect("dispatch_contract manifest layer");
    let full_content = dispatch_layer.full_content.as_deref().unwrap();
    let sensitive_contract_fragment = "PATCH /api/dispatches/dispatch-log-secret";
    // Full content stays in the manifest for storage/audit even though it is
    // never emitted to the log surface below.
    assert!(full_content.contains(sensitive_contract_fragment));

    // Exactly the metadata logged at info level — no full_content field exists.
    let layer_hashes = format!("{:?}", prompt_manifest_layer_hashes(&manifest));
    assert_eq!(manifest.layers.len(), 8);
    assert_eq!(manifest.layer_count, 6);
    assert_eq!(
        manifest.total_input_bytes,
        i64::try_from(built.system_prompt.len()).unwrap()
    );
    for required in [
        "base_discord",
        "tool_output_efficiency",
        "context_compression",
        "api_friction_guidance",
        "current_task",
        "dispatch_contract",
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
    assert!(layer_hashes.contains("dispatch_contract"));
    assert!(layer_hashes.contains(&dispatch_layer.content_sha256));
    for layer in &manifest.layers {
        assert!(layer_hashes.contains(layer.layer_name.as_str()));
        assert!(layer_hashes.contains(layer.content_sha256.as_str()));
    }
    // The logged hash list must never carry the body or any sensitive fragment.
    assert!(!layer_hashes.contains("full_content"));
    assert!(!layer_hashes.contains(sensitive_contract_fragment));
    assert!(!layer_hashes.contains("PATCH /api/dispatches"));
}

#[test]
fn current_task_dispatch_layer_is_recorded_with_redacted_preview_only() {
    let current_task = CurrentTaskContext {
        dispatch_id: Some("dispatch-1534"),
        card_id: Some("card-1534"),
        dispatch_title: Some("Follow up with user@example.com token=super-secret-123"),
        card_title: Some("Instrument current task layer"),
        github_issue_url: Some("https://github.com/itismyfield/AgentDesk/issues/1534"),
        ..CurrentTaskContext::default()
    };

    let built = build_prompt_with_manifest_for(&current_task, Some("implementation"));

    assert!(built.system_prompt.contains("[Current Task]"));
    let manifest = built.manifest.expect("prompt manifest");
    assert_eq!(manifest.layers.len(), 8);
    let layer = manifest
        .layers
        .iter()
        .find(|layer| layer.layer_name == "current_task")
        .expect("current_task layer");
    assert!(layer.enabled);
    assert_eq!(layer.layer_name, "current_task");
    assert_eq!(layer.source.as_deref(), Some("task_dispatches.context"));
    assert_eq!(layer.reason.as_deref(), Some("dispatch_id=dispatch-1534"));
    assert_eq!(
        layer.content_visibility,
        PromptContentVisibility::UserDerived
    );
    assert!(layer.full_content.is_none());

    let preview = layer.redacted_preview.as_deref().unwrap();
    assert!(preview.contains("[redacted-email]"));
    assert!(preview.contains("token=***"));
    assert!(!preview.contains("[Dispatch Contract]"));
    assert!(!preview.contains("user@example.com"));
    assert!(!preview.contains("super-secret-123"));

    let serialized = serde_json::to_value(layer).unwrap();
    assert_eq!(serialized["enabled"], true);
    assert_eq!(serialized["full_content"], serde_json::Value::Null);
}

#[test]
fn full_prompt_manifest_records_shared_knowledge_and_longterm_catalog() {
    let runtime_root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
    let binding = test_role_binding("manifest-inventory-agent");
    let built = build_system_prompt_with_manifest(
        "ctx",
        &[],
        "/tmp",
        ChannelId::new(1),
        ChannelId::new(1),
        "tok",
        Some(&binding),
        false,
        PromptProfiles::foreground(DispatchProfile::Full),
        None,
        None,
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
fn dispatch_contract_layer_records_adk_full_content() {
    let current_task = CurrentTaskContext {
        dispatch_id: Some("dispatch-1537"),
        card_title: Some("Instrument dispatch contract layer"),
        ..CurrentTaskContext::default()
    };

    let built = build_prompt_with_manifest_for(&current_task, Some("implementation"));
    let manifest = built.manifest.expect("prompt manifest");
    let layer = manifest
        .layers
        .iter()
        .find(|layer| layer.layer_name == "dispatch_contract")
        .expect("dispatch_contract manifest layer");

    assert!(layer.enabled);
    assert_eq!(
        layer.source.as_deref(),
        Some("prompt_builder.render_dispatch_contract")
    );
    assert_eq!(
        layer.reason.as_deref(),
        Some("dispatch_type=implementation")
    );
    assert!(layer.chars > 0);
    assert!(layer.tokens_est > 0);
    assert_eq!(
        layer.content_visibility,
        PromptContentVisibility::AdkProvided
    );
    assert_eq!(
        layer.full_content.as_deref(),
        render_dispatch_contract(Some("implementation"), &current_task).as_deref()
    );
    let full_content = layer.full_content.as_deref().unwrap();
    assert_eq!(
        layer.redacted_preview.as_deref(),
        Some(truncate_prompt_manifest_preview(full_content, 200).as_str())
    );
    assert_eq!(
        layer.content_sha256,
        prompt_manifest_content_sha256(full_content)
    );
    assert!(full_content.contains("[Dispatch Contract]"));
    assert!(full_content.contains("`OUTCOME: noop`"));
    assert!(full_content.contains("PATCH /api/dispatches/dispatch-1537"));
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

#[test]
fn phase_gate_contract_requires_verdict_and_checks() {
    let dispatch_context = serde_json::json!({
        "phase_gate": {
            "pass_verdict": "phase_gate_passed",
            "checks": ["merge_verified", "issue_closed", "build_passed"]
        }
    });
    let dispatch_context_raw = dispatch_context.to_string();
    let current_task = CurrentTaskContext {
        dispatch_id: Some("dispatch-phase-gate-1"),
        dispatch_context: Some(&dispatch_context_raw),
        ..CurrentTaskContext::default()
    };
    let contract = render_dispatch_contract(Some("phase-gate"), &current_task)
        .expect("phase-gate dispatch contract");

    assert!(contract.contains("PATCH /api/dispatches/dispatch-phase-gate-1"));
    assert!(contract.contains("result.verdict는 반드시 `phase_gate_passed`"));
    assert!(contract.contains("\"verdict\":\"phase_gate_passed\""));
    assert!(contract.contains("\"merge_verified\":{\"status\":\"pass\"}"));
    assert!(contract.contains("review verdict API는 사용하지 않는다"));
}

#[path = "memory_scope_tests.rs"]
mod memory_scope_tests;

fn build_codex_memento_prompt_for_issue_4309() -> BuiltSystemPrompt {
    let runtime_root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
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
        false,
        PromptProfiles::foreground(DispatchProfile::Full),
        None,
        None,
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
    let runtime_root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
    let binding = RoleBinding {
        role_id: "project-agentdesk".to_string(),
        prompt_file: "/nonexistent".to_string(),
        provider: None,
        model: None,
        reasoning_effort: None,
        peer_agents_enabled: true,
        memory: Default::default(),
    };
    let dispatch_context = serde_json::json!({
        "repo": "itismyfield/AgentDesk",
        "issue_number": 1473,
        "review_quality_scope_reminder": "Review only the requested change and directly related regressions.",
        "review_verdict_guidance": "Use improve when actionable regressions are found.",
        "verdict_endpoint": "POST /api/reviews/verdict"
    });
    let dispatch_context_raw = dispatch_context.to_string();
    let current_task = CurrentTaskContext {
        dispatch_id: Some("dispatch-review-1473"),
        card_id: Some("card-1473"),
        dispatch_title: Some("[Review] #1473"),
        dispatch_context: Some(&dispatch_context_raw),
        card_title: Some("trim review MCP catalog"),
        github_issue_url: Some("https://github.com/itismyfield/AgentDesk/issues/1473"),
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
        false,
        DispatchProfile::Full,
        Some("implementation"),
        Some(&current_task),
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
        false,
        DispatchProfile::ReviewLite,
        Some("review"),
        Some(&current_task),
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
    assert!(review_prompt.contains("Review Scope Reminder"));
    assert!(review_prompt.contains("Review Verdict Guidance"));
    assert!(review_prompt.contains("Verdict Endpoint: POST /api/reviews/verdict"));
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
        let dispatch_type = match profile {
            DispatchProfile::ReviewLite => Some("review"),
            _ => None,
        };
        let prompt = build_system_prompt(
            "ctx",
            &[],
            "/tmp/agentdesk",
            ChannelId::new(1),
            "tok",
            None,
            false,
            profile,
            dispatch_type,
            None,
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
        false,
        PromptProfiles::new(profile, shared_prompt_profile),
        (profile == DispatchProfile::ReviewLite).then_some("review"),
        None,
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

fn runtime_with_tool_output_template() -> crate::config::TestRuntimeRootGuard {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let source = std::path::Path::new(crate::runtime_layout::REPO_ROOT).join(TOOL_TEMPLATE);
    std::fs::create_dir_all(root.path().join("prompts")).unwrap();
    std::fs::copy(source, root.path().join(TOOL_TEMPLATE)).unwrap();
    root
}

#[test]
fn tool_output_efficiency_reads_runtime_template() {
    use std::fs;

    let root = runtime_with_tool_output_template();
    let template = fs::read_to_string(root.path().join(TOOL_TEMPLATE)).unwrap();
    let section = template.trim_end();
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
                false,
                profiles,
                (profiles == headless).then_some("implementation"),
                None,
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
            prompt.lines().nth(1).unwrap(),
            manifest.total_input_bytes,
            prompt_manifest_content_sha256(prompt)
        );
        assert_eq!(manifest.layers[1].layer_name, "tool_output_efficiency");
        assert_eq!(manifest.layers[1].full_content.as_deref(), Some(section));
        assert!(prompt.contains(&format!("\n\n{section}\n\n[Context Compression]")));
    }

    let updated = "[Tool Output Efficiency]\n출력 범위를 먼저 정한다.";
    fs::write(&config, updated).unwrap();
    for ((prompt, manifest), (before, _)) in snapshots().iter().zip(&original) {
        assert_eq!(prompt, &before.replace(section, updated));
        assert_eq!(
            manifest.layers[1].content_sha256,
            prompt_manifest_content_sha256(updated)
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
    let root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(root.path());
    let guide = root.path().join("prompts/agentdesk-runtime-guide.md");
    let build = |dispatch, shared| {
        build_shared_prompt_profile_for_test(None, dispatch, shared, None, "guide-test")
    };
    let missing = build(DispatchProfile::Full, SharedPromptProfile::Full);
    assert!(!missing.system_prompt.contains(HEADER));

    std::fs::create_dir_all(guide.parent().unwrap()).unwrap();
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
        let echoed = format!("{HEADER}{section}\n\nvisible answer");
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
fn shared_prompt_gate_on_selects_full_review_lite_and_headless_profiles() {
    let runtime_root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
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
    let runtime_root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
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

    assert_eq!(built.system_prompt.matches(shared_rules).count(), 1);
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
    let runtime_root = tempfile::tempdir().expect("runtime root");
    let _runtime_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
    // #4314 (end-to-end anchor): a Full-profile agent whose cwd is NOT an
    // AgentDesk checkout (no docs/source-of-truth.md / docs/memory-scope.md
    // under it) must never get the repo-relative doc references injected into
    // its assembled system prompt — neither via the Shared Agent Rules Index
    // nor via the Proactive Memory Guidance memento branch. The generic
    // shared-rules block and the absolute `_shared.prompt.md` source line stay.
    let binding = test_role_binding("project-cookingheart");
    let prompt = build_system_prompt(
        "ctx",
        &[],
        "/nonexistent-foreign-workspace-4314", // no docs/*.md rooted here
        ChannelId::new(1),
        "tok",
        Some(&binding),
        false,
        DispatchProfile::Full,
        Some("implementation"),
        None,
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
        prompt.contains("_shared.prompt.md"),
        "absolute shared-prompt source line must stay, got: {prompt}"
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

#[test]
fn implementation_and_rework_render_one_pr_merge_contract_for_every_merge_strategy_mode_input() {
    // #5716: merge_strategy_mode no longer selects a completion contract.
    let dispatch_contexts = [
        None,
        Some(r#"{"merge_strategy_mode":""}"#),
        Some(r#"{"merge_strategy_mode":"unknown-mode"}"#),
        Some(r#"{"merge_strategy_mode":"direct-first"}"#),
        Some(r#"{"merge_strategy_mode":"pr-always"}"#),
    ];

    let mut rendered = Vec::new();
    for dispatch_type in ["implementation", "rework"] {
        for dispatch_context in dispatch_contexts {
            let current_task = CurrentTaskContext {
                dispatch_id: Some("dispatch-5716"),
                dispatch_context,
                ..CurrentTaskContext::default()
            };
            let contract = render_dispatch_contract(Some(dispatch_type), &current_task)
                .expect("dispatch contract");
            let case = format!("{dispatch_type}/{dispatch_context:?}");

            for required in [
                "`main` 에 직접 커밋하거나 push 하지 않는다",
                "브랜치를 push 하고 PR 을 연다",
                "CI·리뷰 결과를 직접 babysitting 한다",
                "실패하면 같은 PR 에서 수리 후 재시도",
            ] {
                assert!(
                    contract.contains(required),
                    "{case} lost `{required}`: {contract}"
                );
            }
            for banned in [
                "git push origin HEAD:main",
                "direct-first",
                "PR fallback",
                "merge_strategy_mode",
            ] {
                assert!(!contract.contains(banned), "{case} injected `{banned}`");
            }
            rendered.push(contract);
        }
    }

    assert!(
        rendered.windows(2).all(|pair| pair[0] == pair[1]),
        "merge_strategy_mode still varies the rendered dispatch contract"
    );
}

#[test]
fn system_prompt_inspection_preserves_pending_restore_for_the_next_turn() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let channel = ChannelId::new(7_378_901);
    let id = channel.get().to_string();
    let packet = "pending owner restore packet for inspection";
    crate::services::agent_recovery::stage_restore_packet_for_test(&id, packet);
    let build = |profiles| {
        build_system_prompt_with_manifest(
            "ctx",
            &[],
            root.path().to_str().unwrap(),
            channel,
            channel,
            "test-token",
            None,
            false,
            profiles,
            None,
            None,
            None,
            None,
            None,
            false,
            false,
            None,
            None,
            None,
        )
    };
    let built = build(PromptProfiles::inspection(DispatchProfile::Full));
    let remaining = crate::services::agent_recovery::take_restore_packet(&id);
    assert!(built.system_prompt.contains(packet));
    assert_eq!(
        remaining.as_deref(),
        Some(packet),
        "inspection must not consume the next owner's restore packet"
    );
    crate::services::agent_recovery::stage_restore_packet_for_test(&id, packet);
    assert!(
        build(PromptProfiles::foreground(DispatchProfile::Full))
            .system_prompt
            .contains(packet)
    );
    assert!(
        crate::services::agent_recovery::take_restore_packet(&id).is_none(),
        "normal turns still consume restore packets"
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
        false,
        DispatchProfile::Full,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
    )
}

#[test]
fn peer_directory_shared_keywords_are_not_voice_aliases_or_meeting_keywords() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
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
    )
    .unwrap();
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
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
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
    let paths = [
        ("role_prompt", root.path().join("role.md"), 12_000),
        (
            "shared_agent_rules",
            crate::runtime_layout::shared_prompt_path(root.path()),
            12_000,
        ),
        (
            "agentdesk_runtime_guide",
            root.path().join("prompts/agentdesk-runtime-guide.md"),
            2_000,
        ),
        (
            "review_tuning",
            root.path().join("runtime/review-tuning-guidance.txt"),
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
