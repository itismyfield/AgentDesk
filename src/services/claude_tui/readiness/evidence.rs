//! Bounded transcript evidence, including the terminal and activity before a completed compact.
use crate::services::agent_protocol::claude_record::{
    ClaudeKind as Kind, ClaudeRecord, LocalCommand,
};
use crate::services::tui_turn_state::{CompactionStep, IdleCompaction, claude_interrupt_text};
use serde_json::Value;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub file: (u64, u64),
    pub len: u64,
    modified: Option<SystemTime>,
}
impl Stamp {
    pub(super) fn read(path: &Path) -> Option<Self> {
        Self::of(&std::fs::metadata(path).ok()?)
    }
    pub(super) fn of(meta: &std::fs::Metadata) -> Option<Self> {
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let file = (0, 0);
        Some(Self {
            file,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    None,
    Hard,
    Summary,
    Reply,
    Failed,
}
#[derive(Clone)]
pub(super) struct Tail {
    pub stamp: Stamp,
    pub end: End,
    completed_reply: bool,
    confirmed: bool,
    pub terminal: u64,
    pub control_end: u64,
    pub activity: u64,
    pub activity_start: u64,
    pub assistant: Option<String>,
    pub activity_at: Option<chrono::DateTime<chrono::Utc>>,
    pub empty: bool,
    pub native: Option<String>,
    /// Where the read began, and the end of the newest `permission-mode` record.
    pub from: u64,
    pub barrier: u64,
    /// The newest record that cleared an end, logged when an unproven wait retains its input.
    pub cleared_by: Option<String>,
    /// The newest Stop summary handed the turn more context: Claude continues it.
    continues: bool,
}
impl Tail {
    fn unlisted(&mut self, record: ClaudeRecord<'_>) {
        self.empty = false;
        if !record.bookkeeping() {
            self.end = End::None;
        }
    }

    /// A resumed start stays open while nothing after `floor` is a turn record or a barrier:
    /// exit and resume metadata is not activity, and history older than `launched` is not ours.
    pub(super) fn quiet_from(&self, floor: u64, launched: chrono::DateTime<chrono::Utc>) -> bool {
        self.from <= floor
            && self.activity <= floor
            && self.barrier <= floor
            && self.activity_at.is_none_or(|seen| seen < launched)
    }

    /// The transcript ends on a Stop summary that continues its turn, even when no hook latch
    /// survived to say so.
    pub(super) fn continuing(&self) -> bool {
        self.end == End::Summary && self.continues
    }
}
pub(super) fn read(path: &Path) -> Option<Tail> {
    read_window(path, 256 * 1024)
}

fn read_window(path: &Path, bytes: u64) -> Option<Tail> {
    let mut file = std::fs::File::open(path).ok()?;
    let stamp = Stamp::of(&file.metadata().ok()?)?;
    let start = stamp.len.saturating_sub(bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut offset = start;
    if start > 0 {
        offset += reader.read_until(b'\n', &mut line).ok()? as u64;
        line.clear();
    }
    let mut tail = Tail {
        stamp,
        end: End::None,
        completed_reply: false,
        confirmed: false,
        terminal: 0,
        control_end: 0,
        activity: 0,
        activity_start: 0,
        assistant: None,
        activity_at: None,
        empty: start == 0,
        native: None,
        from: offset,
        barrier: 0,
        cleared_by: None,
        continues: false,
    };
    let mut local_command = LocalCommand::default();
    let mut after_mode = false;
    let mut control_end = 0;
    let (mut compaction, mut before) = (IdleCompaction::default(), None);
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let record_start = offset;
        offset += line.len() as u64;
        if !line.ends_with(b"\n") {
            return None;
        }
        let record: Value = serde_json::from_slice(&line).ok()?;
        let row = ClaudeRecord::new(&record);
        if row.sidechain {
            line.clear();
            continue;
        }
        let identified = row.record_session(&mut tail.native)?;
        let local_end = local_command.observe(&record, record_start == 0);
        if local_command.pending() && tail.end == End::None && (tail.activity > 0 || start > 0) {
            local_command = LocalCommand::default();
        }
        if local_end || local_output(row) {
            control_end = offset;
        }
        let step = compaction.step(row);
        if start > 0
            && bytes == 256 * 1024
            && tail.terminal == 0
            && (step == CompactionStep::Open
                || (step == CompactionStep::Outside && IdleCompaction::fragment(row)))
        {
            let wider = read_window(path, 1024 * 1024)?;
            return (wider.stamp == tail.stamp).then_some(wider);
        }
        match step {
            CompactionStep::Open => before = Some(tail.clone()),
            CompactionStep::Closed | CompactionStep::ManualClosed => {
                let native = tail.native.take();
                tail = before.take()?;
                tail.native = native;
                after_mode = false;
                line.clear();
                continue;
            }
            CompactionStep::Quiet if row.kind != Kind::PermissionMode => {
                after_mode = row.kind == Kind::Mode;
                line.clear();
                continue;
            }
            CompactionStep::Broken => before = None,
            _ => {}
        }
        let ended = tail.end != End::None;
        let completed_reply = row.completed_reply();
        let preserves_end = row.preserves_turn_end();
        if !preserves_end {
            let confirmed = row.confirmed_terminal();
            tail.confirmed = confirmed && identified;
            tail.completed_reply = completed_reply || (tail.completed_reply && confirmed);
        }
        if matches!(row.kind, Kind::User | Kind::Assistant | Kind::Progress) {
            tail.empty = false;
            tail.activity = offset;
            tail.activity_start = record_start;
            tail.activity_at = timestamp(&record);
        }
        match row.kind {
            kind if local_end || matches!(kind, Kind::Result | Kind::TurnDuration) => {
                tail.end = End::Hard;
                tail.terminal = offset;
                tail.empty = false;
            }
            Kind::StopSummary => {
                tail.continues = record["preventedContinuation"] == false
                    && record["hookAdditionalContext"]
                        .as_array()
                        .is_some_and(|context| !context.is_empty());
                tail.end = End::Summary;
                tail.terminal = offset;
                tail.empty = false;
            }
            Kind::Init | Kind::Progress => tail.end = End::None,
            kind if kind != Kind::PermissionMode && preserves_end => {
                tail.empty &= kind != Kind::Other;
            }
            Kind::User | Kind::Assistant => {
                let content = row.content;
                let text = content.as_str().map(str::to_owned).or_else(|| {
                    let blocks = content.as_array()?;
                    let mut text = String::new();
                    for block in blocks {
                        if block["type"] != "text" {
                            return None;
                        }
                        text.push_str(block["text"].as_str()?);
                    }
                    Some(text)
                });
                tail.end = if completed_reply {
                    tail.terminal = offset;
                    End::Reply
                } else if row.kind == Kind::User
                    && text.as_deref().is_some_and(claude_interrupt_text)
                {
                    tail.terminal = offset;
                    End::Hard
                } else if row.failed_reply(tail.native.as_deref().unwrap_or_default()) {
                    tail.terminal = offset;
                    End::Failed
                } else {
                    End::None
                };
                if row.kind == Kind::Assistant {
                    tail.assistant = text;
                }
            }
            // Claude writes it right after `mode` in its session-state block; only a resume start
            // reads that as a turn starting. Alone it is unread and ends what came before.
            Kind::PermissionMode => {
                let completed = tail.end == End::Reply
                    || (tail.end == End::Hard && tail.completed_reply)
                    || (tail.confirmed && identified);
                if !after_mode && !completed {
                    tail.end = End::None;
                    tail.terminal = 0;
                }
                tail.empty = false;
                tail.barrier = offset;
            }
            Kind::Missing => return None,
            _ => tail.unlisted(row),
        }
        if ended && tail.end == End::None {
            let kind = |key: &str| record[key].as_str().unwrap_or("-").to_owned();
            tail.cleared_by = Some(format!("{}/{}", kind("type"), kind("subtype")));
        }
        after_mode = row.kind == Kind::Mode;
        line.clear();
    }
    if Stamp::read(path).as_ref() != Some(&tail.stamp) {
        return None;
    }
    tail.control_end = control_end;
    Some(tail)
}

fn local_output(row: ClaudeRecord<'_>) -> bool {
    row.kind == Kind::User
        && row.content.as_str().is_some_and(|text| {
            let text = text.trim_start();
            ["<local-command-stdout>", "<local-command-stderr>"]
                .iter()
                .any(|tag| text.starts_with(tag))
        })
}

pub(super) fn turn_failed(path: &Path, opener: u64, terminal: u64, native: &str) -> Option<bool> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(opener)).ok()?;
    let mut failed = false;
    for line in BufReader::new(file.take(terminal.checked_sub(opener)?)).split(b'\n') {
        let record: Value = serde_json::from_slice(&line.ok()?).ok()?;
        let row = ClaudeRecord::new(&record);
        if !row.sidechain && (row.turn_end() || row.root_prompt()) {
            return Some(false);
        }
        if !row.sidechain && matches!(row.kind, Kind::User | Kind::Assistant) {
            failed = row.failed_reply(native);
        }
    }
    Some(failed)
}

type Activity = (u64, u64, Option<chrono::DateTime<chrono::Utc>>);

/// A large assistant row may displace the input from the tail; inspect the turn's prefix too.
pub(super) fn activity_after(
    path: &Path,
    floor: u64,
    terminal: u64,
    native: &str,
    after: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<Activity> {
    use std::io::{Read, Take};
    let mut file = std::fs::File::open(path).ok()?;
    if floor > 0 {
        file.seek(SeekFrom::Start(floor - 1)).ok()?;
        let mut previous = [0];
        file.read_exact(&mut previous).ok()?;
        if previous != [b'\n'] {
            return None;
        }
    }
    file.seek(SeekFrom::Start(floor)).ok()?;
    let bounded: Take<_> = file.take(terminal.checked_sub(floor)?.min(4 * 1024 * 1024));
    let mut reader = BufReader::new(bounded);
    let mut line = Vec::new();
    let mut offset = floor;
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let record_start = offset;
        offset += line.len() as u64;
        if !line.ends_with(b"\n") {
            return None;
        }
        let record: Value = serde_json::from_slice(&line).ok()?;
        let row = ClaudeRecord::new(&record);
        if row.sidechain {
            line.clear();
            continue;
        }
        if row.session_id().is_some_and(|seen| seen != native) {
            return None;
        }
        if matches!(row.kind, Kind::User | Kind::Assistant | Kind::Progress)
            && after.is_none_or(|at| timestamp(&record).is_some_and(|seen| seen > at))
        {
            return Some((record_start, offset, timestamp(&record)));
        }
        line.clear();
    }
    None
}

fn timestamp(record: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    record["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.to_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str =
        include_str!("../../../../tests/fixtures/claude_letter_local_command.jsonl");

    fn end_of(rows: &str) -> End {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), rows).unwrap();
        read(file.path()).unwrap().end
    }

    #[test]
    fn unknown_row_alone_is_not_empty_or_terminal_evidence() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"{\"type\":\"future-bookkeeping-row\"}\n").unwrap();
        let tail = read(file.path()).unwrap();
        assert!(!tail.empty);
        assert_eq!((tail.end, tail.terminal), (End::None, 0));
    }

    #[test]
    fn local_command_during_tool_does_not_prove_readiness() {
        let tool = include_str!("../../../../tests/fixtures/claude_letter_active_tool.jsonl");
        assert_eq!(end_of(&format!("{tool}{COMMAND}")), End::None);
    }

    #[test]
    fn first_local_command_after_session_metadata_proves_readiness() {
        let metadata = concat!(
            r#"{"type":"last-prompt","sessionId":"00000000-0000-4000-8000-000091090004"}"#,
            "\n",
            r#"{"type":"mode","mode":"normal","sessionId":"00000000-0000-4000-8000-000091090004"}"#,
            "\n",
            r#"{"type":"permission-mode","permissionMode":"default","sessionId":"00000000-0000-4000-8000-000091090004"}"#,
            "\n",
        );
        assert_eq!(end_of(metadata), End::None);
        assert_eq!(end_of(&format!("{metadata}{COMMAND}")), End::Hard);
    }
}
