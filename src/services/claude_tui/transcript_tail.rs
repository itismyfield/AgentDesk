use chrono::{DateTime, Utc};
use std::io::BufRead;
use std::path::{Path, PathBuf};

pub use crate::services::tui_o::shadow::identity::visible_assistant_block_text;

pub fn claude_transcript_path(
    cwd: &Path,
    session_id: &str,
    claude_home: Option<&Path>,
) -> Result<PathBuf, String> {
    if uuid::Uuid::parse_str(session_id).is_err() {
        return Err("invalid Claude session_id UUID".to_string());
    }
    let candidates = claude_transcript_path_candidates(cwd, session_id, claude_home)?;
    Ok(candidates
        .iter()
        .find(|path| path.exists())
        .or_else(|| {
            candidates
                .iter()
                .find(|path| path.parent().is_some_and(Path::exists))
        })
        .cloned()
        .unwrap_or_else(|| candidates[0].clone()))
}

#[cfg(unix)]
pub(crate) fn previous_transcript_path(
    source: &crate::services::tui_o::shadow::SourceId,
    projects_root: impl FnOnce() -> Option<PathBuf>,
    pin: Option<&crate::services::tui_o::shadow::SourceId>,
) -> Option<PathBuf> {
    use crate::services::tui_o::shadow::capture::{
        FileMatch, file_identity, file_match, same_file,
    };
    let path = &source.path;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || file_match(source, file_identity(&meta)) != FileMatch::Exact {
        return None;
    }
    if pin.is_some_and(|pin| !same_file(source, pin)) {
        return None;
    }
    let root = projects_root()?;
    let canonical_root = root.canonicalize().ok()?;
    let relative = path
        .strip_prefix(&root)
        .or_else(|_| path.strip_prefix(&canonical_root))
        .ok()?;
    let canonical = path.canonicalize().ok()?;
    (canonical == canonical_root.join(relative)
        && canonical.file_stem()?.to_str()? == source.session_id
        && canonical.extension()? == "jsonl"
        && crate::config::test_instance::environment::validate_path(&canonical).is_ok())
    .then_some(canonical)
}

pub fn claude_transcript_path_candidates(
    cwd: &Path,
    session_id: &str,
    claude_home: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    if uuid::Uuid::parse_str(session_id).is_err() {
        return Err("invalid Claude session_id UUID".to_string());
    }
    let filename = format!("{session_id}.jsonl");
    claude_project_dir_candidates_for_cwd(cwd, claude_home)?
        .into_iter()
        .map(|project_dir| {
            let path = project_dir.join(&filename);
            crate::config::test_instance::environment::validate_claude_project_path(&path)?;
            Ok(path)
        })
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
pub fn claude_project_dir_for_cwd(
    cwd: &Path,
    claude_home: Option<&Path>,
) -> Result<PathBuf, String> {
    Ok(claude_project_dir_candidates_for_cwd(cwd, claude_home)?
        .into_iter()
        .next()
        .expect("candidate list is never empty"))
}

pub fn claude_project_dir_candidates_for_cwd(
    cwd: &Path,
    claude_home: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    let home = claude_home
        .map(Path::to_path_buf)
        .or_else(default_claude_home)
        .ok_or_else(|| "Claude home directory is unavailable".to_string())?;
    crate::config::test_instance::environment::validate_provider_home("claude", &home)?;
    let home = home.join("projects");
    let mut path_candidates = Vec::new();
    if let Ok(canonical) = std::fs::canonicalize(cwd) {
        path_candidates.push(canonical);
    }
    if !path_candidates.iter().any(|path| path == cwd) {
        path_candidates.push(cwd.to_path_buf());
    }

    let mut project_dirs = Vec::new();
    for path in path_candidates {
        let project_dir = home.join(encode_project_path(&path));
        crate::config::test_instance::environment::validate_claude_project_path(&project_dir)?;
        if !project_dirs.contains(&project_dir) {
            project_dirs.push(project_dir);
        }
    }
    Ok(project_dirs)
}

/// Prefix bytes read to find a transcript's recorded entrypoint; SDK prompts can precede it.
const CLAUDE_ENTRYPOINT_PROBE_BYTES: u64 = 1024 * 1024;

/// What a transcript's bounded prefix says about the Claude session that writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaudeTranscriptEntrypoint {
    /// The first record carrying `entrypoint` names an interactive one (`cli`).
    Interactive,
    /// The first record carrying `entrypoint` names an SDK one (`sdk-cli`, ...): headless `claude -p`.
    HeadlessSdk,
    /// The whole file was read and records no entrypoint yet, as a fresh compaction successor.
    NotYetRecorded,
    /// The probe bound ran out before an entrypoint, or the file could not be read.
    Undetermined,
}

