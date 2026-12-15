//! Read the foreground list of the stored pane on the same server.
use super::{ForegroundProcesses, HerdrTarget, Reads, contract, pane_probe};

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self) -> Option<bool> {
        self.recorded_foreground_idle(true)
    }

    pub fn expiry_foreground_idle(&self) -> Option<bool> {
        self.recorded_foreground_idle(false)
    }

    fn recorded_foreground_idle(&self, unreported_permits: bool) -> Option<bool> {
        let pane = &self.0;
        let expected = pane.expected.as_ref()?;
        let witness = pane.transport.server_witness().ok()?;
        let reads = Reads {
            transport: pane.transport.as_ref(),
            next_id: &pane.next_id,
            pane: &pane.pane,
        };
        let (processes, answered) = reads.processes();
        let (root, foreground) = processes.ok()?;
        if answered.ok().as_ref() != Some(&witness)
            || root != Some(expected.root.pid)
            || [&expected.root, &expected.provider_process]
                .into_iter()
                .any(|stamp| {
                    pane_probe::recorded_process(pane.os.as_ref(), stamp)
                        != pane_probe::RecordedProcess::ExactAlive
                })
            || pane.os.parent(expected.provider_process.pid) != Ok(expected.root.pid)
        {
            return None;
        }
        foreground_idle(
            foreground,
            expected.root.pid,
            expected.provider_process.pid,
            unreported_permits,
        )
    }

    pub fn idle_cleanup_proven(
        &self,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        minimum_idle_minutes: u64,
    ) -> bool {
        use crate::services::{
            agent_protocol::RuntimeHandoffKind,
            claude_tui::activity,
            codex_tui::readiness,
            platform::tmux::PaneLiveness,
            provider::ProviderKind,
            tui_prompt_dedupe::{binding_context, runtime_binding_for_tmux_session},
            tui_turn_state,
        };
        let owner = &record.owner;
        let session = &owner.logical_key;
        let nonce = self.execution_nonce();
        let nonce_matches = || {
            matches!(binding_context::observe_spawn_nonce_marker(session),
                binding_context::SpawnNonceMarker::Known(marked) if marked == nonce)
        };
        if nonce != record.execution_nonce || !nonce_matches() {
            return false;
        }
        let (Some(provider), Ok(context), Some(binding)) = (
            ProviderKind::from_str(&owner.provider),
            binding_context::execution_context(&owner.provider, nonce),
            runtime_binding_for_tmux_session(session),
        ) else {
            return false;
        };
        let path = std::path::Path::new(binding.relay_output_path());
        let Some(last) = tui_turn_state::latest_provider_record_unix_nanos(&provider, path) else {
            return false;
        };
        let now = chrono::Utc::now();
        if context.tmux_session != *session
            || context.owner_runtime_root != owner.runtime_root
            || context
                .channel_id
                .is_none_or(|channel| channel.to_string() != owner.channel_id)
            || last <= 0
            || last < context.created_at.timestamp_nanos_opt().unwrap_or(i64::MAX)
            || now
                .signed_duration_since(chrono::DateTime::from_timestamp_nanos(last))
                .num_minutes()
                < i64::try_from(minimum_idle_minutes).unwrap_or(i64::MAX)
            || self.expiry_foreground_idle() != Some(true)
        {
            return false;
        }
        let call = self
            .0
            .call(contract::capture_ansi_request(self.pane_id(), 0));
        let Ok(witness) = self.0.transport.server_witness() else {
            return false;
        };
        let (outcome, answered) = self.0.transport.call(&call);
        if answered.as_ref() != Ok(&witness) {
            return false;
        }
        let Ok(capture) = contract::capture_result(&call, outcome, self.pane_id()) else {
            return false;
        };
        let idle = match (&provider, binding.runtime_kind) {
            (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui) => {
                let snapshot = activity::observe(session);
                snapshot.foreground == activity::Foreground::Idle
                    && snapshot.background == activity::Background::Clear
                    && claude_composer_idle(&capture)
                    && snapshot.current()
            }
            (ProviderKind::Codex, RuntimeHandoffKind::CodexTui) => {
                let pane = readiness::Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(nonce.to_owned()),
                    floor: Some(context.created_at),
                    source: path.into(),
                    children: &|| activity::processes::Descendants::Unknown,
                };
                codex_composer_idle(&capture)
                    && matches!(readiness::decide(pane, now), readiness::Verdict::Idle(_))
            }
            _ => false,
        };
        idle && self.0.transport.server_witness().as_ref() == Ok(&witness)
            && nonce_matches()
            && runtime_binding_for_tmux_session(session).as_ref() == Some(&binding)
            && tui_turn_state::latest_provider_record_unix_nanos(&provider, path) == Some(last)
    }
}

fn claude_composer_idle(capture: &str) -> bool {
    use crate::services::{claude_tui, tmux_common};
    let plain = crate::services::tui_input::ansi::strip_ansi_escape_sequences(capture);
    claude_tui::readiness::empty_draft(capture)
        && !tmux_common::tmux_capture_indicates_claude_tui_busy(&plain)
        && !tmux_common::tmux_capture_indicates_claude_tui_interactive_modal(&plain)
        && !tmux_common::tmux_capture_indicates_claude_tui_background_agent_pending(&plain)
        && !plain
            .lines()
            .rev()
            .take_while(|line| !line.trim_start().starts_with('❯'))
            .any(|line| {
                let lower = line.to_ascii_lowercase();
                [
                    "esc to interrupt",
                    " shell",
                    " monitor",
                    " local agent",
                    " background task",
                    "↓ to manage",
                ]
                .into_iter()
                .any(|hint| lower.contains(hint))
            })
}

fn codex_composer_idle(capture: &str) -> bool {
    use crate::services::codex_tui::{busy_inject::screen, input};
    let observed = screen::read(capture);
    if observed.modal
        || observed.queued
        || observed.attachments
        || observed.composer != screen::Composer::Empty
        || screen::delivery_veto(capture).is_some()
    {
        return false;
    }
    let plain = input::strip_ansi_escape_sequences(capture);
    !input::pane_has_codex_active_turn_in_pane(&plain)
        && !plain
            .lines()
            .rev()
            .take_while(|line| !line.starts_with('›'))
            .any(|line| line.contains("← for agents"))
}

fn foreground_idle(
    foreground: ForegroundProcesses,
    root: u32,
    provider: u32,
    unreported_permits: bool,
) -> Option<bool> {
    match foreground {
        ForegroundProcesses::Listed(pids) if pids.contains(&provider) => {
            Some(pids.iter().all(|&pid| pid == root || pid == provider))
        }
        ForegroundProcesses::Unreported if unreported_permits => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiration_needs_a_reported_idle_process_list() {
        let observe = |pids| foreground_idle(ForegroundProcesses::Listed(pids), 1, 2, false);
        assert_eq!(observe(vec![1, 2]), Some(true));
        assert_eq!(observe(vec![1, 2, 3]), Some(false));
        assert_eq!(observe(vec![1]), None);
        assert_eq!(
            foreground_idle(ForegroundProcesses::Unreported, 1, 2, false),
            None
        );
        assert_eq!(
            foreground_idle(ForegroundProcesses::Unreported, 1, 2, true),
            Some(true)
        );
    }
}
