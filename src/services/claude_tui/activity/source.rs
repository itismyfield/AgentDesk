//! A source visit is the binding owner's verified pin within one immutable execution.
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::source_verify::{self, FirstRecord, OpenedTranscript};
use crate::services::tui_prompt_dedupe::{
    self as dedupe, binding_context as context, binding_events,
};
use crate::services::{cluster::stream_relay::SourceFileIdentity, session_host};
use chrono::{DateTime, Utc};
use std::{fs, path::PathBuf};

#[cfg(unix)]
pub struct RecordedBinding<'a> {
    pub context: &'a context::BindingContext,
    pub pin: &'a binding_events::SourceId,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Source {
    pub session: String,
    pub channel: u64,
    pub owner: String,
    pub host: Option<String>,
    pub nonce: String,
    pub native: String,
    pub path: PathBuf,
    pub file: (u64, u64),
    pub visit: DateTime<Utc>,
    /// When this execution was launched; no child of an earlier process outlives it here.
    pub launched: DateTime<Utc>,
}
impl Source {
    pub(super) fn current(session: &str) -> Option<Self> {
        Self::read(session, || {
            dedupe::runtime_binding_for_tmux_session(session)
        })
    }
    pub(super) fn current_under(authority: &session_host::TmuxSourceAuthority<'_>) -> Option<Self> {
        Self::read(authority.session(), || {
            dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)
        })
    }
    fn read(
        session: &str,
        binding: impl FnOnce() -> Option<dedupe::TuiRuntimeBinding>,
    ) -> Option<Self> {
        Self::checked(session, binding).ok()
    }
    pub(super) fn checked(
        session: &str,
        binding: impl FnOnce() -> Option<dedupe::TuiRuntimeBinding>,
    ) -> Result<Self, &'static str> {
        let context::SpawnNonceMarker::Known(nonce) = context::observe_spawn_nonce_marker(session)
        else {
            return Err("no spawn nonce");
        };
        let ctx =
            context::execution_context("claude", &nonce).map_err(|_| "no execution context")?;
        if ctx.tmux_session != session {
            return Err("execution context names another session");
        }
        let binding = binding().ok_or("no runtime binding")?;
        if binding.runtime_kind != RuntimeHandoffKind::ClaudeTui {
            return Err("runtime binding is not Claude TUI");
        }
        let channel = ctx.channel_id.ok_or("execution context has no channel")?;
        let (pin, history) = binding_events::claude_history(channel, session, Some(&nonce))
            .map_err(|_| "binding history unreadable")?;
        let pin = pin.ok_or("no pinned binding event")?;
        let visit = history.current.ok_or("no current binding visit")?;
        if !history.complete || history.awaiting.is_some() || visit.pin.as_ref() != Some(&pin) {
            return Err("binding history is not settled on the pin");
        }
        if binding.session_id.as_deref() != Some(&pin.session_id)
            || std::path::Path::new(binding.relay_output_path()) != pin.path
        {
            return Err("runtime binding differs from the pin");
        }
        Self::from_pin(ctx, pin, visit.since.unwrap_or(visit.seen))
    }

    #[cfg(unix)]
    pub(super) fn recorded(binding: &RecordedBinding<'_>) -> Option<Self> {
        let ctx = binding.context;
        let channel = ctx.channel_id?;
        let (pin, history) =
            binding_events::claude_history(channel, &ctx.tmux_session, Some(&ctx.execution_nonce))
                .ok()?;
        let pin = pin?;
        let visit = history.current?;
        if !history.complete
            || history.awaiting.is_some()
            || visit.pin.as_ref() != Some(&pin)
            || &pin != binding.pin
        {
            return None;
        }
        Self::from_pin(ctx.clone(), pin, visit.since.unwrap_or(visit.seen)).ok()
    }

    fn from_pin(
        ctx: context::BindingContext,
        pin: binding_events::SourceId,
        visit: DateTime<Utc>,
    ) -> Result<Self, &'static str> {
        let root = ctx
            .provider_root
            .as_deref()
            .ok_or("execution context has no provider root")?;
        if !source_verify::is_top_level_transcript(root, &pin.path, &pin.session_id) {
            return Err("pinned transcript is not top level under the provider root");
        }
        let source = Self {
            session: ctx.tmux_session,
            channel: ctx.channel_id.ok_or("execution context has no channel")?,
            owner: ctx.owner_runtime_root,
            host: ctx.host,
            nonce: ctx.execution_nonce,
            native: pin.session_id,
            path: pin.path,
            file: (pin.dev, pin.ino),
            visit: visit.max(ctx.created_at),
            launched: ctx.created_at,
        };
        source.stamp().ok_or("pinned transcript file changed")?;
        match source_verify::observe_transcript(&source.path) {
            Ok(OpenedTranscript::Opened {
                file,
                first: FirstRecord::Session(native),
            }) if identity(file) == Some(source.file) && native == source.native => Ok(source),
            _ => Err("transcript's first record names another session"),
        }
    }
    pub(super) fn stamp(&self) -> Option<Stamp> {
        let meta = fs::metadata(&self.path).ok()?;
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let file: Option<(u64, u64)> = None;
        if !meta.is_file() || file != Some(self.file) {
            return None;
        }
        Some(Stamp {
            len: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}
fn identity(file: SourceFileIdentity) -> Option<(u64, u64)> {
    match file {
        #[cfg(unix)]
        SourceFileIdentity::Unix { dev, ino } => Some((dev, ino)),
        SourceFileIdentity::Unavailable => None,
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub len: u64,
    pub modified: std::time::SystemTime,
}
