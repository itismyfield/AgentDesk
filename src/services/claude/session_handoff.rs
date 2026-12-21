use std::path::Path;
use std::time::{Duration, Instant};

use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;

const EXIT_POLL: Duration = Duration::from_millis(250);
/// How long a resumed launch may take to report its own start.
const START_WAIT: Duration = Duration::from_secs(30);

/// The transcript source a resume of `session_id` continues under Claude home `home` (the
/// daemon's when `None`); `None` only when the file is certainly absent, never for a failed read.
pub fn transcript_file(
    working_dir: &Path,
    session_id: &str,
    home: Option<&Path>,
) -> Result<Option<SourceId>, String> {
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        working_dir,
        session_id,
        home,
    )?;
    match std::fs::metadata(&path) {
        Ok(meta) => {
            let (dev, ino) = file_identity(&meta);
            Ok(Some(SourceId {
                session_id: session_id.to_owned(),
                path,
                dev,
                ino,
            }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("resume transcript {}: {error}", path.display())),
    }
}

/// Whether the channel's O writer would continue a stored cursor on `source`'s file, as its own
/// bind names it, rather than read it anew; a store that cannot be read answers nothing.
pub fn o_reads(channel: u64, source: &SourceId) -> Result<bool, String> {
    resume_offset(channel, source).map(|offset| offset.is_some())
}

pub(super) fn resume_offset(channel: u64, source: &SourceId) -> Result<Option<u64>, String> {
    let root = crate::config::runtime_root().ok_or("no runtime root")?;
    let Some(store) = crate::services::tui_o::store::OStore::existing(&root) else {
        return Ok(None);
    };
    let path = source.path.display();
    let cursors =
        (store.peek_cursors(channel)).map_err(|error| format!("O cursors of {path}: {error:?}"))?;
    crate::services::tui_o::writer::claude_resume_offset(&cursors, source)
        .map_err(|error| format!("O cursor of {path}: {error}"))
}

pub(super) struct ResumedStartClock<'a> {
    pub(super) now: &'a dyn Fn() -> Instant,
    pub(super) sleep: &'a dyn Fn(Duration),
}

impl Default for ResumedStartClock<'_> {
    fn default() -> Self {
        Self {
            now: &Instant::now,
            sleep: &std::thread::sleep,
        }
    }
}

/// Waits for execution `nonce`'s own resumed start of `session_id`, before any prompt; another
/// start, a cancel or [`START_WAIT`] passing ends the wait as an error.
pub(super) fn await_resumed_start(
    starts: &mut tokio::sync::broadcast::Receiver<
        crate::services::claude_tui::hook_server::HookEvent,
    >,
    session_id: &str,
    nonce: &str,
    cancel: Option<&crate::services::provider::CancelToken>,
    clock: ResumedStartClock<'_>,
) -> Result<(), String> {
    use tokio::sync::broadcast::error::TryRecvError;
    let deadline = (clock.now)() + START_WAIT;
    loop {
        match starts.try_recv() {
            Ok(event) if resumed_start(&event, session_id, nonce) => return Ok(()),
            Ok(_) | Err(TryRecvError::Lagged(_)) => continue,
            Err(TryRecvError::Closed) => return Err("resumed start: hook events closed".into()),
            Err(TryRecvError::Empty) => {}
        }
        if crate::services::provider::cancel_requested(cancel) || (clock.now)() >= deadline {
            return Err(format!("no resumed start of {session_id} by {nonce}"));
        }
        (clock.sleep)(EXIT_POLL);
    }
}

/// The SessionStart of execution `nonce` resuming `session_id`, by its own launch context.
pub(crate) fn resumed_start(
    event: &crate::services::claude_tui::hook_server::HookEvent,
    session_id: &str,
    nonce: &str,
) -> bool {
    event.provider == "claude"
        && event.kind == crate::services::claude_tui::hook_server::HookEventKind::SessionStart
        && event.session_id == session_id
        && event.payload["source"] == "resume"
        && event.original_context.as_ref().is_some_and(|context| {
            context.execution_nonce == nonce
                && context.launch_mode == "resume"
                && context.expected_native_session_id.as_deref() == Some(session_id)
        })
}

#[cfg(test)]
#[path = "session_handoff_tests.rs"]
mod tests;
