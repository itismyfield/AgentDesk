pub(super) struct SourceIncarnation {
    source: Option<(
        String,
        Option<String>,
        crate::services::cluster::stream_relay::SourceFileIdentity,
    )>,
    spawn: crate::services::tui_prompt_dedupe::binding_context::SpawnNonceMarker,
    generation: i64,
}

impl SourceIncarnation {
    pub(super) fn capture(session: &str) -> Self {
        use crate::services::cluster::stream_relay::SourceFileIdentity;
        let source = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
            .map(|binding| {
                let identity = std::fs::File::open(&binding.output_path)
                    .map(|file| SourceFileIdentity::from_open_file(&file))
                    .unwrap_or(SourceFileIdentity::Unavailable);
                (binding.output_path, binding.session_id, identity)
            });
        Self {
            source,
            spawn: crate::services::tui_prompt_dedupe::binding_context::observe_spawn_nonce_marker(
                session,
            ),
            generation: tmux_generation_file_mtime_ns(session),
        }
    }

    pub(super) fn matches(&self, session: &str) -> bool {
        use crate::services::tui_prompt_dedupe::binding_context::SpawnNonceMarker;
        let current = Self::capture(session);
        self.spawn != SpawnNonceMarker::Unreadable
            && self.spawn == current.spawn
            && self.source == current.source
            && self.generation == current.generation
    }
}

#[cfg(unix)]
pub fn tmux_generation_file_mtime_ns(tmux_session_name: &str) -> i64 {
    crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(tmux_session_name)
}

#[cfg(not(unix))]
pub fn tmux_generation_file_mtime_ns(_tmux_session_name: &str) -> i64 {
    0
}
