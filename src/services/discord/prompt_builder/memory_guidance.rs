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
