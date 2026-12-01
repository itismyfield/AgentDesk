use super::super::*;

#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod retry_prompt_context;
#[cfg(feature = "test-support")]
pub mod retry_prompt_context;

/// Shared Agent Knowledge placement for a turn.
///
/// #5168: this used to also carry the memento `external_recall` / file-backend
/// `longterm_catalog` payloads fetched by the server on the turn's behalf
/// (path A). Server-side recall is gone — the model calls `context`/`recall`
/// through the Memento MCP itself — so only the SAK routing decision remains.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct MemoryInjectionPlan {
    pub(super) shared_knowledge_for_context: Option<String>,
    pub(super) shared_knowledge_for_system_prompt: Option<String>,
}

impl MemoryInjectionPlan {
    pub(super) fn sak_for_system_prompt(&self) -> Option<&str> {
        self.shared_knowledge_for_system_prompt.as_deref()
    }
}

crate::router_upper_measure_visibility! { [], pub(super), fn build_memory_injection_plan(
    provider: &ProviderKind,
    has_session_id: bool,
    dispatch_profile: DispatchProfile,
) -> MemoryInjectionPlan {
    let shared_knowledge = crate::services::discord::shared_memory::load_shared_knowledge();
    let should_inject_shared_knowledge =
        dispatch_profile == DispatchProfile::Full && !has_session_id;
    let shared_knowledge_for_context =
        if should_inject_shared_knowledge && !matches!(provider, ProviderKind::Claude) {
            shared_knowledge.as_deref().map(str::to_owned)
        } else {
            None
        };
    let shared_knowledge_for_system_prompt =
        if dispatch_profile == DispatchProfile::Full && matches!(provider, ProviderKind::Claude) {
            shared_knowledge.as_deref().map(str::to_owned)
        } else {
            None
        };

    MemoryInjectionPlan {
        shared_knowledge_for_context,
        shared_knowledge_for_system_prompt,
    }
}
}

pub(super) fn dispatch_profile_label(dispatch_profile: DispatchProfile) -> &'static str {
    match dispatch_profile {
        DispatchProfile::Full => "full",
        DispatchProfile::Lite => "lite",
        DispatchProfile::ReviewLite => "review_lite",
    }
}

pub(super) fn format_session_retry_context(raw_context: &str) -> Option<String> {
    let raw_context = raw_context.trim();
    if raw_context.is_empty() {
        None
    } else {
        Some(format!(
            "[이전 대화 복원 — 새 세션 시작으로 최근 대화를 컨텍스트에 포함합니다]\n\n{raw_context}"
        ))
    }
}

crate::router_upper_measure_visibility! { [
/// #4307 PR-B: wraps the voluntary tool_feedback reminder stashed at the end of
/// the previous turn into a labeled context block for the next turn's prompt.
/// Returns `None` for an empty reminder so the prompt is byte-for-byte unchanged
/// when nothing was stashed.
], pub(super), fn format_voluntary_feedback_reminder(reminder: &str) -> Option<String> {
    let reminder = reminder.trim();
    if reminder.is_empty() {
        None
    } else {
        Some(format!(
            "[메모리 리마인더 — 이전 턴 recall 후 tool_feedback 미평가]\n\n{reminder}"
        ))
    }
}
}

crate::router_upper_measure_visibility! { [
/// #4196: wraps the turn-end WIP (uncommitted-changes) warning stashed at the
/// end of the previous turn into a labeled context block for the next turn's
/// prompt, so the agent is reminded to commit/stash before the worktree state is
/// lost. Returns `None` for an empty warning so the prompt is byte-for-byte
/// unchanged when nothing was stashed (clean worktree at the previous turn end).
], pub(super), fn format_turn_end_wip_warning_injection(warning: &str) -> Option<String> {
    let warning = warning.trim();
    if warning.is_empty() {
        None
    } else {
        Some(format!(
            "[WIP 리마인더 — 이전 턴 종료 시 커밋되지 않은 변경사항 감지]\n\n{warning}"
        ))
    }
}
}

crate::router_upper_measure_visibility! { [], pub(super), fn merge_reply_contexts(
    primary: Option<String>,
    secondary: Option<String>,
) -> Option<String> {
    match (primary, secondary) {
        (Some(primary), Some(secondary)) => Some(format!("{secondary}\n\n{primary}")),
        (Some(primary), None) => Some(primary),
        (None, Some(secondary)) => Some(secondary),
        (None, None) => None,
    }
}
}