pub(crate) fn claude_transcript_entrypoint(path: &Path) -> ClaudeTranscriptEntrypoint {
    use ClaudeTranscriptEntrypoint::{HeadlessSdk, Interactive, NotYetRecorded, Undetermined};
    #[derive(serde::Deserialize)]
    struct EntrypointProbe {
        entrypoint: Option<String>,
    }
    let Ok(file) = std::fs::File::open(path) else {
        return Undetermined;
    };
    // One byte past the bound tells a file that ends at the bound from one that runs past it.
    let probe = std::io::Read::take(file, CLAUDE_ENTRYPOINT_PROBE_BYTES + 1);
    let mut reader = std::io::BufReader::new(probe);
    let (mut line, mut read) = (Vec::new(), 0u64);
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Err(_) => return Undetermined,
            Ok(0) => return NotYetRecorded,
            Ok(n) => read += n as u64,
        }
        if read > CLAUDE_ENTRYPOINT_PROBE_BYTES {
            return Undetermined;
        }
        // A partial last line inside the bound is a record still being written.
        if line.last() != Some(&b'\n') {
            return NotYetRecorded;
        }
        if let Ok(EntrypointProbe {
            entrypoint: Some(entrypoint),
        }) = serde_json::from_slice::<EntrypointProbe>(&line)
        {
            return if entrypoint.starts_with("sdk-") {
                HeadlessSdk
            } else {
                Interactive
            };
        }
    }
}

/// Claude keeps the last `repl-mode` record for the native session.
#[cfg(unix)]
pub(crate) fn recorded_code_mode(
    path: &Path,
    session_id: &str,
    expected_identity: Option<(u64, u64)>,
) -> Result<Option<bool>, String> {
    use crate::services::tui_o::shadow::capture::Fingerprint;
    use std::fs::{OpenOptions, metadata};
    use std::os::unix::fs::OpenOptionsExt;

    let read_error = |error| format!("read Claude Code Mode transcript: {error}");
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error)
            if expected_identity.is_none() && error.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => return Err(read_error(error)),
    };
    let meta = file.metadata().map_err(read_error)?;
    let current = Fingerprint::of(&meta).map_err(read_error)?;
    if !meta.is_file()
        || expected_identity.is_some_and(|identity| identity != (current.dev, current.ino))
    {
        return Err("Claude Code Mode transcript identity changed".into());
    }
    let mode = read_code_mode(&mut file, current.len, session_id).map_err(read_error)?;
    if Fingerprint::of(&metadata(path).map_err(read_error)?).map_err(read_error)? != current {
        return Err("Claude Code Mode transcript changed while reading".into());
    }
    Ok(mode)
}

#[cfg(unix)]
fn read_code_mode(
    file: &mut std::fs::File,
    offset: u64,
    session_id: &str,
) -> std::io::Result<Option<bool>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Record {
        #[serde(rename = "type")]
        kind: String,
        session_id: Option<String>,
        entrypoint: Option<String>,
        repl_mode: Option<bool>,
    }

    let mut interactive_turn = false;
    let mode = find_last_complete_line(file, offset, |_, line| {
        let record: Record = serde_json::from_slice(line).ok()?;
        if record.session_id.as_deref() != Some(session_id) {
            return None;
        }
        interactive_turn |=
            record.kind == "assistant" && record.entrypoint.as_deref() == Some("cli");
        (record.kind == "repl-mode").then_some(record.repl_mode)?
    })?;
    Ok(mode.or(interactive_turn.then_some(false)))
}

