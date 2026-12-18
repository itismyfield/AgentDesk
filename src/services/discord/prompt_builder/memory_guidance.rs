//! Memory guidance — the proactive memory prompt block, including the memento
//! scope hint (channel -> workspace/agentId) the model needs to scope its own
//! `context`/`recall`/`remember` calls.

use poise::serenity_prelude::ChannelId;

use super::DispatchProfile;
use super::runtime_guide::{Bindings, Rendered, render_section};
use crate::domain::memory::{MemoryBackendKind, ResolvedMemorySettings};
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::discord::settings::RoleBinding;
use crate::services::memory::{
    UNBOUND_MEMORY_ROLE_ID, resolve_memento_agent_id, resolve_memento_workspace,
    sanitize_memento_workspace_segment,
};

pub(super) fn proactive_memory_guidance(
    memory_settings: Option<&ResolvedMemorySettings>,
    workspace: (&str, bool),
    channel_id: ChannelId,
    role_binding: Option<&RoleBinding>,
    profile: DispatchProfile,
    memento_mcp_available: bool,
    is_claude_harness: bool,
) -> Option<Rendered> {
    let settings = memory_settings?;
    let (current_path, docs) = workspace;
    let memento = settings.backend == MemoryBackendKind::Memento;
    if profile != DispatchProfile::Full || (memento && !memento_mcp_available) {
        return None;
    }

    let mut vm = MemoryScopeVm {
        fallback: !memento && settings.memento_fallback,
        memento,
        claude: is_claude_harness,
        ..Default::default()
    };
    if memento {
        let role_id = role_binding
            .map(|binding| binding.role_id.as_str())
            .unwrap_or(UNBOUND_MEMORY_ROLE_ID);
        vm.group = role_binding
            .and_then(|binding| binding.memory.memory_group.as_deref())
            .or(settings.memory_group.as_deref())
            .map(str::to_owned);
        vm.agent = Some(resolve_memento_agent_id(role_id, channel_id.get()));
        if vm.group.is_none() {
            vm.workspace = Some(resolve_memento_workspace(role_id, channel_id.get(), None));
            vm.project = Some(
                current_path
                    .trim()
                    .split('/')
                    .rev()
                    .find(|segment| !segment.trim().is_empty())
                    .map(sanitize_memento_workspace_segment)
                    .unwrap_or_else(|| "default".to_string()),
            );
        }
        vm.docs = docs;
    }
    vm.render()
}

#[derive(Default)]
struct MemoryScopeVm {
    fallback: bool,
    memento: bool,
    claude: bool,
    docs: bool,
    group: Option<String>,
    agent: Option<String>,
    workspace: Option<String>,
    project: Option<String>,
}

impl MemoryScopeVm {
    fn render(self) -> Option<Rendered> {
        let values = Bindings::default()
            .flag("fallback", self.fallback)
            .flag("memento", self.memento)
            .flag("claude", self.claude)
            .flag("workspace.docs", self.docs)
            .value("memory.group", self.group)
            .value("memory.agent", self.agent)
            .value("memory.workspace", self.workspace)
            .value("memory.project", self.project);
        render_section(PromptSection::Memory, &values)
    }
}

#[cfg(test)]
mod tests {
    use super::super::runtime_guide::template_fixtures::install_prompt_templates;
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
        use crate::services::discord::response_sanitizer::sanitize_hidden_context;
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        install_prompt_templates(root.path());
        let render = |settings: &ResolvedMemorySettings| {
            proactive_memory_guidance(
                Some(settings),
                ("/tmp/agentdesk", false),
                ChannelId::new(1),
                None,
                DispatchProfile::Full,
                settings.backend == MemoryBackendKind::Memento,
                true,
            )
        };
        let settings = file_settings(true);
        let guidance = render(&settings)
            .expect("fallback mode must produce proactive guidance")
            .text;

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
        let input = |text: &str| {
            crate::services::tui_prompt_dedupe::extract_codex_rollout_user_prompt(
                &serde_json::json!({
                    "payload": { "type": "message", "role": "user", "content": text }
                }),
            )
        };
        let check = |text: &str| {
            assert!(input(text).is_none());
            let answer = "- 실제 답변\n\n[ordinary] is a user sentence";
            assert_eq!(
                sanitize_hidden_context(&format!("{text}\n\n{answer}")),
                answer
            );
            for fence in ["```", "~~~"] {
                let quoted = format!("{fence}text\n{text}\n{fence}");
                assert_eq!(sanitize_hidden_context(&quoted), quoted);
                assert_eq!(input(&quoted).as_deref(), Some(quoted.as_str()));
            }
        };
        check(&guidance);
        check(&render(&file_settings(false)).unwrap().text);
        check(
            &render(&ResolvedMemorySettings {
                backend: MemoryBackendKind::Memento,
                ..Default::default()
            })
            .unwrap()
            .text,
        );
        check("[Proactive Memory Guidance — Fallback Mode]\nlegacy fallback");
        check("[Proactive Memory Guidance]\nlegacy");
        let ordinary = "[Proactive Memory Guidance] is a heading.";
        assert_eq!(sanitize_hidden_context(ordinary), ordinary);
        assert_eq!(input(ordinary).as_deref(), Some(ordinary));
        let config = crate::runtime_layout::config_dir(root.path());
        std::fs::create_dir_all(&config).unwrap();
        let file = config.join("proactive-memory-guidance.md");
        std::fs::write(
            &file,
            "[다른 제목]\n\n첫 문단\n\n{{#if fallback}}보류{{/if}}",
        )
        .unwrap();
        let changed = render(&settings).unwrap();
        assert!(changed.text.contains("[다른 제목]\n\n첫 문단\n\n보류"));
        assert_eq!(
            changed.visibility,
            crate::db::prompt_manifests::PromptContentVisibility::UserDerived
        );
        check(&changed.text);
        std::fs::write(file, "{{#if memento}}{{unknown}}{{/if}}").unwrap();
        assert!(render(&settings).is_none());
    }

    #[test]
    fn non_full_file_profile_suppresses_guidance() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        install_prompt_templates(root.path());
        // File/fallback guidance stays gated to Full; only an available
        // Memento backend needs the cross-profile automatic-recall override.
        let settings = file_settings(true);
        assert!(
            proactive_memory_guidance(
                Some(&settings),
                ("/tmp/agentdesk", false),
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
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        install_prompt_templates(root.path());
        let settings = ResolvedMemorySettings {
            backend: MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        };
        let guidance = proactive_memory_guidance(
            Some(&settings),
            ("/tmp/family-counsel", false),
            ChannelId::new(1),
            None,
            DispatchProfile::Full,
            true,
            true,
        )
        .unwrap()
        .text;
        assert!(guidance.contains("personal or family facts"));
        assert!(guidance.contains("user preferences"));
        assert!(guidance.contains("previously unstored knowledge"));
        assert!(guidance.contains("Amend existing facts for corrections"));
        assert!(guidance.contains("store nothing when there is no new knowledge"));
        assert!(guidance.contains("Do not copy canonical configuration or policy text"));
        assert!(!guidance.contains("only for confirmed decisions, root causes, or config changes"));
    }
}
