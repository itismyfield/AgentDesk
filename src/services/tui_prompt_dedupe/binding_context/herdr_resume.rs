//! A restart's immutable native read boundary, shared by launch, hooks and restored input.

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
#[cfg(unix)]
use sha2::{Digest, Sha256};

#[cfg(unix)]
use super::{BindingContext, SpawnNonceMarker, execution_context, observe_spawn_nonce_marker};
#[cfg(unix)]
use crate::services::tui_o::shadow::capture;
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::{
    TuiRuntimeBinding,
    binding_events::{SourceId, codex::bound_sources},
};
#[cfg(unix)]
use chrono::{DateTime, Utc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeStart {
    pub operation: String,
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
    pub offset: u64,
}

#[cfg(unix)]
impl ResumeStart {
    pub(crate) fn validate(&self, source: &SourceId) -> Result<(), String> {
        let metadata = std::fs::metadata(&self.path).map_err(|e| e.to_string())?;
        if self.operation.trim().is_empty()
            || self.offset == 0
            || !self.path.is_absolute()
            || self.path != source.path
            || (self.dev, self.ino) != (source.dev, source.ino)
            || (metadata.dev(), metadata.ino()) != (self.dev, self.ino)
            || !metadata.is_file()
            || metadata.len() < self.offset
        {
            return Err("codex herdr resume: source or restart boundary changed".into());
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn capture_for_test(
        operation: String,
        channel: u64,
        source: &SourceId,
        store: &crate::services::tui_o::store::OStore,
    ) -> Result<Self, String> {
        Self::capture(operation, channel, source, store)
    }

    /// Capture only after the caller confirmed the old execution ended; O must have captured EOF.
    pub(crate) fn capture(
        operation: String,
        channel: u64,
        source: &SourceId,
        store: &crate::services::tui_o::store::OStore,
    ) -> Result<Self, String> {
        Self::capture_proven(operation, channel, source, store, false)
    }

    pub(crate) fn capture_proven(
        operation: String,
        channel: u64,
        source: &SourceId,
        store: &crate::services::tui_o::store::OStore,
        allow_retired: bool,
    ) -> Result<Self, String> {
        let mut file = File::open(&source.path).map_err(|e| e.to_string())?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        let start = Self {
            operation,
            path: source.path.clone(),
            dev: metadata.dev(),
            ino: metadata.ino(),
            offset: metadata.len(),
        };
        start.validate(source)?;
        if start.offset > 0 {
            file.seek(SeekFrom::End(-1)).map_err(|e| e.to_string())?;
            let mut last = [0];
            file.read_exact(&mut last).map_err(|e| e.to_string())?;
            if last != [b'\n'] {
                return Err("codex herdr resume: incomplete transcript at EOF".into());
            }
        }
        let cursors = store.peek_cursors(channel).map_err(|e| format!("{e:?}"))?;
        let mut same = cursors.iter().filter(|cursor| cursor.source == *source);
        let cursor = same
            .next()
            .ok_or("codex herdr resume: no matching O cursor")?;
        if same.next().is_some()
            || cursor.captured_through != start.offset
            || (cursor.retired && !allow_retired)
        {
            return Err("codex herdr resume: O cursor must equal the ended source EOF".into());
        }
        file.rewind().map_err(|e| e.to_string())?;
        let mut hash = Sha256::new();
        let mut prefix = file.take(start.offset);
        let mut buffer = [0; 64 * 1024];
        let mut read = 0;
        loop {
            let n = prefix.read(&mut buffer).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
            read += n as u64;
        }
        if read != start.offset || format!("{:x}", hash.finalize()) != cursor.prefix_hash {
            return Err("codex herdr resume: O cursor prefix differs".into());
        }
        start.validate(source)?;
        Ok(start)
    }
}

#[cfg(unix)]
fn adopted_start(context: &BindingContext, source: &SourceId) -> Option<Result<u64, String>> {
    let nonce = &context.execution_nonce;
    let held = crate::services::session_host::adopted::by_nonce(&context.provider, nonce)?;
    let adoption = held.external()?;
    let same = adoption.provider_session_id == source.session_id
        && source.path == std::path::Path::new(&adoption.transcript_path);
    Some(
        same.then_some(adoption.parent.delivery_start)
            .ok_or_else(|| "codex herdr adoption: transcript differs".into()),
    )
}

#[cfg(unix)]
pub(crate) fn start_offset(context: &BindingContext, source: &SourceId) -> Result<u64, String> {
    if context.launch_mode == "fresh" && context.resume_start.is_none() {
        return Ok(0);
    }
    if let Some(held) = adopted_start(context, source) {
        return held;
    }
    let start = context
        .resume_start
        .as_ref()
        .ok_or("codex herdr resume: no durable start")?;
    if context.provider != "codex"
        || context.launch_mode != "resume"
        || context.expected_native_session_id.as_deref() != Some(source.session_id.as_str())
        || execution_context("codex", &context.execution_nonce)? != *context
    {
        return Err("codex herdr resume: incarnation identity differs".into());
    }
    start.validate(source)?;
    Ok(start.offset)
}

#[cfg(unix)]
pub fn delivery_start(
    logical: &str,
    binding: &TuiRuntimeBinding,
) -> Result<(u64, Option<DateTime<Utc>>), String> {
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(logical) else {
        return Err("Codex execution is unknown".into());
    };
    let context = execution_context("codex", &nonce)?;
    let path = PathBuf::from(&binding.output_path);
    let meta = capture::stat::path(&path).map_err(|error| error.to_string())?;
    let (dev, ino) = capture::file_identity(&meta);
    let source = SourceId {
        session_id: binding.session_id.clone().unwrap_or_default(),
        path,
        dev,
        ino,
    };
    let bound = bound_sources(&context).map_err(|error| error.to_string())?;
    match bound.iter().position(|(held, _)| *held == source) {
        Some(later @ 1..) => Ok((0, Some(bound[later].1))),
        None if !bound.is_empty() => Err("Codex source is not bound to its execution".into()),
        _ => Ok((start_offset(&context, &source)?, None)),
    }
}

#[cfg(unix)]
pub(crate) fn pending_start(nonce: &str) -> Result<Option<(SourceId, u64)>, String> {
    let context = execution_context("codex", nonce)?;
    if matches!(context.launch_mode.as_str(), "fresh" | "adopted") && context.resume_start.is_none()
    {
        return Ok(None);
    }
    let start = context
        .resume_start
        .as_ref()
        .ok_or("codex herdr resume: no durable start")?;
    let source = SourceId {
        session_id: context
            .expected_native_session_id
            .clone()
            .ok_or("codex herdr resume: no native session")?,
        path: start.path.clone(),
        dev: start.dev,
        ino: start.ino,
    };
    let offset = start_offset(&context, &source)?;
    Ok(Some((source, offset)))
}

#[cfg(unix)]
pub fn operator_resume_records(
    channel: u64,
    owner_runtime_root: &str,
) -> Result<Vec<crate::services::tui_prompt_dedupe::binding_events::BindingEvent>, String> {
    use crate::services::tui_prompt_dedupe::binding_events::{
        BINDING_EVENTS_DIR, records_strict_at,
    };
    let root = crate::config::runtime_root()
        .filter(|root| root.as_path() == std::path::Path::new(owner_runtime_root))
        .ok_or("operator resume runtime root differs from the execution")?;
    let path = root.join(BINDING_EVENTS_DIR).join(format!("{channel}.log"));
    records_strict_at(&path)
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("operator resume binding log: {error:?}"))
}

#[cfg(unix)]
pub fn current_transcript_pin(
    provider: &str,
    logical: &str,
    channel: u64,
    nonce: &str,
) -> Option<(BindingContext, SourceId)> {
    use crate::services::tui_prompt_dedupe::binding_events;
    let context = execution_context(provider, nonce).ok()?;
    let root = crate::config::runtime_root()?;
    if context.tmux_session != logical
        || context.channel_id != Some(channel)
        || std::path::Path::new(&context.owner_runtime_root) != root
        || context
            .host
            .as_ref()
            .is_some_and(|stored| super::stable_host_identity().as_ref() != Some(stored))
    {
        return None;
    }
    let pin = match provider {
        "claude" => {
            let (pin, history) =
                binding_events::claude_history(channel, logical, Some(nonce)).ok()?;
            let pin = pin?;
            if !history.complete
                || history.awaiting.is_some()
                || history.current.as_ref().and_then(|v| v.pin.as_ref()) != Some(&pin)
            {
                return None;
            }
            pin
        }
        "codex"
            if matches!(
                context.source_policy.as_deref(),
                None | Some("legacy" | "shadow")
            ) || context.thread_parent().is_some() =>
        {
            let event = binding_events::records_strict(channel)
                .ok()?
                .ok()?
                .into_iter()
                .rfind(|event| {
                    event.channel_id == channel
                        && event.provider == "codex"
                        && event.tmux_session == logical
                })?;
            if event.execution_nonce.as_deref() != Some(nonce) {
                return None;
            }
            match event.new {
                binding_events::BindingTarget::Source(source)
                | binding_events::BindingTarget::Resolved { source, .. } => source,
                _ => return None,
            }
        }
        _ => return None,
    };
    Some((context, pin))
}
