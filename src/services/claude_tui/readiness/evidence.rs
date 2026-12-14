//! Bounded transcript evidence, including the terminal and activity before a completed compact.
use crate::services::tui_turn_state::{
    CompactionStep, IdleCompaction, claude_completed_reply, claude_confirmed_terminal,
    claude_idle_metadata, claude_sidechain_record,
};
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
    Measured,
    PermissionTail,
    Summary,
    Reply,
}
impl End {
    pub(super) fn hard(self) -> bool {
        matches!(self, Self::Hard | Self::Measured)
    }
}
#[derive(Clone)]
pub(super) struct Tail {
    pub stamp: Stamp,
    pub end: End,
    completed_reply: bool,
    pub terminal: u64,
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
    fn unlisted(&mut self, record: &Value) {
        self.empty = false;
        if !IdleCompaction::bookkeeping(record) {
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
        terminal: 0,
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
    let mut after_mode = false;
    let (mut compaction, mut before) = (IdleCompaction::default(), None);
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let record_start = offset;
        offset += line.len() as u64;
        if !line.ends_with(b"\n") {
            return None;
        }
        let record: Value = serde_json::from_slice(&line).ok()?;
        if claude_sidechain_record(&record) {
            line.clear();
            continue;
        }
        if let Some(native) = record["sessionId"]
            .as_str()
            .or_else(|| record["session_id"].as_str())
        {
            if tail.native.as_deref().is_some_and(|seen| seen != native) {
                return None;
            }
            tail.native = Some(native.into());
        }
        let step = compaction.step(&record);
        if start > 0
            && bytes == 256 * 1024
            && tail.terminal == 0
            && (step == CompactionStep::Open
                || (step == CompactionStep::Outside && IdleCompaction::fragment(&record)))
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
            CompactionStep::Quiet if record["type"] != "permission-mode" => {
                after_mode = record["type"] == "mode";
                line.clear();
                continue;
            }
            CompactionStep::Broken => before = None,
            _ => {}
        }
        let ended = tail.end != End::None;
        let completed_reply = claude_completed_reply(&record);
        let confirmed = claude_confirmed_terminal(&record);
        tail.completed_reply = completed_reply
            || (tail.completed_reply && (claude_idle_metadata(&record) || confirmed));
        match record["type"].as_str()? {
            "result" => {
                tail.end = End::Hard;
                tail.terminal = offset;
                tail.empty = false;
            }
            "system" => match record["subtype"].as_str() {
                Some("turn_duration") => {
                    tail.end = if confirmed { End::Measured } else { End::Hard };
                    tail.terminal = offset;
                    tail.empty = false;
                }
                Some("stop_hook_summary") => {
                    tail.continues = record["preventedContinuation"] == false
                        && (record["hookAdditionalContext"].as_array())
                            .is_some_and(|context| !context.is_empty());
                    tail.end = End::Summary;
                    tail.terminal = offset;
                    tail.empty = false;
                }
                Some("init") => {
                    tail.end = End::None;
                }
                _ if claude_idle_metadata(&record) => {}
                _ => tail.unlisted(&record),
            },
            kind if kind != "permission-mode" && claude_idle_metadata(&record) => {}
            "user" | "assistant" => {
                tail.empty = false;
                tail.activity = offset;
                tail.activity_start = record_start;
                tail.activity_at = timestamp(&record);
                let content = &record["message"]["content"];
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
                } else if record["type"] == "user"
                    && text.as_deref().is_some_and(|text| {
                        matches!(
                            text,
                            "[Request interrupted by user]"
                                | "[Request interrupted by user for tool use]"
                        )
                    })
                {
                    tail.terminal = offset;
                    End::Hard
                } else {
                    End::None
                };
                if record["type"] == "assistant" {
                    tail.assistant = text;
                }
            }
            "permission-mode" => {
                let completed = tail.end == End::Reply || (tail.end.hard() && tail.completed_reply);
                if !after_mode && !completed {
                    if matches!(tail.end, End::Measured | End::PermissionTail) {
                        tail.end = End::PermissionTail;
                    } else {
                        tail.end = End::None;
                        tail.terminal = 0;
                    }
                }
                tail.empty = false;
                tail.barrier = offset;
            }
            "progress" => {
                tail.empty = false;
                tail.activity = offset;
                tail.activity_start = record_start;
                tail.activity_at = timestamp(&record);
                tail.end = End::None;
            }
            _ => tail.unlisted(&record),
        }
        if ended && tail.end == End::None {
            let kind = |key: &str| record[key].as_str().unwrap_or("-").to_owned();
            tail.cleared_by = Some(format!("{}/{}", kind("type"), kind("subtype")));
        }
        after_mode = record["type"] == "mode";
        line.clear();
    }
    if Stamp::read(path).as_ref() != Some(&tail.stamp) {
        return None;
    }
    Some(tail)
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
        if claude_sidechain_record(&record) {
            line.clear();
            continue;
        }
        if record["sessionId"]
            .as_str()
            .or_else(|| record["session_id"].as_str())
            .is_some_and(|seen| seen != native)
        {
            return None;
        }
        if matches!(
            record["type"].as_str(),
            Some("user" | "assistant" | "progress")
        ) && after.is_none_or(|at| timestamp(&record).is_some_and(|seen| seen > at))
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
