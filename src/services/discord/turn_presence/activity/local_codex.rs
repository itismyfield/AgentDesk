use std::path::Path;
use std::sync::Arc;

use super::{ChannelId, ProviderKind, SharedData};

/// The native source for a watcherless local Codex turn-mode channel.
pub(super) struct LocalCodexSource {
    shared: Arc<SharedData>,
    channel: ChannelId,
    pub(super) session: String,
    source: (String, String),
}

impl LocalCodexSource {
    fn identity(shared: &SharedData, channel: ChannelId) -> Option<(String, (String, String))> {
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::session_host::thread_host::{Execution, current_execution_cached};
        use crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;

        if !matches!(current_execution_cached(channel.get()), Execution::Tmux)
            || !crate::services::tui_o::turn_mode::transcript_turns(channel.get())
            || !matches!(
                crate::services::discord::inflight::load_inflight_state_read_only_result(
                    &ProviderKind::Codex,
                    channel.get(),
                ),
                Ok(None)
            )
        {
            return None;
        }
        let owned = shared.tmux_watchers.authoritative_session_bindings(channel);
        let [owner] = owned.as_slice() else {
            return None;
        };
        let binding = runtime_binding_for_tmux_session(&owner.tmux_session_name)?;
        (binding.runtime_kind == RuntimeHandoffKind::CodexTui).then_some((
            owner.tmux_session_name.clone(),
            (binding.session_id?, binding.output_path),
        ))
    }

    pub(super) fn admitted(shared: &Arc<SharedData>, channel: ChannelId) -> Option<Self> {
        let (session, source) = Self::identity(shared, channel)?;
        Some(Self {
            shared: shared.clone(),
            channel,
            session,
            source,
        })
    }

    pub(super) fn current(&self) -> bool {
        Self::identity(&self.shared, self.channel)
            .is_some_and(|(session, source)| session == self.session && source == self.source)
    }
    pub(super) fn matches_read(&self, path: Option<&str>) -> bool {
        self.current()
            && path.is_some_and(|path| {
                crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                    Path::new(path),
                    Path::new(&self.source.1),
                )
            })
    }
}
