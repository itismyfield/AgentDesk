//! Each exact child rollout is replayed once, then read from its saved cursor.
use super::super::source::Source;
use crate::services::agent_protocol::claude_record::LocalCommand;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Cursor {
    identity: (u64, u64),
    local_command: LocalCommand,
    open: bool,
    failed: bool,
    modified: SystemTime,
    len: u64,
    pub through: u64,
    partial: Vec<u8>,
    terminal: Option<bool>,
}
pub(super) fn path(source: &Source, id: &str) -> Option<PathBuf> {
    child_path(&source.path, id, "jsonl")
}

fn child_path(parent: &Path, id: &str, extension: &str) -> Option<PathBuf> {
    (!id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)))
    .then(|| {
        parent
            .with_extension("")
            .join("subagents")
            .join(format!("agent-{id}.{extension}"))
    })
}
pub(super) fn read(
    source: &Source,
    id: &str,
    at: DateTime<Utc>,
    previous: &mut Option<Cursor>,
) -> Result<Option<bool>, ()> {
    read_rollout(&source.path, &source.native, id, at, previous)
}

fn open_child(parent_path: &Path, id: &str, extension: &str) -> Result<(PathBuf, File), ()> {
    let path = child_path(parent_path, id, extension).ok_or(())?;
    // Resolve accepted source-parent aliases without allowing links to redirect
    // the exact child subtree or transcript.
    let parent = parent_path.parent().ok_or(())?;
    let expected = fs::canonicalize(parent)
        .map_err(|_| ())?
        .join(path.strip_prefix(parent).map_err(|_| ())?);
    if fs::canonicalize(&path).map_err(|_| ())? != expected {
        return Err(());
    }
    let file = File::open(&path).map_err(|_| ())?;
    Ok((path, file))
}

