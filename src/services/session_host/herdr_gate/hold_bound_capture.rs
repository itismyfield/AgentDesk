//! Read the foreground list of the stored pane on the same server.
use std::{path::Path, time::SystemTime};

use super::{
    ForegroundProcesses, HerdrTarget, HostedExecution, Reads, ServerWitness, contract, pane_probe,
    provenance,
};
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    claude_tui::activity,
    codex_tui::readiness,
    platform::tmux::PaneLiveness,
    provider::ProviderKind,
    tui_prompt_dedupe::{
        TuiRuntimeBinding, binding_context, binding_events::SourceId,
        runtime_binding_for_tmux_session,
    },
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
        ClaudeBusy => "claude_busy",
        ClaudeModal => "claude_modal",
        ClaudeAgent => "claude_agent_pending",
        ClaudeActivity => "claude_activity_indicator",
        ClaudeSnapshot => "claude_snapshot_stale",
        CodexModal => "codex_modal",
        CodexQueued => "codex_queued",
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

#[derive(PartialEq, Eq)]
struct ResidentProcess {
    pid: u32,
    start: provenance::StartIdentity,
    exec: String,
    argv: Vec<String>,
}

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self) -> Option<bool> {
        self.foreground_idle(false)
    }

    fn foreground(&self, witness: &ServerWitness) -> Option<ForegroundProcesses> {
        let pane = &self.0;
        let expected = pane.expected.as_ref()?;
        let reads = Reads {
            external: false,
            transport: pane.transport.as_ref(),
            next_id: &pane.next_id,
            pane: &pane.pane,
        };
        let (processes, answered) = reads.processes();
        let (root, foreground) = processes.ok()?;
        if answered.as_ref() != Ok(witness)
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
        Some(foreground)
    }

    pub fn foreground_idle(&self, require_list: bool) -> Option<bool> {
        let expected = self.0.expected.as_ref()?;
        let witness = self.0.transport.server_witness().ok()?;
        let (root, provider) = (expected.root.pid, expected.provider_process.pid);
        match self.foreground(&witness)? {
            ForegroundProcesses::Listed(pids) if pids.contains(&provider) => {
                Some(pids.into_iter().all(|pid| pid == root || pid == provider))
            }
            ForegroundProcesses::Unreported if !require_list => Some(true),
            _ => None,
        }
    }

    fn idle_processes(
        &self,
        foreground: ForegroundProcesses,
        resident_before: Option<SystemTime>,
        context: &binding_context::BindingContext,
    ) -> Result<Vec<ResidentProcess>, IdleCleanupRefusal> {
        use crate::services::{
            claude_tui::activity::processes::resident_server_command,
            mcp_config::profile_stdio_commands,
        };

        let pane = &self.0;
        let expected = pane.expected.as_ref().ok_or(ForegroundUnknown)?;
        let root = expected.root.pid;
        let provider = expected.provider_process.pid;
        let ForegroundProcesses::Listed(pids) = foreground else {
            return Err(ForegroundUnknown);
        };
        let mut children = pane.os.descendants(root).map_err(|_| ForegroundUnknown)?;
        if !pids.contains(&provider)
            || pids
                .iter()
                .any(|pid| *pid != root && !children.contains_key(pid))
            || children.remove(&provider) != Some(root)
        {
            return Err(ForegroundUnknown);
        }
        if children.is_empty() {
            return Ok(Vec::new());
        }

        let cutoff = resident_before.ok_or(ForegroundBusy)?;
        if expected.binding_provider != context.provider
            || expected.binding_nonce != self.execution_nonce()
        {
            return Err(ForegroundUnknown);
        }
        let provider_start = pane.os.start(provider).map_err(|_| ForegroundUnknown)?;
        if pane_probe::start_text(provider_start.identity) != expected.provider_process.start {
            return Err(ForegroundUnknown);
        }
        let profile = std::cell::OnceCell::new();
        children
            .into_iter()
            .map(|(pid, parent)| {
                let resident = (|| {
                    if parent != provider || pane.os.parent(pid).ok()? != provider {
                        return None;
                    }
                    let start = pane.os.start(pid).ok()?;
                    let latest_start = match start.identity {
                        provenance::StartIdentity::LinuxTicks(_) => {
                            start.wall_clock.checked_add(pane_probe::START_SLACK)?
                        }
                        provenance::StartIdentity::Darwin { .. } => start.wall_clock,
                    };
                    if start.wall_clock < provider_start.wall_clock || latest_start >= cutoff {
                        return None;
                    }
                    let exec = pane.os.exec_path(pid)?;
                    let argv = pane.os.argv(pid).ok()?;
                    let env = pane.os.environ(pid).ok()?;
                    let mut bindings = env
                        .iter()
                        .filter_map(|entry| entry.strip_prefix("AGENTDESK_BINDING_CONTEXT="));
                    let binding = Path::new(bindings.next()?);
                    if bindings.next().is_some()
                        || binding_context::context_names_execution(
                            &context.provider,
                            &expected.binding_nonce,
                            binding,
                        )
                        .ok()
                        .as_ref()
                            != Some(context)
                    {
                        return None;
                    }
                    if !resident_server_command(Path::new(&exec), &argv) {
                        let (commands, search_path) = profile.get_or_init(|| {
                            let commands = profile_stdio_commands(
                                &context.provider,
                                context.provider_root.as_deref(),
                            );
                            let path = pane.os.environ(provider).ok().and_then(|env| {
                                let mut paths =
                                    env.iter().filter_map(|entry| entry.strip_prefix("PATH="));
                                let path = paths.next()?;
                                paths.next().is_none().then(|| path.to_owned())
                            });
                            (commands, path)
                        });
                        if !commands.iter().any(|command| {
                            command.matches(Path::new(&exec), &argv, search_path.as_deref())
                        }) {
                            return None;
                        }
                    }
                    if pane.os.start(pid).ok()?.identity != start.identity {
                        return None;
                    }
                    Some(ResidentProcess {
                        pid,
                        start: start.identity,
                        exec,
                        argv,
                    })
                })();
                if resident.is_none() {
                    let exec = pane.os.exec_path(pid).unwrap_or_default();
                    let program = Path::new(&exec).file_name();
                    tracing::info!(
                        pid,
                        parent,
                        ?program,
                        "idle cleanup kept by a child process"
                    );
                }
                resident
            })
            .collect::<Option<_>>()
            .ok_or(ForegroundBusy)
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
        let read_pin = || {
            let channel = context
                .channel_id
                .filter(|_| provider == ProviderKind::Claude)?;
            binding_context::current_transcript_pin("claude", session, channel, nonce, |_| None)
                .map(|(_, pin)| pin)
        };
        let pin = read_pin();
        let path = match &pin {
            _ if binding.runtime_kind == RuntimeHandoffKind::CodexTui => {
                Path::new(&binding.output_path)
            }
            Some(pin) => &pin.path,
            None => Path::new(binding.relay_output_path()),
        };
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
        match cleanup_after {
            None => {
                let idle = self.foreground_idle(true).ok_or(ForegroundUnknown)?;
                require(idle, ForegroundBusy)?;
                require(
                    provider == ProviderKind::Claude
                        && binding.runtime_kind == RuntimeHandoffKind::ClaudeTui,
                    RuntimeKind,
                )?;
            }
            Some(_) => {
                let source = (path, pin.as_ref());
                self.cleanup_screen_idle(&provider, &binding, source, &context, &witness, now)?
            }
        }
        require(server().as_ref() == Ok(&witness), RecheckWitness)?;
        require(nonce_matches(), RecheckNonce)?;
        let current = read_binding();
        require(
            current.as_ref() == Some(&binding) && read_pin() == pin,
            RecheckBinding,
        )?;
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
        (path, pin): (&Path, Option<&SourceId>),
        context: &binding_context::BindingContext,
        witness: &ServerWitness,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), IdleCleanupRefusal> {
        let recorded = pin
            .filter(|_| path != Path::new(binding.relay_output_path()))
            .map(|pin| activity::RecordedBinding { context, pin });
        let foreground = self.foreground(witness).ok_or(ForegroundUnknown)?;
        let (claude, resident_before) = match (provider, binding.runtime_kind) {
            (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui) => {
                let snapshot = match &recorded {
                    Some(recorded) => {
                        activity::recorded(recorded).ok_or(ClaudeForegroundUnknown)?
                    }
                    None => activity::observe(&context.tmux_session),
                };
                match snapshot.expiry_foreground() {
                    activity::Foreground::Idle => {}
                    activity::Foreground::Unknown => return Err(ClaudeForegroundUnknown),
                    _ => return Err(ClaudeForegroundBusy),
                }
                match snapshot.background {
                    activity::Background::Clear => {}
                    activity::Background::Unknown => return Err(ClaudeBackgroundUnknown),
                    activity::Background::ChildPending => return Err(ClaudeChildPending),
                }
                let started = snapshot
                    .idle_turn_started_at(path, self.execution_nonce())
                    .ok_or(ClaudeSnapshot)?;
                (Some(snapshot), Some(SystemTime::from(started)))
            }
            (ProviderKind::Codex, RuntimeHandoffKind::CodexTui) => {
                let pane = readiness::Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(self.execution_nonce().to_owned()),
                    floor: Some(context.created_at),
                    source: path.into(),
                    children: &|| activity::processes::Descendants::Unknown,
                };
                match readiness::decide(pane, now) {
                    readiness::Verdict::Idle(proof) => {
                        (None, proof.resident_before().map(SystemTime::from))
                    }
                    readiness::Verdict::Busy(_) => return Err(CodexBusy),
                    readiness::Verdict::Unknown(_) => return Err(CodexUnknown),
                    readiness::Verdict::Gone => return Err(CodexGone),
                }
            }
            _ => return Err(RuntimeKind),
        };
        let processes = self.idle_processes(foreground, resident_before, context)?;
        let call = self
            .0
            .call(contract::capture_ansi_request(self.pane_id(), 0));
        let (outcome, answered) = self.0.transport.call(&call);
        require(answered.as_ref() == Ok(witness), CaptureWitness)?;
        let capture =
            contract::capture_result(&call, outcome, self.pane_id()).map_err(|_| Capture)?;
        if claude.is_some() {
            claude_composer_idle(&capture)?;
        } else {
            codex_composer_idle(&capture)?;
            require(
                readiness::cleanup_agents_clear(path, context.created_at),
                CodexAgent,
            )?;
        }
        let foreground = self.foreground(witness).ok_or(ForegroundUnknown)?;
        let current = self.idle_processes(foreground, resident_before, context)?;
        require(current == processes, ForegroundBusy)?;
        require(
            claude.is_none_or(|snapshot| match &recorded {
                Some(recorded) => activity::recorded(recorded).as_ref() == Some(&snapshot),
                None => snapshot.current(),
            }),
            ClaudeSnapshot,
        )
    }
}

