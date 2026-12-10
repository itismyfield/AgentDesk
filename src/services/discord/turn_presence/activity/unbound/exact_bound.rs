use std::path::Path;
use std::sync::Arc;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::{SharedData, inflight};
use crate::services::platform::tmux::PaneLiveness;
use crate::services::provider::ProviderKind;
use crate::services::session_host::thread_host::{Execution, current_execution_cached};
use crate::services::tmux_common::with_tmux_source_authority;
use crate::services::tmux_diagnostics::probe_tmux_session_pane_liveness;
use crate::services::tui_prompt_dedupe as dedupe;
use poise::serenity_prelude::ChannelId;

pub(in crate::services::discord) struct LocalCodexSource {
    shared: Arc<SharedData>,
    channel: ChannelId,
    pub(in crate::services::discord) session: String,
    session_id: String,
    output_path: String,
}

pub async fn codex_wake_source(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    session: &str,
) -> Option<String> {
    let source = LocalCodexSource::admitted(shared, channel).await?;
    (source.session == session).then_some(source.output_path)
}

impl LocalCodexSource {
    pub(in crate::services::discord) async fn admitted(
        shared: &Arc<SharedData>,
        channel: ChannelId,
    ) -> Option<Self> {
        let owners = shared.tmux_watchers.authoritative_session_bindings(channel);
        let [owner] = owners.as_slice() else {
            return None;
        };
        let session = &owner.tmux_session_name;
        if probe_tmux_session_pane_liveness(session).await != PaneLiveness::Live {
            return None;
        }
        let (session_id, output_path) = Self::identity(shared, channel, session)?;
        Some(Self {
            shared: shared.clone(),
            channel,
            session: session.clone(),
            session_id,
            output_path,
        })
    }

    fn identity(
        shared: &SharedData,
        channel: ChannelId,
        session: &str,
    ) -> Option<(String, String)> {
        if !matches!(current_execution_cached(channel.get()), Execution::Tmux)
            || !crate::services::tui_o::turn_mode::transcript_turns(channel.get())
            || !matches!(
                inflight::load_inflight_state_read_only_result(&ProviderKind::Codex, channel.get()),
                Ok(None)
            )
        {
            return None;
        }
        with_tmux_source_authority(session, |authority| {
            let owners = shared.tmux_watchers.authoritative_session_bindings(channel);
            if !matches!(owners.as_slice(), [owner] if owner.tmux_session_name == session)
                || dedupe::owner_channel_for_tmux_session(session) != Some(channel.get())
                || !dedupe::codex_verified_requires_proof_under_source_authority(authority)
            {
                return None;
            }
            let binding =
                dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)?;
            (binding.runtime_kind == RuntimeHandoffKind::CodexTui)
                .then_some((binding.session_id?, binding.output_path))
        })
    }

    pub(in crate::services::discord::turn_presence::activity) fn current(&self) -> bool {
        Self::identity(&self.shared, self.channel, &self.session)
            .is_some_and(|(id, path)| id == self.session_id && path == self.output_path)
    }

    pub(in crate::services::discord::turn_presence::activity) fn matches_read(
        &self,
        path: Option<&str>,
    ) -> bool {
        self.current()
            && path.is_some_and(|path| {
                crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                    Path::new(path),
                    Path::new(&self.output_path),
                )
            })
    }
}