pub fn find_last_complete_line<T>(
    file: &mut std::fs::File,
    mut offset: u64,
    mut visit: impl FnMut(u64, &[u8]) -> Option<T>,
) -> std::io::Result<Option<T>> {
    use std::io::{Read, Seek, SeekFrom};

    let mut line_end = offset;
    const BLOCK_BYTES: usize = 64 * 1024;
    let mut block = [0; BLOCK_BYTES];
    let mut reversed_line = Vec::new();
    let mut skipping_tail = true;
    while offset > 0 {
        let len = offset.min(BLOCK_BYTES as u64) as usize;
        offset -= len as u64;
        let bytes = &mut block[..len];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(bytes)?;
        // Keep a split record across blocks and flush the first row at offset zero.
        for byte in bytes
            .iter()
            .rev()
            .copied()
            .chain((offset == 0).then_some(b'\n'))
        {
            // Bytes after the last newline may belong to a record still being written.
            if skipping_tail {
                line_end -= u64::from(byte != b'\n');
                skipping_tail = byte != b'\n';
                continue;
            }
            if byte != b'\n' {
                reversed_line.push(byte);
                continue;
            }
            reversed_line.reverse();
            if let Some(value) = visit(line_end, &reversed_line) {
                return Ok(Some(value));
            }
            line_end -= reversed_line.len() as u64 + 1;
            reversed_line.clear();
        }
    }
    Ok(None)
}