fn claude_composer_idle(capture: &str) -> Result<(), IdleCleanupRefusal> {
    use crate::services::tmux_common;
    let plain = crate::services::tui_input::ansi::strip_ansi_escape_sequences(capture);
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
    let composer = input::boxed_composer_evidence(capture);
    require(!composer.modal, CodexVeto)?;
    require(!composer.active, CodexActiveTurn)?;
    require(composer.ready, CodexUnread)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use chrono::Duration;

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
        use crate::services::session_host::herdr_socket_rig_tests::{PANE, PROVIDER, SHELL};

        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let idle = rig.idle_codex();
        let target = herdr_registry::registry().target(&idle.row).unwrap();
        assert_eq!(target.foreground_idle(true), Some(true));
        rig.foreground(&[PROVIDER, 30]);
        assert_eq!(target.foreground_idle(true), Some(false));
        rig.foreground(&[SHELL]);
        assert_eq!(target.foreground_idle(true), None);
        rig.answer(
            "pane.process_info",
            serde_json::json!({
                "type": "pane_process_info",
                "process_info": {"pane_id": PANE, "shell_pid": SHELL, "foreground_process_group_id": PROVIDER}
            }),
        );
        assert_eq!(target.foreground_idle(true), None);
        assert_eq!(target.hold_bound_foreground_idle(), Some(true));
    }
}
