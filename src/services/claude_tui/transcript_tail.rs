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

/// #2843: find the newest top-level Claude transcript (`<uuid>.jsonl`) under the
/// Claude project directory for `cwd` that was modified at/after
/// `modified_since`. The direct-TUI idle relay uses this to converge on the
/// SAME transcript a Discord-originated turn writes, even when the stored
/// runtime binding points at a stale/older transcript path (e.g. after a
/// redeploy rotated the Claude session_id, or when the binding never learned
/// the active transcript). Mirrors the codex-side `latest_rollout_for_cwd_since`.
///
/// `modified_since` discriminates against transcripts that predate this tmux
/// session (pass the session's launch-script mtime): a transcript older than the
/// session launch belongs to a prior session and must not be adopted. Pass
/// `UNIX_EPOCH` to disable the filter. NOTE: this does not fully disambiguate
/// two *concurrently active* Claude TUI sessions sharing one cwd — that needs a
/// per-session transcript identity tracked at handoff, which the binding does
/// not yet carry (session_id is registered as None by the Discord turn).
/// Returns `None` when no project directory or no qualifying transcript exists.
/// Headless SDK transcripts, and files whose entrypoint cannot be read, are never candidates.
pub fn latest_claude_transcript_for_cwd(
    cwd: &Path,
    modified_since: std::time::SystemTime,
    claude_home: Option<&Path>,
    exclude: &std::collections::HashSet<PathBuf>,
) -> Option<PathBuf> {
    claude_transcript_files_for_cwd_since(cwd, modified_since, claude_home, exclude)
        .into_iter()
        .find(|path| claude_transcript_may_be_tui(path))
}

/// #3212 (codex P1): like [`latest_claude_transcript_for_cwd`] but returns ALL
/// qualifying `<uuid>.jsonl` transcripts under the cwd's Claude project dir(s),
/// newest mtime first, instead of only the single newest. The follow-up
/// readiness resolver needs the full candidate set so it can apply an
/// *ambiguity guard*: when more than one same-cwd transcript qualifies (two
/// concurrent same-cwd sessions) and there is no stronger per-session identity,
/// picking the newest mtime is exactly the false-ready / false-busy bug — the
/// caller refuses to guess. A single candidate is unambiguous and safe to adopt.
///
/// `modified_since` floors the result to transcripts at/after this session's
/// launch (pass `UNIX_EPOCH` to disable); `exclude` drops transcripts already
/// claimed by OTHER live sessions' bindings. Headless SDK and undetermined transcripts are dropped.
pub fn claude_transcripts_for_cwd_since(
    cwd: &Path,
    modified_since: std::time::SystemTime,
    claude_home: Option<&Path>,
    exclude: &std::collections::HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let mut found =
        claude_transcript_files_for_cwd_since(cwd, modified_since, claude_home, exclude);
    found.retain(|path| claude_transcript_may_be_tui(path));
    found
}

/// Every qualifying `<uuid>.jsonl`, newest first, before the headless SDK filter.
fn claude_transcript_files_for_cwd_since(
    cwd: &Path,
    modified_since: std::time::SystemTime,
    claude_home: Option<&Path>,
    exclude: &std::collections::HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let Ok(project_dirs) = claude_project_dir_candidates_for_cwd(cwd, claude_home) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for project_dir in project_dirs {
        let Ok(entries) = std::fs::read_dir(&project_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if crate::config::test_instance::environment::validate_claude_project_path(&path)
                .is_err()
            {
                continue;
            }
            // #2843 multi-session fix: skip transcripts already claimed by a
            // *different* live session's binding. Without this, concurrent
            // Claude TUI sessions sharing one cwd all collapse onto the single
            // project-newest transcript, thrashing bindings and losing relay
            // output. Caller passes the other sessions' bound paths.
            if exclude.contains(&path) {
                continue;
            }
            // Top-level `<uuid>.jsonl` only — Claude writes one transcript per
            // session id at the project-dir root.
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let is_uuid_stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| uuid::Uuid::parse_str(stem).is_ok());
            if !is_uuid_stem {
                continue;
            }
            let Some(modified) = entry.metadata().and_then(|meta| meta.modified()).ok() else {
                continue;
            };
            if modified < modified_since {
                continue;
            }
            // Canonical project-dir candidates can overlap (canonicalized vs
            // raw cwd encode to the same dir); de-dup identical paths so a
            // single physical transcript never inflates the candidate count and
            // trips the ambiguity guard.
            if !seen.insert(path.clone()) {
                continue;
            }
            found.push((modified, path));
        }
    }
    found.sort_by(|(a, _), (b, _)| b.cmp(a));
    found.into_iter().map(|(_, path)| path).collect()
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
        (record.kind == "repl-mode")
            .then_some(record.repl_mode)
            .flatten()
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

/// True only when the transcript's recorded entrypoint is an SDK one.
pub fn claude_transcript_is_headless_sdk(path: &Path) -> bool {
    claude_transcript_entrypoint(path) == ClaudeTranscriptEntrypoint::HeadlessSdk
}

/// A TUI candidate records an interactive entrypoint or none yet; SDK and undetermined files are not.
fn claude_transcript_may_be_tui(path: &Path) -> bool {
    matches!(
        claude_transcript_entrypoint(path),
        ClaudeTranscriptEntrypoint::Interactive | ClaudeTranscriptEntrypoint::NotYetRecorded
    )
}

