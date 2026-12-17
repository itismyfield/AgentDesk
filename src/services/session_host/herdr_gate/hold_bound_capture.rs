//! Read the foreground list of the stored pane on the same server.
use super::{
    ForegroundProcesses, HerdrTarget, HostedExecution, Reads, ServerWitness, contract, pane_probe,
};
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    claude_tui::activity,
    codex_tui::readiness,
    platform::tmux::PaneLiveness,
    provider::ProviderKind,
    tui_prompt_dedupe::{TuiRuntimeBinding, binding_context, runtime_binding_for_tmux_session},
    tui_turn_state,
};

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum IdleCleanupRefusal {
        ExecutionNonce => "execution_nonce_mismatch",
        NonceMarker => "nonce_marker_unverified",
        Provider => "provider_unknown",
        Context => "context_unavailable",
        Binding => "binding_unavailable",
        Record => "record_time_unavailable",
        Witness => "witness_unavailable",
        Session => "context_session_mismatch",
        Root => "context_root_mismatch",
        Channel => "context_channel_unverified",
        InvalidTime => "record_time_invalid",
        BeforeLaunch => "record_before_launch",
        TooRecent => "idle_threshold_not_met",
        ForegroundUnknown => "foreground_unverified",
        ForegroundBusy => "foreground_extra_process",
        RuntimeKind => "provider_binding_mismatch",
        CaptureWitness => "capture_witness_unverified",
        Capture => "capture_unavailable",
        ClaudeForegroundUnknown => "claude_foreground_unknown",
        ClaudeForegroundBusy => "claude_foreground_busy",
        ClaudeBackgroundUnknown => "claude_background_unknown",
        ClaudeChildPending => "claude_child_pending",
        ClaudeComposer => "claude_empty_draft_unproven",
        ClaudeBusy => "claude_busy",
        ClaudeModal => "claude_modal",
        ClaudeAgent => "claude_agent_pending",
        ClaudeActivity => "claude_activity_indicator",
        ClaudeSnapshot => "claude_snapshot_stale",
        CodexModal => "codex_modal",
        CodexQueued => "codex_queued",
        CodexAttachments => "codex_attachments",
        CodexDraft => "codex_draft",
        CodexUnread => "codex_composer_unread",
        CodexVeto => "codex_delivery_veto",
        CodexActiveTurn => "codex_active_turn",
        CodexAgent => "codex_agent_indicator",
        CodexBusy => "codex_rollout_busy",
        CodexUnknown => "codex_rollout_unknown",
        CodexGone => "codex_gone",
        RecheckWitness => "witness_recheck_failed",
        RecheckNonce => "nonce_recheck_failed",
        RecheckBinding => "binding_recheck_failed",
        RecheckRecordUnavailable => "record_time_recheck_unavailable",
        RecheckRecordAdvanced => "record_time_recheck_advanced",
        RecheckRecordRegressed => "record_time_recheck_regressed",
    }
    pub fn as_str(self) -> &'static str
);

use IdleCleanupRefusal::*;

