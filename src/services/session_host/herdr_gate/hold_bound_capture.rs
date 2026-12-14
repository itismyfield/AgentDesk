//! Read the foreground list of the stored pane on the same server.
use std::{path::Path, time::SystemTime};

use super::{
    ForegroundProcesses, HerdrTarget, Reads, ServerWitness, contract, pane_probe, provenance,
};

#[derive(PartialEq, Eq)]
struct ResidentProcess {
    pid: u32,
    start: provenance::StartIdentity,
    exec: String,
    argv: Vec<String>,
}

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self) -> Result<bool, ()> {
        let pane = &self.0;
        let expected = pane.expected.as_ref().ok_or(())?;
        let provider = expected.provider_process.pid;
        let root = expected.root.pid;
        let witness = pane.transport.server_witness().map_err(|_| ())?;
        match self.foreground(&witness)? {
            ForegroundProcesses::Unreported => Ok(true),
            ForegroundProcesses::Listed(pids) if pids.contains(&provider) => {
                Ok(pids.into_iter().all(|pid| pid == root || pid == provider))
            }
            ForegroundProcesses::Listed(_) => Err(()),
        }
    }

    fn foreground(&self, witness: &ServerWitness) -> Result<ForegroundProcesses, ()> {
        let pane = &self.0;
        let expected = pane.expected.as_ref().ok_or(())?;
        let reads = Reads {
            transport: pane.transport.as_ref(),
            next_id: &pane.next_id,
            pane: &pane.pane,
        };
        let (processes, answered) = reads.processes();
        let (root, foreground) = processes.map_err(|_| ())?;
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
            return Err(());
        }
        Ok(foreground)
    }

    fn idle_processes(
        &self,
        foreground: ForegroundProcesses,
        resident_before: Option<SystemTime>,
        context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    ) -> Option<Vec<ResidentProcess>> {
        use crate::services::{
            claude_tui::activity::processes::resident_server_command,
            mcp_config::profile_stdio_commands,
            tui_prompt_dedupe::binding_context::context_names_execution,
        };

        let pane = &self.0;
        let expected = pane.expected.as_ref()?;
        let root = expected.root.pid;
        let provider = expected.provider_process.pid;
        let ForegroundProcesses::Listed(pids) = foreground else {
            return None;
        };
        let mut children = pane.os.descendants(root).ok()?;
        if !pids.contains(&provider)
            || pids
                .iter()
                .any(|pid| *pid != root && !children.contains_key(pid))
            || children.remove(&provider) != Some(root)
        {
            return None;
        }
        if children.is_empty() {
            return Some(Vec::new());
        }

        let cutoff = resident_before?;
        if expected.binding_provider != context.provider
            || expected.binding_nonce != self.execution_nonce()
        {
            return None;
        }
        let provider_start = pane.os.start(provider).ok()?;
        if pane_probe::start_text(provider_start.identity) != expected.provider_process.start {
            return None;
        }
        let profile = std::cell::OnceCell::new();
        children
            .into_iter()
            .map(|(pid, parent)| {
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
                    || context_names_execution(&context.provider, &expected.binding_nonce, binding)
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
            })
            .collect()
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
        let path = Path::new(binding.relay_output_path());
        let stamp = || {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(path).ok()?;
            meta.is_file().then(|| {
                (
                    meta.dev(),
                    meta.ino(),
                    meta.len(),
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                )
            })
        };
        let Some(source) = stamp() else {
            return false;
        };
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
        {
            return false;
        }
        let Ok(witness) = self.0.transport.server_witness() else {
            return false;
        };
        let Ok(foreground) = self.foreground(&witness) else {
            return false;
        };
        let (claude, resident_before) = match (&provider, binding.runtime_kind) {
            (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui) => {
                let snapshot = activity::observe(session);
                let Some(started) = snapshot.idle_turn_started_at(path, nonce) else {
                    return false;
                };
                (Some(snapshot), Some(SystemTime::from(started)))
            }
            (ProviderKind::Codex, RuntimeHandoffKind::CodexTui) => {
                let pane = readiness::Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(nonce.to_owned()),
                    floor: Some(context.created_at),
                    source: path.into(),
                    children: &|| activity::processes::Descendants::Unknown,
                };
                let readiness::Verdict::Idle(proof) = readiness::decide(pane, now) else {
                    return false;
                };
                (None, proof.resident_before().map(SystemTime::from))
            }
            _ => return false,
        };
        let Some(processes) = self.idle_processes(foreground, resident_before, &context) else {
            return false;
        };
        let call = self
            .0
            .call(contract::capture_ansi_request(self.pane_id(), 0));
        let (outcome, answered) = self.0.transport.call(&call);
        if answered.as_ref() != Ok(&witness) {
            return false;
        }
        let Ok(capture) = contract::capture_result(&call, outcome, self.pane_id()) else {
            return false;
        };
        let idle = match &claude {
            Some(_) => claude_composer_idle(&capture),
            None => {
                codex_composer_idle(&capture)
                    && readiness::cleanup_agents_clear(path, context.created_at)
            }
        };
        idle && self
            .foreground(&witness)
            .ok()
            .and_then(|read| self.idle_processes(read, resident_before, &context))
            .as_ref()
            == Some(&processes)
            && self.0.transport.server_witness().as_ref() == Ok(&witness)
            && claude.as_ref().is_none_or(|snapshot| snapshot.current())
            && nonce_matches()
            && runtime_binding_for_tmux_session(session).as_ref() == Some(&binding)
            && stamp() == Some(source)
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
    let plain = input::strip_ansi_escape_sequences(capture);
    let observed = screen::read(capture);
    !observed.modal
        && !observed.queued
        && !observed.attachments
        && observed.composer == screen::Composer::Empty
        && screen::delivery_veto(capture).is_none()
        && !input::pane_has_codex_active_turn_in_pane(&plain)
}
