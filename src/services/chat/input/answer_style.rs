use super::super::*;
use crate::domain::provider::SharedKnowledgePlacement;

pub mod retry_prompt_context;

#[derive(Debug, PartialEq, Eq)]
pub struct MemoryInjectionPlan {
    pub shared_knowledge_for_context: Option<String>,
    pub shared_knowledge_for_system_prompt: Option<String>,
}

impl MemoryInjectionPlan {
    pub fn sak_for_system_prompt(&self) -> Option<&str> {
        self.shared_knowledge_for_system_prompt.as_deref()
    }
}

pub fn build_memory_injection_plan(
    provider: &ProviderKind,
    has_session_id: bool,
    dispatch_profile: DispatchProfile,
) -> MemoryInjectionPlan {
    let shared_knowledge = crate::services::chat::shared_memory::load_shared_knowledge()
        .filter(|_| dispatch_profile == DispatchProfile::Full);
    let placement = provider
        .descriptor()
        .map_or(SharedKnowledgePlacement::InitialTurnContext, |entry| {
            entry.shared_knowledge_placement
        });
    let (shared_knowledge_for_context, shared_knowledge_for_system_prompt) = match placement {
        SharedKnowledgePlacement::SystemPrompt => (None, shared_knowledge),
        SharedKnowledgePlacement::InitialTurnContext => {
            (shared_knowledge.filter(|_| !has_session_id), None)
        }
    };

    MemoryInjectionPlan {
        shared_knowledge_for_context,
        shared_knowledge_for_system_prompt,
    }
}

pub fn dispatch_profile_label(dispatch_profile: DispatchProfile) -> &'static str {
    match dispatch_profile {
        DispatchProfile::Full => "full",
        DispatchProfile::Lite => "lite",
        DispatchProfile::ReviewLite => "review_lite",
    }
}

pub fn build_headless_trigger_context(
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> Option<String> {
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
        let mut visible = metadata.clone();
        if let Some(fields) = visible.as_object_mut()
            && (fields.remove("delegation_receipt_ref").is_some()
                || fields
                    .get("human_input")
                    .and_then(|v| v["origin_id"].as_str())
                    .is_some_and(|id| id.starts_with("dlg:") || id.starts_with("dlg-wake:")))
            && let Some(human) = fields
                .get_mut("human_input")
                .and_then(serde_json::Value::as_object_mut)
        {
            human.remove("origin_id");
            if human.is_empty() {
                fields.remove("human_input");
            }
        }
        lines.push(format!("metadata: {}", visible));
    }
    Some(lines.join("\n"))
}

pub fn wrap_user_prompt_with_author(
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

#[allow(clippy::too_many_arguments)]
pub fn build_race_requeued_intervention(
    request_owner: UserId,
    user_msg_id: MessageId,
    user_text: impl Into<String>,
    preserve_on_cancel: bool,
    reply_context: Option<String>,
    has_reply_boundary: bool,
    merge_consecutive: bool,
    pending_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Intervention {
    let mut intervention = Intervention {
        author_id: request_owner,
        author_is_bot: false,
        message_id: user_msg_id,
        queued_generation: crate::services::chat::runtime_store::process_generation(),
        source_message_ids: Vec::new(),
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: user_text.into(),
        mode: crate::services::turn_orchestrator::InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context,
        has_reply_boundary,
        merge_consecutive,
        pending_uploads,
    };
    append_queued_sources(&mut intervention, [user_msg_id], preserve_on_cancel);
    intervention
}

pub fn append_queued_sources(
    intervention: &mut Intervention,
    sources: impl IntoIterator<Item = MessageId>,
    preserve_on_cancel: bool,
) {
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;
    for source in sources {
        let mut queued = SourceMessageQueuedGeneration::new(source, intervention.queued_generation);
        queued.preserve_on_cancel = preserve_on_cancel;
        intervention.source_message_ids.push(source);
        intervention.source_message_queued_generations.push(queued);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::UserId;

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

    #[test]
    fn issue_4310_sak_layer_is_independent_of_memory_backend_state() {
        let runtime_root = tempfile::tempdir().expect("runtime root");
        let _root_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());
        let sak_path = crate::runtime_layout::shared_agent_knowledge_path(runtime_root.path());
        std::fs::create_dir_all(sak_path.parent().expect("SAK parent")).expect("create SAK parent");
        std::fs::write(&sak_path, "state-independent rules").expect("write SAK");
        crate::services::chat::shared_memory::invalidate_shared_knowledge_cache_for_tests();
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

        for provider in [
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Unsupported("other".into()),
        ] {
            let fresh = build_memory_injection_plan(&provider, false, DispatchProfile::Full);
            assert_eq!(
                fresh.shared_knowledge_for_context.as_deref(),
                Some(expected)
            );
            assert_eq!(fresh.sak_for_system_prompt(), None);
            let resumed = build_memory_injection_plan(&provider, true, DispatchProfile::Full);
            assert_eq!(resumed.shared_knowledge_for_context, None);
        }
    }
}
