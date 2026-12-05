//! Keep the old Claude binding's confirmed end before a launch or cleanup removes its markers.

use std::sync::OnceLock;

use crate::services::claude::host_gate;
use crate::services::platform::tmux::{self, PaneLiveness, SessionPresence};
use crate::services::process::{ProcessIdentity, ProcessIdentityProbe};
use crate::services::tmux_common;
use crate::services::tui_o::store::{
    clear_end::{self, PaneProcess},
    no_channel_store,
};
use crate::services::tui_prompt_dedupe::{
    binding_context::{self, SpawnNonceMarker},
    binding_events::{self, BindingTarget},
};

static SELECTION: OnceLock<fn(u64) -> bool> = OnceLock::new();

pub(crate) fn install_selection(read: fn(u64) -> bool) {
    let _ = SELECTION.set(read);
}

pub(crate) fn presence(tmux: &str, channel: Option<u64>) -> Result<bool, String> {
    let Some(channel) = channel.filter(|&channel| selected(channel)) else {
        return host_gate::session_exists(tmux);
    };
    // Hold the pane's source authority across the existing presence observation and its record.
    tmux_common::try_with_tmux_source_authority(tmux, |_| {
        let present = host_gate::session_exists(tmux)?;
        if !present {
            confirm_pending(tmux, channel);
        }
        if !present
            && host_gate::tmux_marked(tmux)
            && let Some(end) = capture(tmux, Some(channel))
        {
            end.record(None);
        }
        Ok(present)
    })
    .unwrap_or_else(|| host_gate::session_exists(tmux))
}

fn confirm_pending(tmux: &str, channel: u64) {
    let Some(root) = crate::config::runtime_root().filter(|root| no_channel_store(root, channel))
    else {
        return;
    };
    let host = binding_context::stable_host_identity();
    if let Err(error) =
        clear_end::confirm_pending_before_launch(&root, channel, tmux, host.as_deref(), |end| {
            // Read the ledger after observing the exit. A successor already in the ledger closes this window.
            let events = binding_events::records_strict(channel).ok()?.ok()?;
            if events
                .iter()
                .filter(|event| event.seq > end.binding_seq)
                .any(|event| {
                    event.execution_nonce.as_deref() != Some(end.execution_nonce.as_str())
                        || event.tmux_session != tmux
                })
            {
                return None;
            }
            Some(events.last()?.seq)
        })
    {
        super::warn_launch_evidence(
            None,
            Some(channel),
            &error,
            "Claude predecessor exit could not be confirmed before launch",
        );
    }
}

fn selected(channel: u64) -> bool {
    SELECTION.get().is_some_and(|read| read(channel))
}

struct End {
    root: std::path::PathBuf,
    record: clear_end::ClearEnd,
}

/// Capture the old binding while its nonce marker still belongs to this pane.
fn capture(tmux: &str, expected_channel: Option<u64>) -> Option<End> {
    let root = crate::config::runtime_root()?;
    let SpawnNonceMarker::Known(nonce) = binding_context::observe_spawn_nonce_marker(tmux) else {
        return None;
    };
    let context = binding_context::execution_context("claude", &nonce).ok()?;
    let channel = context.channel_id?;
    let host = binding_context::stable_host_identity();
    if expected_channel.is_some_and(|expected| expected != channel)
        || !selected(channel)
        || !no_channel_store(&root, channel)
        || context.tmux_session != tmux
        || context.host != host
        || context.owner_runtime_root.as_str() != root.to_string_lossy().as_ref()
    {
        return None;
    }
    let events = binding_events::records_strict(channel).ok()?.ok()?;
    let binding = events.iter().rev().find(|event| match event.new {
        BindingTarget::Rejected { .. } => false,
        _ => event.tmux_session == tmux,
    })?;
    let (BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }) = &binding.new
    else {
        return None;
    };
    if binding.provider != "claude" || binding.execution_nonce.as_deref() != Some(&nonce) {
        return None;
    }
    let record = clear_end::ClearEnd {
        channel,
        provider: "claude".into(),
        tmux_session: tmux.to_owned(),
        execution_nonce: nonce,
        source: source.clone(),
        binding_seq: events.last()?.seq,
        host,
        ended_at: chrono::Utc::now(),
        basis: clear_end::LAUNCH_ABSENCE.into(),
    };
    Some(End { root, record })
}

impl End {
    fn record(mut self, process: Option<PaneProcess>) {
        self.record.ended_at = chrono::Utc::now();
        let channel = self.record.channel;
        if let Err(error) = clear_end::append_launch_absence(&self.root, self.record, process) {
            super::warn_launch_evidence(
                None,
                Some(channel),
                &error,
                "Claude launch end could not be kept for first adoption",
            );
        }
    }
}

/// The stop already removed the session. Check absence before the caller erases its markers.
pub(crate) fn before_missing_cleanup(tmux: &str) {
    tmux_common::try_with_tmux_source_authority(tmux, |_| {
        if host_gate::tmux_marked(tmux)
            && let Some(end) = capture(tmux, None)
            && tmux::session_presence(tmux) == SessionPresence::Missing
            && crate::services::session_backend::process_session_pid(tmux).is_none()
        {
            end.record(None);
        }
    });
}

/// Surround the existing kill, keeping evidence before callers delete the pane's markers.
pub(crate) fn kill(tmux: &str, close: impl FnOnce() -> bool) -> bool {
    let old = tmux_common::try_with_tmux_source_authority(tmux, |_| {
        if !host_gate::tmux_marked(tmux) {
            return None;
        }
        let end = capture(tmux, None)?;
        Some((end, capture_pane_process(tmux)?))
    })
    .flatten();
    let killed = close();
    if let Some((end, process)) = old {
        tmux_common::try_with_tmux_source_authority(tmux, |_| {
            let same = capture(tmux, Some(end.record.channel)).is_some_and(|current| {
                current.record.binding_seq == end.record.binding_seq
                    && current.record.execution_nonce == end.record.execution_nonce
                    && current.record.source == end.record.source
            });
            if same
                && tmux::session_presence(tmux) == SessionPresence::Missing
                && crate::services::session_backend::process_session_pid(tmux).is_none()
            {
                let channel = end.record.channel;
                end.record(Some(process));
                confirm_pending(tmux, channel);
            }
        });
    }
    killed
}

fn capture_pane_process(tmux: &str) -> Option<PaneProcess> {
    let pid = tmux::pane_pid(tmux)?;
    let identity = ProcessIdentity::capture(pid);
    let process_id = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 1)?;
    // SAFETY: getpgid only observes the process named by a validated positive PID.
    let pgid = unsafe { libc::getpgid(process_id) };
    let group = if pgid > 1 {
        std::primitive::u32::try_from(pgid).ok()?
    } else if identity.probe(pid) == ProcessIdentityProbe::GoneOrReused
        && tmux::pane_liveness(tmux) == PaneLiveness::DeadOrAbsent
    {
        // A retained dead pane has lost its process. Its PTY leader used its PID as PGID.
        pid
    } else {
        return None;
    };
    Some(PaneProcess {
        pid,
        group,
        starttime: identity
            .persisted_starttime()
            .and_then(|value| value.try_into().ok()),
        macos_lstart_hash: identity
            .persisted_macos_lstart_hash()
            .and_then(|value| value.try_into().ok()),
    })
}