pub fn child_description(parent: &Path, agent: &str) -> Option<String> {
    let (_, file) = open_child(parent, agent, "meta.json").ok()?;
    let meta: Value = serde_json::from_reader(BufReader::new(file.take(64 * 1024))).ok()?;
    meta["description"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn read_rollout(
    parent_path: &Path,
    native: &str,
    id: &str,
    at: DateTime<Utc>,
    previous: &mut Option<Cursor>,
) -> Result<Option<bool>, ()> {
    let (path, mut file) = open_child(parent_path, id, "jsonl")?;
    let meta = file.metadata().map_err(|_| ())?;
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let identity = (0, 0);
    let modified = meta.modified().map_err(|_| ())?;
    let mut cursor = previous.clone().unwrap_or(Cursor {
        identity,
        local_command: LocalCommand::default(),
        open: false,
        failed: false,
        modified,
        len: meta.len(),
        through: 0,
        partial: Vec::new(),
        terminal: None,
    });
    if cursor.failed
        || identity != cursor.identity
        || meta.len() < cursor.len
        || (meta.len() == cursor.len && modified != cursor.modified)
    {
        if let Some(old) = previous {
            old.failed = true;
        }
        return Err(());
    }
    cursor.len = meta.len();
    cursor.modified = modified;
    file.seek(SeekFrom::Start(cursor.through)).map_err(|_| ())?;
    let mut reader = BufReader::new(file.take(256 * 1024));
    let mut line = std::mem::take(&mut cursor.partial);
    loop {
        let first = cursor.through == line.len() as u64;
        let n = reader.read_until(b'\n', &mut line).map_err(|_| ())?;
        cursor.through += n as u64;
        if line.len() > crate::services::tui_o::shadow::capture::MAX_PARTIAL_BYTES {
            return Err(());
        }
        if n == 0 || !line.ends_with(b"\n") {
            cursor.partial = line;
            break;
        }
        let row: Value = serde_json::from_slice(&line).map_err(|_| ())?;
        line.clear();
        let row_native = row["sessionId"]
            .as_str()
            .or_else(|| row["session_id"].as_str());
        if (first && row_native != Some(native))
            || row_native.is_some_and(|s| s != native)
            || row["agentId"]
                .as_str()
                .or_else(|| row["agent_id"].as_str())
                .is_some_and(|s| s != id)
        {
            return Err(());
        }
        let time = row["timestamp"]
            .as_str()
            .and_then(|s| s.parse::<DateTime<Utc>>().ok());
        if time.is_none_or(|time| time < at) {
            continue;
        }
        let terminal = cursor.local_command.observe(&row, first)
            || row["type"] == "result"
            || (row["type"] == "system" && row["subtype"] == "turn_duration")
            || (row["type"] == "assistant" && row["message"]["stop_reason"] == "end_turn");
        if cursor.open && cursor.local_command.pending() {
            cursor.local_command = LocalCommand::default();
        }
        if terminal {
            cursor.open = false;
            cursor.terminal = Some(row["is_error"] != true);
        } else if matches!(row["type"].as_str(), Some("user" | "assistant")) {
            cursor.open = true;
            cursor.terminal = None;
        }
    }
    let final_meta = fs::metadata(&path).map_err(|_| ())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (final_meta.dev(), final_meta.ino()) != cursor.identity {
            return Err(());
        }
    }
    if final_meta.len() != cursor.len || final_meta.modified().ok() != Some(cursor.modified) {
        return Err(());
    }
    let result = if cursor.through == cursor.len && cursor.partial.is_empty() {
        cursor.terminal
    } else {
        None
    };
    *previous = Some(cursor);
    Ok(result)
}

/// Incremental child completion evidence for consumers of a verified parent transcript.
#[derive(Default)]
pub struct ChildCompletion {
    cursor: Option<Cursor>,
    terminal: Option<bool>,
}

impl ChildCompletion {
    pub fn read_output(
        parent: &Path,
        native: Option<&str>,
        agent: &str,
        start: u64,
        launched: DateTime<Utc>,
        mut emit: impl FnMut(&Value),
    ) -> Option<(u64, bool)> {
        let (_, mut file) = open_child(parent, agent, "jsonl").ok()?;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut reader = BufReader::new(file);
        let mut offset = start;
        let mut line = Vec::new();
        while offset - start < 256 * 1024 {
            line.clear();
            let limit = crate::services::tui_o::shadow::capture::MAX_PARTIAL_BYTES;
            let n = reader
                .by_ref()
                .take(limit as u64)
                .read_until(b'\n', &mut line)
                .ok()?;
            if !line.ends_with(b"\n") {
                return Some((offset, true));
            }
            offset += n as u64;
            if let Ok(row) = serde_json::from_slice::<Value>(&line)
                && row["agentId"]
                    .as_str()
                    .or_else(|| row["agent_id"].as_str())
                    .is_none_or(|id| id == agent)
                && row["sessionId"]
                    .as_str()
                    .or_else(|| row["session_id"].as_str())
                    .zip(native)
                    .is_none_or(|(id, expected)| id == expected)
                && matches!(row["type"].as_str(), Some("assistant" | "user"))
                && row["timestamp"]
                    .as_str()
                    .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                    .is_none_or(|at| at >= launched)
            {
                emit(&row);
            }
        }
        Some((offset, false))
    }

    pub fn refresh(
        &mut self,
        parent: &Path,
        native: &str,
        agent: &str,
        launched: DateTime<Utc>,
    ) -> Option<bool> {
        if self.terminal.is_none() {
            self.terminal = read_rollout(parent, native, agent, launched, &mut self.cursor)
                .ok()
                .flatten();
        }
        self.terminal
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn local_command_only_completes_an_idle_child() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent.jsonl");
        let child = child_path(&parent, "child", "jsonl").unwrap();
        fs::create_dir_all(child.parent().unwrap()).unwrap();
        let tool = include_str!("../../../../../tests/fixtures/claude_letter_active_tool.jsonl");
        let command =
            include_str!("../../../../../tests/fixtures/claude_letter_local_command.jsonl");
        for (prefix, expected) in [("", Some(true)), (tool, None)] {
            fs::write(&child, format!("{prefix}{command}")).unwrap();
            assert_eq!(
                read_rollout(
                    &parent,
                    "00000000-0000-4000-8000-000091090004",
                    "child",
                    DateTime::UNIX_EPOCH,
                    &mut None
                ),
                Ok(expected)
            );
        }
    }

    #[test]
    fn source_parent_alias_is_allowed_but_child_symlinks_are_rejected() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        let alias = dir.path().join("alias");
        symlink(&real, &alias).unwrap();
        let source = Source {
            session: "fixture".into(),
            channel: 0,
            owner: "fixture".into(),
            host: None,
            nonce: "fixture".into(),
            native: uuid::Uuid::new_v4().to_string(),
            path: alias.join("native.jsonl"),
            file: (0, 0),
            visit: Utc::now(),
            launched: Utc::now(),
        };
        let path = path(&source, "child-a").unwrap();
        let subagents = path.parent().unwrap();
        fs::create_dir_all(subagents).unwrap();
        let row = serde_json::json!({"type":"result","sessionId":source.native,
            "agentId":"child-a","timestamp":source.visit});
        fs::write(&path, format!("{row}\n")).unwrap();
        assert_eq!(
            read(&source, "child-a", source.visit, &mut None),
            Ok(Some(true))
        );

        let other = path.with_file_name("other.jsonl");
        fs::rename(&path, &other).unwrap();
        symlink(&other, &path).unwrap();
        assert!(read(&source, "child-a", source.visit, &mut None).is_err());
        fs::remove_file(&path).unwrap();
        fs::rename(&other, &path).unwrap();

        let redirected = dir.path().join("redirected");
        fs::rename(subagents, &redirected).unwrap();
        symlink(&redirected, subagents).unwrap();
        assert!(read(&source, "child-a", source.visit, &mut None).is_err());
    }
}