fn require(proven: bool, why: IdleCleanupRefusal) -> Result<(), IdleCleanupRefusal> {
    proven.then_some(()).ok_or(why)
}

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self, require_report: bool) -> Option<bool> {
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
            !require_report,
        )
    }

    pub fn closed_episode_process_idle(&self, record: &HostedExecution) -> bool {
        self.idle_execution(record, None).is_ok()
    }

    pub fn idle_cleanup_proven(
        &self,
        record: &HostedExecution,
        minimum_idle_minutes: u64,
    ) -> Result<(), IdleCleanupRefusal> {
        self.idle_execution(record, Some(minimum_idle_minutes))
    }

    fn idle_execution(
        &self,
        record: &HostedExecution,
        cleanup_after: Option<u64>,
    ) -> Result<(), IdleCleanupRefusal> {
        let owner = &record.owner;
        let session = &owner.logical_key;
        let nonce = self.execution_nonce();
        let nonce_matches = || {
            matches!(binding_context::observe_spawn_nonce_marker(session),
                binding_context::SpawnNonceMarker::Known(marked) if marked == nonce)
        };
        require(nonce == record.execution_nonce, ExecutionNonce)?;
        require(nonce_matches(), NonceMarker)?;
        let read_binding = || runtime_binding_for_tmux_session(session);
        let (provider, context, binding) = (
            ProviderKind::from_str(&owner.provider),
            binding_context::execution_context(&owner.provider, nonce),
            read_binding(),
        );
        let provider = provider.ok_or(Provider)?;
        let context = context.map_err(|_| Context)?;
        let binding = binding.ok_or(Binding)?;
        let path = std::path::Path::new(binding.relay_output_path());
        let latest = || tui_turn_state::latest_provider_record_unix_nanos(&provider, path);
        let last = latest().ok_or(Record)?;
        let now = chrono::Utc::now();
        let server = || self.0.transport.server_witness();
        let witness = server().map_err(|_| Witness)?;
        require(context.tmux_session == *session, Session)?;
        require(context.owner_runtime_root == owner.runtime_root, Root)?;
        let channel = context.channel_id.map(|id| id.to_string());
        require(channel.as_ref() == Some(&owner.channel_id), Channel)?;
        require(last > 0, InvalidTime)?;
        let floor = context.created_at.timestamp_nanos_opt().unwrap_or(i64::MAX);
        require(last >= floor, BeforeLaunch)?;
        let age = now
            .signed_duration_since(chrono::DateTime::from_timestamp_nanos(last))
            .num_minutes();
        let minutes = i64::try_from(cleanup_after.unwrap_or(0)).unwrap_or(i64::MAX);
        require(age >= minutes, TooRecent)?;
        let idle = self
            .hold_bound_foreground_idle(true)
            .ok_or(ForegroundUnknown)?;
        require(idle, ForegroundBusy)?;
        match cleanup_after {
            None => require(
                provider == ProviderKind::Claude
                    && binding.runtime_kind == RuntimeHandoffKind::ClaudeTui,
                RuntimeKind,
            )?,
            Some(_) => self.cleanup_screen_idle(&provider, &binding, &context, &witness, now)?,
        }
        require(server().as_ref() == Ok(&witness), RecheckWitness)?;
        require(nonce_matches(), RecheckNonce)?;
        let current = read_binding();
        require(current.as_ref() == Some(&binding), RecheckBinding)?;
        match latest() {
            Some(observed) if observed == last => Ok(()),
            Some(observed) if observed > last => Err(RecheckRecordAdvanced),
            Some(_) => Err(RecheckRecordRegressed),
            None => Err(RecheckRecordUnavailable),
        }
    }

    fn cleanup_screen_idle(
        &self,
        provider: &ProviderKind,
        binding: &TuiRuntimeBinding,
        context: &binding_context::BindingContext,
        witness: &ServerWitness,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), IdleCleanupRefusal> {
        let call = self
            .0
            .call(contract::capture_ansi_request(self.pane_id(), 0));
        let (outcome, answered) = self.0.transport.call(&call);
        require(answered.as_ref() == Ok(witness), CaptureWitness)?;
        let capture =
            contract::capture_result(&call, outcome, self.pane_id()).map_err(|_| Capture)?;
        match (provider, binding.runtime_kind) {
            (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui) => {
                let snapshot = activity::observe(&context.tmux_session);
                match snapshot.foreground {
                    activity::Foreground::Idle => {}
                    activity::Foreground::Unknown => return Err(ClaudeForegroundUnknown),
                    _ => return Err(ClaudeForegroundBusy),
                }
                match snapshot.background {
                    activity::Background::Clear => {}
                    activity::Background::Unknown => return Err(ClaudeBackgroundUnknown),
                    activity::Background::ChildPending => return Err(ClaudeChildPending),
                }
                claude_composer_idle(&capture)?;
                require(snapshot.current(), ClaudeSnapshot)
            }
            (ProviderKind::Codex, RuntimeHandoffKind::CodexTui) => {
                let pane = readiness::Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(self.execution_nonce().to_owned()),
                    floor: Some(context.created_at),
                    source: binding.relay_output_path().into(),
                    children: &|| activity::processes::Descendants::Unknown,
                };
                codex_composer_idle(&capture)?;
                match readiness::decide(pane, now) {
                    readiness::Verdict::Idle(_) => Ok(()),
                    readiness::Verdict::Busy(_) => Err(CodexBusy),
                    readiness::Verdict::Unknown(_) => Err(CodexUnknown),
                    readiness::Verdict::Gone => Err(CodexGone),
                }
            }
            _ => Err(RuntimeKind),
        }
    }
}