pub fn claude_transcript_timestamp_at_or_after(
    transcript_path: &Path,
    turn_started_at: DateTime<Utc>,
) -> Result<Option<u64>, String> {
    let file = std::fs::File::open(transcript_path).map_err(|error| {
        format!(
            "read transcript {}: {error}",
            transcript_path.to_string_lossy()
        )
    })?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    let mut offset = 0u64;
    loop {
        line.clear();
        let line_start_offset = offset;
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("read transcript line: {error}"))?;
        if read == 0 {
            return Ok(None);
        }
        offset = offset.saturating_add(read as u64);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            if !line.ends_with('\n') {
                return Ok(None);
            }
            continue;
        };
        if let Some(timestamp) = claude_transcript_line_timestamp(&json)
            && timestamp >= turn_started_at
        {
            return Ok(Some(line_start_offset));
        }
    }
}

pub fn claude_transcript_line_timestamp(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    let raw = value.get("timestamp")?.as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

/// Return the first and last parseable Claude JSONL timestamps. Continuation
/// discovery uses these semantic activity bounds instead of filesystem mtime
/// alone so a newer same-cwd transcript cannot steal another session's relay.
#[allow(clippy::type_complexity)]
pub fn claude_transcript_timestamp_bounds(
    transcript_path: &Path,
) -> Result<Option<(DateTime<Utc>, DateTime<Utc>)>, String> {
    let file = std::fs::File::open(transcript_path).map_err(|error| {
        format!(
            "read transcript {}: {error}",
            transcript_path.to_string_lossy()
        )
    })?;
    let reader = std::io::BufReader::new(file);
    let mut first = None;
    let mut last = None;
    for line in reader.lines() {
        let line = line.map_err(|error| format!("read transcript line: {error}"))?;
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        let Some(timestamp) = claude_transcript_line_timestamp(&value) else {
            continue;
        };
        first.get_or_insert(timestamp);
        last = Some(timestamp);
    }
    Ok(first.zip(last))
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
    use crate::services::session_backend::{
        StreamLineState, process_claude_transcript_line as process_stream_line,
    };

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
            if !process_stream_line(&line, sender, &mut state) {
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
    fn latest_claude_transcript_for_cwd_picks_newest_uuid_jsonl() {
        let cwd = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let project = claude_project_dir_for_cwd(cwd.path(), Some(home.path())).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let older = project.join("11111111-1111-4111-8111-111111111111.jsonl");
        let newer = project.join("22222222-2222-4222-8222-222222222222.jsonl");
        let sdk = project.join("33333333-3333-4333-8333-333333333333.jsonl");
        let beyond = project.join("44444444-4444-4444-8444-444444444444.jsonl");
        let unreadable = project.join("55555555-5555-4555-8555-555555555555.jsonl");
        std::fs::write(
            &older,
            "{\"type\":\"mode\"}\n{\"type\":\"user\",\"entrypoint\":\"cli\"}\n",
        )
        .unwrap();
        std::fs::write(&newer, "{\"type\":\"file-history-snapshot\"}\n").unwrap();
        for (path, size) in [
            (&sdk, 600 * 1024),
            (&beyond, CLAUDE_ENTRYPOINT_PROBE_BYTES as usize),
        ] {
            let prompt = "x".repeat(size);
            std::fs::write(
                path,
                format!(
                    "{{\"type\":\"queue-operation\",\"content\":\"{prompt}\"}}\n\
                     {{\"type\":\"user\",\"entrypoint\":\"sdk-cli\"}}\n"
                ),
            )
            .unwrap();
        }
        std::fs::create_dir(unreadable).unwrap();
        std::fs::write(project.join("not-a-uuid.jsonl"), b"x").unwrap();
        std::fs::write(older.with_extension("txt"), b"x").unwrap();

        use std::time::{Duration, SystemTime};
        let epoch = SystemTime::UNIX_EPOCH;
        let base = epoch + Duration::from_secs(1_700_000_000);
        for (offset, path) in [(0, &older), (60, &newer), (120, &sdk), (180, &beyond)] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(base + Duration::from_secs(offset))
                .unwrap();
        }
        let no_exclude = std::collections::HashSet::new();
        let exclude_newer = [newer.clone()].into_iter().collect();
        assert_eq!(
            claude_transcripts_for_cwd_since(cwd.path(), epoch, Some(home.path()), &no_exclude),
            [newer.clone(), older.clone()]
        );
        for (since, exclude, expected) in [
            (epoch, &no_exclude, Some(newer.clone())),
            (base + Duration::from_secs(30), &no_exclude, Some(newer)),
            (base + Duration::from_secs(120), &no_exclude, None),
            (epoch, &exclude_newer, Some(older)),
        ] {
            assert_eq!(
                latest_claude_transcript_for_cwd(cwd.path(), since, Some(home.path()), exclude),
                expected
            );
        }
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
        assert_eq!(messages.len(), 4);
        assert!(matches!(
            &messages[0],
            StreamMessage::ActiveUsageSnapshot {
                model,
                input_tokens: 6,
                cache_create_tokens: 21795,
                cache_read_tokens: 17347,
            } if model.as_deref() == Some("claude-opus-4-7")
        ));
        assert!(
            matches!(&messages[1], StreamMessage::Text { content } if content == "ADK_TUI_SMOKE_OK")
        );
        assert!(matches!(
            &messages[2],
            StreamMessage::Done { session_id, .. }
                if session_id.as_deref() == Some("sess-tui")
        ));
        assert!(matches!(
            &messages[3],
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
