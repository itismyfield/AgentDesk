use std::path::Path;

use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;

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
    let read = crate::services::tui_o::writer::claude_resume_offset(&cursors, source)
        .map_err(|error| format!("O cursor of {path}: {error}"))?;
    Ok(read.or_else(|| {
        use crate::services::session_host::terminal_choice::streamed_until;
        let ended = streamed_until(channel, &source.session_id, &source.path)?;
        let length = std::fs::metadata(&source.path).ok()?.len();
        (length == ended).then_some(ended)
    }))
}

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