fn claude_composer_idle(capture: &str) -> Result<(), IdleCleanupRefusal> {
    use crate::services::{claude_tui, tmux_common};
    let plain = crate::services::tui_input::ansi::strip_ansi_escape_sequences(capture);
    require(claude_tui::readiness::empty_draft(capture), ClaudeComposer)?;
    require(
        !tmux_common::tmux_capture_indicates_claude_tui_busy(&plain),
        ClaudeBusy,
    )?;
    require(
        !tmux_common::tmux_capture_indicates_claude_tui_interactive_modal(&plain),
        ClaudeModal,
    )?;
    require(
        !tmux_common::tmux_capture_indicates_claude_tui_background_agent_pending(&plain),
        ClaudeAgent,
    )?;
    let activity = plain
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
        });
    require(!activity, ClaudeActivity)
}

fn codex_composer_idle(capture: &str) -> Result<(), IdleCleanupRefusal> {
    use crate::services::codex_tui::{busy_inject::screen, input};
    let observed = screen::read(capture);
    require(!observed.modal, CodexModal)?;
    require(!observed.queued, CodexQueued)?;
    require(!observed.attachments, CodexAttachments)?;
    match observed.composer {
        screen::Composer::Empty => {}
        screen::Composer::Text(_) => return Err(CodexDraft),
        screen::Composer::Unread => return Err(CodexUnread),
    }
    require(screen::delivery_veto(capture).is_none(), CodexVeto)?;
    let plain = input::strip_ansi_escape_sequences(capture);
    require(
        !input::pane_has_codex_active_turn_in_pane(&plain),
        CodexActiveTurn,
    )?;
    let agent = plain
        .lines()
        .rev()
        .take_while(|line| !line.starts_with('›'))
        .any(|line| line.contains("← for agents"));
    require(!agent, CodexAgent)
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use chrono::Duration;

    use super::{ForegroundProcesses, foreground_idle};
    use crate::services::session_host::herdr_registry;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRequest, HerdrRig, IDLE_CODEX, codex_turn_event,
    };

    #[test]
    fn rollout_changed_after_the_screen_check_names_activity_apart_from_lost_evidence() {
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let idle = rig.idle_codex();
        let target = herdr_registry::registry().target(&idle.row).unwrap();
        let ended = std::fs::read_to_string(&idle.rollout).unwrap();
        let started = codex_turn_event("task_started", idle.ended + Duration::seconds(1));
        let earlier = codex_turn_event("task_complete", idle.ended - Duration::seconds(5));
        rig.show_text(IDLE_CODEX);
        let captured = Arc::new(AtomicBool::new(false));
        let read = captured.clone();
        rig.on_reply(move |call| {
            if matches!(call.request, HerdrRequest::PaneRead { .. }) {
                read.store(true, Ordering::SeqCst);
            }
        });
        let refused = |rollout: Option<String>| {
            std::fs::write(&idle.rollout, &ended).unwrap();
            let (captured, path) = (captured.clone(), idle.rollout.clone());
            rig.on_witness(move || {
                if captured.swap(false, Ordering::SeqCst) {
                    match &rollout {
                        Some(text) => std::fs::write(&path, text).unwrap(),
                        None => std::fs::remove_file(&path).unwrap(),
                    }
                }
            });
            let proven = target.idle_cleanup_proven(&idle.row, 360);
            proven.err().map(|why| why.as_str())
        };
        assert_eq!(
            [
                refused(Some(ended.clone())),
                refused(Some(format!("{ended}{started}"))),
                refused(None),
                refused(Some(earlier)),
            ],
            [
                None,
                Some("record_time_recheck_advanced"),
                Some("record_time_recheck_unavailable"),
                Some("record_time_recheck_regressed"),
            ]
        );
    }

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
