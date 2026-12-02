//! Memory guidance — the proactive memory prompt block, including the memento
//! scope hint (channel -> workspace/agentId) the model needs to scope its own
//! `context`/`recall`/`remember` calls.

use poise::serenity_prelude::ChannelId;

use super::DispatchProfile;
use crate::domain::memory::{MemoryBackendKind, ResolvedMemorySettings};
use crate::services::discord::settings::RoleBinding;
use crate::services::memory::{
    UNBOUND_MEMORY_ROLE_ID, resolve_memento_agent_id, resolve_memento_workspace,
    sanitize_memento_workspace_segment,
};

pub(super) fn proactive_memory_guidance(
    memory_settings: Option<&ResolvedMemorySettings>,
    current_path: &str,
    channel_id: ChannelId,
    role_binding: Option<&RoleBinding>,
    profile: DispatchProfile,
    memento_mcp_available: bool,
    is_claude_harness: bool,
) -> Option<String> {
    proactive_memory_guidance_with(
        memory_settings,
        current_path,
        channel_id,
        role_binding,
        profile,
        memento_mcp_available,
        is_claude_harness,
        |p| std::path::Path::new(p).exists(),
    )
}

/// Filesystem-injectable seam for [`proactive_memory_guidance`] so the
/// workspace-aware gate on the repo-relative `docs/memory-scope.md` reference
/// (#4314) can be tested deterministically. The `exists` closure decides
/// whether the current workspace is an AgentDesk checkout; everything else
/// (scope hints, the always-on `tool_feedback` contract) is unchanged.
#[allow(clippy::too_many_arguments)]
pub(super) fn proactive_memory_guidance_with(
    memory_settings: Option<&ResolvedMemorySettings>,
    current_path: &str,
    channel_id: ChannelId,
    role_binding: Option<&RoleBinding>,
    profile: DispatchProfile,
    memento_mcp_available: bool,
    is_claude_harness: bool,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    let settings = memory_settings?;
    if profile != DispatchProfile::Full {
        return None;
    }

    // Fallback mode: memento is the configured backend but is degraded, so
    // memory silently ran on the local file store. This is NOT a deliberate
    // file backend — authoritative writes must be held, not committed to the
    // degraded store. Guidance branches on the CAUSE (memento_fallback), not on
    // the resulting `File` backend alone.
    if settings.backend == MemoryBackendKind::File && settings.memento_fallback {
        return Some(String::from(
            "\n\n[Proactive Memory Guidance — Fallback Mode]\n\
             memento is configured but unreachable; memory has degraded to the local fallback. \
             Use `/api/memory/recall` for explicit past-context/error/config lookups. \
             HOLD permanent writes: do NOT commit confirmed decisions, root causes, or config \
             changes to the degraded store — record them with `remember` once memento recovers.",
        ));
    }

    let (backend_name, read_tool, write_tool, extra_note) = match settings.backend {
        MemoryBackendKind::File => (
            "local",
            "`/api/memory/recall`",
            "`/api/memory/remember`",
            String::new(),
        ),
        MemoryBackendKind::Memento if !memento_mcp_available => return None,
        MemoryBackendKind::Memento => {
            let deferred_tool_instruction = if is_claude_harness {
                " If the tool is deferred, load it first via ToolSearch `select:mcp__memento__tool_feedback`."
            } else {
                ""
            };
            let role_id = role_binding
                .map(|binding| binding.role_id.as_str())
                .unwrap_or(UNBOUND_MEMORY_ROLE_ID);
            let workspace_scope = current_path
                .trim()
                .split('/')
                .rev()
                .find(|segment| !segment.trim().is_empty())
                .map(sanitize_memento_workspace_segment)
                .unwrap_or_else(|| "default".to_string());
            let agent_workspace = resolve_memento_workspace(role_id, channel_id.get(), None);
            let scope_hint = if let Some(group) = role_binding
                .and_then(|binding| binding.memory.memory_group.as_deref())
                .or(settings.memory_group.as_deref())
            {
                format!(
                    "read=`workspace={group}, agentId={agent_id}`; default write (private)=`workspace={group}, agentId={agent_id}`; group shared=`workspace={group}, agentId=default`; global=`agentId=default` (omit workspace).",
                    agent_id = resolve_memento_agent_id(role_id, channel_id.get())
                )
            } else {
                format!(
                    "project=`workspace={workspace_scope}, agentId=default`; agent-private=`workspace={agent_workspace}, agentId={agent_id}`.",
                    agent_id = resolve_memento_agent_id(role_id, channel_id.get())
                )
            };
            // #4314: `docs/memory-scope.md` is an AgentDesk repo-relative path.
            // Only reference it when the agent's workspace actually is an
            // AgentDesk checkout — otherwise it points at a nonexistent file.
            let memory_policy_line = if super::layer_rendering::workspace_has_agentdesk_docs_with(
                current_path,
                &exists,
            ) {
                "\n- full memory policy: `docs/memory-scope.md` (read before broad cleanup or scope changes). \
                 For calls with a `workspace` field, use `workspace=agentdesk` when targeting the AgentDesk workspace. \
                 Follow the scope hints. Omit `workspace` for global writes. Never use `AgentDesk` as `workspace` or `agentId`."
            } else {
                ""
            };
            (
                "memento",
                "`recall` MCP tool",
                "`remember` MCP tool",
                format!(
                    "\n- scope hints: {scope_hint}{memory_policy_line}\n\
                     - feedback contract: in the same turn you use `recall`/`context` results, call `mcp__memento__tool_feedback` once (required: `tool_name`, `relevant`, `sufficient`; when the response carries `_meta.searchEventId`, also pass it as `search_event_id` — recommended).{deferred_tool_instruction}"
                ),
            )
        }
    };

    let write_rule = match settings.backend {
        MemoryBackendKind::Memento => {
            "only for confirmed, previously unstored knowledge, including user preferences, personal or family facts, decision rationale, and reusable lessons. Amend existing facts for corrections; store nothing when there is no new knowledge. Do not copy canonical configuration or policy text"
        }
        MemoryBackendKind::File => "only for confirmed decisions, root causes, or config changes",
    };
    Some(format!(
        "\n\n[Proactive Memory Guidance]\n\
         `{backend_name}` memory is available. Use {read_tool} for explicit past-context/error/config lookups; use {write_tool} {write_rule}.{extra_note}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_settings(memento_fallback: bool) -> ResolvedMemorySettings {
        ResolvedMemorySettings {
            backend: MemoryBackendKind::File,
            memento_fallback,
            ..ResolvedMemorySettings::default()
        }
    }

    #[test]
    fn memento_fallback_yields_hold_permanent_writes_guidance() {
        // #4316 (b): memento configured but degraded → File. Guidance must flag
        // FALLBACK mode and instruct holding permanent/authoritative writes
        // rather than committing them to the degraded store.
        let settings = file_settings(true);
        let guidance = proactive_memory_guidance(
            Some(&settings),
            "/tmp/agentdesk",
            ChannelId::new(1),
            None,
            DispatchProfile::Full,
            false,
            true,
        )
        .expect("fallback mode must produce proactive guidance");

        assert!(guidance.contains("[Proactive Memory Guidance — Fallback Mode]"));
        assert!(guidance.contains("memento is configured but unreachable"));
        assert!(guidance.contains("`/api/memory/recall`"));
        assert!(!guidance.contains("memory-read"));
        // Core semantics: hold permanent writes; record after memento recovers.
        assert!(
            guidance.contains("HOLD permanent writes"),
            "fallback guidance must instruct holding permanent writes, got: {guidance}"
        );
        assert!(guidance.contains("once memento recovers"));
        // Must not read like the deliberate-file backend guidance.
        assert!(!guidance.contains("`local` memory is available"));
    }

    #[test]
    fn non_full_file_profile_suppresses_guidance() {
        // File/fallback guidance stays gated to Full; only an available
        // Memento backend needs the cross-profile automatic-recall override.
        let settings = file_settings(true);
        assert!(
            proactive_memory_guidance(
                Some(&settings),
                "/tmp/agentdesk",
                ChannelId::new(1),
                None,
                DispatchProfile::ReviewLite,
                false,
                true,
            )
            .is_none()
        );
    }

    #[test]
    fn family_memento_guidance_preserves_confirmed_facts_without_repeated_writes() {
        let settings = ResolvedMemorySettings {
            backend: MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        };
        let guidance = proactive_memory_guidance_with(
            Some(&settings),
            "/tmp/family-counsel",
            ChannelId::new(1),
            None,
            DispatchProfile::Full,
            true,
            true,
            |_| false,
        )
        .unwrap();
        assert!(guidance.contains("personal or family facts"));
        assert!(guidance.contains("user preferences"));
        assert!(guidance.contains("previously unstored knowledge"));
        assert!(guidance.contains("Amend existing facts for corrections"));
        assert!(guidance.contains("store nothing when there is no new knowledge"));
        assert!(guidance.contains("Do not copy canonical configuration or policy text"));
        assert!(!guidance.contains("only for confirmed decisions, root causes, or config changes"));
    }

}