pub(super) fn build_headless_trigger_context(
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> Option<String> {
    // An iMessage prompt carries its own `[아이메시지 요청 · …]` header, so the source line only repeats it.
    let source = source
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "imessage");
    let metadata = metadata.filter(|value| !value.is_null());
    if source.is_none() && metadata.is_none() {
        return None;
    }

    let mut lines = vec!["[Headless trigger context]".to_string()];
    if let Some(source) = source {
        lines.push(format!("source: {source}"));
    }
    if let Some(metadata) = metadata {
        lines.push(format!("metadata: {}", metadata));
    }
    Some(lines.join("\n"))
}

pub(super) fn build_system_discord_context(
    channel_name: Option<&str>,
    category_name: Option<&str>,
    channel_id: ChannelId,
    headless_fallback: bool,
) -> String {
    match channel_name {
        Some(name) => {
            let cat_part = category_name
                .map(|value| format!(" (category: {value})"))
                .unwrap_or_default();
            format!(
                "Discord context: channel #{} (ID: {}){}",
                name,
                channel_id.get(),
                cat_part
            )
        }
        None if headless_fallback => format!(
            "Discord context: headless channel {} (no bound channel name)",
            channel_id.get()
        ),
        None => "Discord context: DM".to_string(),
    }
}

crate::router_upper_measure_visibility! { [], pub(super), fn wrap_user_prompt_with_author(
    request_owner_name: &str,
    request_owner: UserId,
    sanitized_prompt: String,
) -> String {
    crate::services::tui_input::human_frame::idle(
        request_owner_name,
        &request_owner.to_string(),
        &sanitized_prompt,
    )
}
}