pub fn claude_transcript_line_timestamp(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    let raw = value.get("timestamp")?.as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

pub fn observe_transcript_turn_state(
    transcript_path: &Path,
) -> crate::services::tui_turn_state::TuiTurnState {
    crate::services::tui_turn_state::observe_claude_jsonl_turn_state(transcript_path)
}

pub fn encode_project_path(path: &Path) -> String {
    // Matches Claude Code's project-dir bucket shape observed under
    // ~/.claude/projects: every non-ASCII-alphanumeric path byte surface is
    // collapsed to '-'.
    path.to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

/// The Claude home this host reads rollout transcripts under, honouring the
/// `CLAUDE_CONFIG_DIR` override. `pub(crate)` since #5452 PR-A so
/// `tmux_common::classify_watcher_jsonl_owner` recognises a provider-owned
/// transcript through the same resolver the readers here use, instead of
/// matching a hardcoded `~/.claude` the override would walk away from.
pub fn default_claude_home() -> Option<PathBuf> {
    crate::config::test_instance::environment::default_provider_home(
        "claude",
        std::env::var_os("CLAUDE_CONFIG_DIR"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    use crate::services::agent_protocol::StreamMessage;
    use crate::services::session_backend::{StreamLineState, process_claude_transcript_line};

    #[cfg(unix)]
    #[test]
    fn code_mode_rejects_a_replaced_resume_transcript_even_with_the_same_session_id() {
        use crate::services::tui_o::shadow::capture::file_identity;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prior.jsonl");
        let row = |id: &str, mode| {
            serde_json::json!({"type": "repl-mode", "sessionId": id, "replMode": mode}).to_string()
                + "\n"
        };
        std::fs::write(&path, row("own", true) + &row("other", false)).unwrap();
        let identity = file_identity(&std::fs::metadata(&path).unwrap());
        assert_eq!(
            recorded_code_mode(&path, "own", Some(identity)).unwrap(),
            Some(true)
        );
        assert_eq!(
            recorded_code_mode(&path, "missing", Some(identity)).unwrap(),
            None
        );
        std::fs::rename(&path, dir.path().join("first.jsonl")).unwrap();
        std::fs::write(&path, row("own", false)).unwrap();
        assert!(recorded_code_mode(&path, "own", Some(identity)).is_err());
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TranscriptReplayOutcome {
        bytes_read: u64,
        lines_read: usize,
    }

    fn replay_transcript_file(
        transcript_path: &Path,
        sender: &mpsc::Sender<StreamMessage>,
    ) -> Result<TranscriptReplayOutcome, String> {
        let file = std::fs::File::open(transcript_path).map_err(|error| {
            format!(
                "read transcript {}: {error}",
                transcript_path.to_string_lossy()
            )
        })?;
        let mut reader = std::io::BufReader::new(file);
        let mut line = String::new();
        let mut bytes_read = 0u64;
        let mut state = StreamLineState::new();
        let mut lines_read = 0usize;
        loop {
            line.clear();
            let read = reader
                .read_line(&mut line)
                .map_err(|error| format!("read transcript line: {error}"))?;
            if read == 0 {
                break;
            }
            bytes_read += read as u64;
            lines_read += 1;
            if !process_claude_transcript_line(&line, sender, &mut state) {
                break;
            }
        }
        Ok(TranscriptReplayOutcome {
            bytes_read,
            lines_read,
        })
    }

    #[test]
    fn encode_project_path_matches_claude_project_directory_shape() {
        let encoded =
            encode_project_path(Path::new("/Users/user/.adk/release/workspaces/agentdesk"));

        assert_eq!(encoded, "-Users-user--adk-release-workspaces-agentdesk");
    }

    #[test]
    fn transcript_path_rejects_non_uuid_session_id() {
        let dir = tempfile::tempdir().unwrap();

        let error = claude_transcript_path(dir.path(), "not-a-uuid", None).unwrap_err();

        assert_eq!(error, "invalid Claude session_id UUID");
    }

    #[test]
    fn replay_transcript_file_tolerates_current_claude_tui_history_envelopes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            concat!(
                r#"{"type":"last-prompt","sessionId":"sess-tui"}"#,
                "\n",
                r#"{"type":"attachment","attachment":{"type":"hook_success"},"sessionId":"sess-tui"}"#,
                "\n",
                r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Respond briefly."}]},"sessionId":"sess-tui"}"#,
                "\n",
                r#"{"type":"assistant","message":{"model":"claude-opus-4-7","content":[{"type":"text","text":"ADK_TUI_SMOKE_OK"}],"usage":{"input_tokens":6,"cache_creation_input_tokens":21795,"cache_read_input_tokens":17347,"output_tokens":20}},"sessionId":"sess-tui"}"#,
                "\n",
                r#"{"type":"system","subtype":"stop_hook_summary","sessionId":"sess-tui","hookCount":1,"hasOutput":true}"#,
                "\n",
                r#"{"type":"system","subtype":"turn_duration","durationMs":3606,"messageCount":8,"sessionId":"sess-tui"}"#,
                "\n",
            ),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();

        let outcome = replay_transcript_file(file.path(), &tx).unwrap();
        drop(tx);
        let messages: Vec<_> = rx.iter().collect();

        assert_eq!(outcome.lines_read, 6);
        assert_eq!(outcome.bytes_read, file.as_file().metadata().unwrap().len());
        assert_eq!(messages.len(), 3);
        assert!(
            matches!(&messages[0], StreamMessage::Text { content } if content == "ADK_TUI_SMOKE_OK")
        );
        assert!(matches!(
            &messages[1],
            StreamMessage::Done { session_id, .. }
                if session_id.as_deref() == Some("sess-tui")
        ));
        assert!(matches!(
            &messages[2],
            StreamMessage::StatusUpdate {
                model,
                duration_ms: Some(3606),
                num_turns: Some(8),
                input_tokens: Some(6),
                cache_create_tokens: Some(21795),
                cache_read_tokens: Some(17347),
                output_tokens: Some(20),
                ..
            } if model.as_deref() == Some("claude-opus-4-7")
        ));
    }
}