crate::router_upper_measure_visibility! { [
#[allow(clippy::too_many_arguments)]
], pub(super), fn build_race_requeued_intervention(
    request_owner: UserId,
    user_msg_id: MessageId,
    user_text: &str,
    preserve_on_cancel: bool,
    reply_context: Option<String>,
    has_reply_boundary: bool,
    merge_consecutive: bool,
    pending_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Intervention {
    let queued_generation = crate::services::discord::runtime_store::process_generation();
    let source_generation = if preserve_on_cancel {
        crate::services::turn_orchestrator::SourceMessageQueuedGeneration::user_instruction(
            user_msg_id,
            queued_generation,
        )
    } else {
        crate::services::turn_orchestrator::SourceMessageQueuedGeneration::new(
            user_msg_id,
            queued_generation,
        )
    };
    Intervention {
        author_id: request_owner,
        author_is_bot: false,
        message_id: user_msg_id,
        queued_generation,
        source_message_ids: vec![user_msg_id],
        source_message_queued_generations: vec![source_generation],
        source_text_segments: Vec::new(),
        text: user_text.to_string(),
        mode: super::super::InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context,
        has_reply_boundary,
        merge_consecutive,
        pending_uploads,
    }
}
}

#[cfg(test)]
mod tests {
    use super::*;
    use poise::serenity_prelude::UserId;

    #[test]
    fn wrap_user_prompt_with_author_keeps_single_line_body_inline() {
        let prompt = wrap_user_prompt_with_author(
            "  Alice [ops]\nteam  ",
            UserId::new(77),
            "deploy it".to_string(),
        );

        assert_eq!(prompt, "[User: Alice (ops) team (ID: 77)] deploy it");
    }

    #[test]
    fn wrap_user_prompt_with_author_preserves_multiline_body() {
        let prompt =
            wrap_user_prompt_with_author("Alice", UserId::new(77), "line 1\r\nline 2".to_string());

        assert_eq!(prompt, "[User: Alice (ID: 77)]\nline 1\nline 2");
    }

    #[test]
    fn race_requeue_carries_the_intake_cancel_preservation_decision() {
        let runtime_root = tempfile::tempdir().expect("race-requeue runtime root");
        let _root_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
        let message_id = MessageId::new(4_247_201);

        let human = build_race_requeued_intervention(
            UserId::new(77),
            message_id,
            "keep this instruction",
            true,
            None,
            false,
            false,
            Vec::new(),
        );
        assert!(human.preserve_on_cancel());
        assert_eq!(human.source_message_queued_generations.len(), 1);
        assert!(human.source_message_queued_generations[0].preserve_on_cancel);

        let automation = build_race_requeued_intervention(
            UserId::new(78),
            MessageId::new(4_247_202),
            "DISPATCH:automation",
            false,
            None,
            false,
            false,
            Vec::new(),
        );
        assert!(!automation.preserve_on_cancel());
        assert!(!automation.source_message_queued_generations[0].preserve_on_cancel);
    }

    /// #4307 PR-B (a): a stashed reminder, run through the SAME assembly helpers
    /// the intake path uses (`format_voluntary_feedback_reminder` +
    /// `merge_reply_contexts`), must land in the reply context that feeds the
    /// next-turn prompt, with its labeled header and the raw reminder body.
    #[test]
    fn voluntary_feedback_reminder_is_injected_into_reply_context() {
        let reminder = "이번 턴 recall 2건 중 tool_feedback 0/2. 평가 후 턴 종료: [se-1, se-2]";
        let reply_context = merge_reply_contexts(
            Some("[Reply context] earlier discord quote".to_string()),
            format_voluntary_feedback_reminder(reminder),
        )
        .expect("reply context present when a reminder is stashed");

        assert!(
            reply_context.contains("[메모리 리마인더"),
            "the injected block must carry the reminder label"
        );
        assert!(
            reply_context.contains(reminder),
            "the injected block must carry the raw reminder body"
        );
        assert!(
            reply_context.contains("earlier discord quote"),
            "the pre-existing reply context must be preserved"
        );
        // merge prepends the reminder (secondary) ahead of the prior context.
        assert!(
            reply_context.find("[메모리 리마인더").unwrap()
                < reply_context.find("earlier discord quote").unwrap(),
            "the reminder must lead the merged reply context"
        );
    }

    /// #4307 PR-B (d): with no reminder stashed the reply context is byte-for-byte
    /// unchanged — `format_voluntary_feedback_reminder` yields `None` for empty
    /// input and `merge_reply_contexts` returns the primary untouched.
    #[test]
    fn absent_voluntary_feedback_reminder_leaves_reply_context_unchanged() {
        let base = "[Reply context] earlier discord quote".to_string();

        assert_eq!(format_voluntary_feedback_reminder("   "), None);
        assert_eq!(
            merge_reply_contexts(
                Some(base.clone()),
                format_voluntary_feedback_reminder("   "),
            ),
            Some(base.clone()),
        );
        // Nothing to inject and no prior context → the prompt gains no chunk.
        assert_eq!(
            merge_reply_contexts(None, format_voluntary_feedback_reminder("")),
            None,
        );
    }

    /// #4196: a WIP warning stashed at the previous turn's end, run through the
    /// SAME assembly helpers the intake path uses (`take_and_merge_wip_warning` →
    /// `format_turn_end_wip_warning_injection` + `merge_reply_contexts`), must
    /// land in the reply context that feeds the next-turn prompt so the agent is
    /// reminded to commit/stash its uncommitted changes. Mutation guard: if the
    /// injection is removed (format helper returns `None`), the `.expect` below
    /// panics and this test FAILS.
    #[test]
    fn wip_warning_is_injected_into_reply_context_when_uncommitted_changes_exist() {
        let warning = "⚠️ **턴을 완료하기 전에 커밋되지 않은 변경사항을 확인하세요.**\n\
             작업공간: `/tmp/wt`\n\
             파일 수: 스테이징됨 1개 · 스테이징 안 됨 1개 · 추적되지 않음 1개\n\
             턴을 끝내기 전에 변경사항을 커밋하거나 명시적으로 폐기하세요.";
        let reply_context = merge_reply_contexts(
            Some("[Reply context] earlier discord quote".to_string()),
            format_turn_end_wip_warning_injection(warning),
        )
        .expect("reply context present when a WIP warning is stashed");

        assert!(
            reply_context.contains("[WIP 리마인더"),
            "the injected block must carry the WIP reminder label"
        );
        assert!(
            reply_context.contains(warning),
            "the injected block must carry the raw WIP warning body"
        );
        assert!(
            reply_context.contains("earlier discord quote"),
            "the pre-existing reply context must be preserved"
        );
        // merge prepends the WIP warning (secondary) ahead of the prior context.
        assert!(
            reply_context.find("[WIP 리마인더").unwrap()
                < reply_context.find("earlier discord quote").unwrap(),
            "the WIP warning must lead the merged reply context"
        );
    }

    /// #4196: with a CLEAN worktree the previous turn stashes nothing, so the
    /// next turn's reply context is byte-for-byte unchanged —
    /// `format_turn_end_wip_warning_injection` yields `None` for empty input and
    /// `merge_reply_contexts` returns the primary untouched.
    #[test]
    fn absent_wip_warning_leaves_reply_context_unchanged_when_worktree_clean() {
        let base = "[Reply context] earlier discord quote".to_string();

        assert_eq!(format_turn_end_wip_warning_injection("   "), None);
        assert_eq!(
            merge_reply_contexts(
                Some(base.clone()),
                format_turn_end_wip_warning_injection("   "),
            ),
            Some(base.clone()),
        );
        // Nothing to inject and no prior context → the prompt gains no chunk.
        assert_eq!(
            merge_reply_contexts(None, format_turn_end_wip_warning_injection("")),
            None,
        );
    }

    /// #4310: the SAK layer must not depend on memory-backend state. #5168
    /// removed the recall payload the plan used to carry, so the surviving
    /// guard is that SAK still lands in the Claude system prompt across every
    /// dispatch profile that is supposed to receive it, and stays out of the
    /// ones that are not.
    #[test]
    fn issue_4310_sak_layer_is_independent_of_memory_backend_state() {
        let runtime_root = tempfile::tempdir().expect("runtime root");
        let _root_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
        let sak_path = crate::runtime_layout::shared_agent_knowledge_path(runtime_root.path());
        std::fs::create_dir_all(sak_path.parent().expect("SAK parent")).expect("create SAK parent");
        std::fs::write(&sak_path, "state-independent rules").expect("write SAK");
        crate::services::discord::shared_memory::invalidate_shared_knowledge_cache_for_tests();
        let expected = "[Shared Agent Knowledge]\nstate-independent rules";

        for has_session_id in [false, true] {
            let plan = build_memory_injection_plan(
                &ProviderKind::Claude,
                has_session_id,
                DispatchProfile::Full,
            );
            assert_eq!(
                plan.sak_for_system_prompt(),
                Some(expected),
                "Claude Full turns keep SAK in the system prompt (has_session_id={has_session_id})"
            );
            assert_eq!(
                plan.shared_knowledge_for_context, None,
                "Claude never receives SAK through the user context"
            );
        }

        // Non-Claude providers get SAK through the user context instead, and
        // only on a fresh session.
        let fresh = build_memory_injection_plan(&ProviderKind::Codex, false, DispatchProfile::Full);
        assert_eq!(
            fresh.shared_knowledge_for_context.as_deref(),
            Some(expected)
        );
        assert_eq!(fresh.sak_for_system_prompt(), None);
        let resumed =
            build_memory_injection_plan(&ProviderKind::Codex, true, DispatchProfile::Full);
        assert_eq!(resumed.shared_knowledge_for_context, None);
    }

    /// The SAK file is a fallback for deployments whose agents lack the Memento
    /// MCP: `auto` follows the live config's MCP catalog, `on`/`off` override it.
    #[test]
    fn sak_injection_is_a_fallback_for_configs_without_memento_mcp() {
        let runtime_root = tempfile::tempdir().expect("runtime root");
        let _root_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let sak_path = crate::runtime_layout::shared_agent_knowledge_path(runtime_root.path());
        std::fs::create_dir_all(sak_path.parent().expect("SAK parent")).expect("create SAK parent");
        std::fs::write(&sak_path, "fallback rules").expect("write SAK");
        crate::services::discord::shared_memory::invalidate_shared_knowledge_cache_for_tests();
        let expected = "[Shared Agent Knowledge]\nfallback rules";
        let memento: crate::config::McpServerConfig =
            serde_yaml::from_str("url: http://127.0.0.1:57332/mcp").expect("memento server");

        for (has_memento, policy, injected) in [
            (true, None, false),
            (true, Some("auto"), false),
            (false, None, true),
            (true, Some("on"), true),
            (false, Some("off"), false),
        ] {
            let mut config = crate::config::Config::default();
            config.mcp_servers.clear();
            if has_memento {
                config.mcp_servers.insert("memento".into(), memento.clone());
            }
            config.memory = policy.map(|policy| {
                serde_yaml::from_str(&format!("shared_knowledge_injection: {policy}"))
                    .expect("memory policy")
            });
            crate::config_live_reload::install(config);
            let want = injected.then_some(expected);
            let claude =
                build_memory_injection_plan(&ProviderKind::Claude, false, DispatchProfile::Full);
            let codex =
                build_memory_injection_plan(&ProviderKind::Codex, false, DispatchProfile::Full);
            let case = format!("memento={has_memento} policy={policy:?}");
            assert_eq!(claude.sak_for_system_prompt(), want, "{case}");
            assert_eq!(
                codex.shared_knowledge_for_context.as_deref(),
                want,
                "{case}"
            );
        }
    }
}
