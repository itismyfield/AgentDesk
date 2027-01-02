use super::source::{Source, Stamp};
use crate::services::agent_protocol::claude_record::{ClaudeKind, ClaudeRecord, LocalCommand};
use crate::services::agy_acp::dialect::{Dialect, LONG_IDLE, Wake};
use crate::services::tui_o::shadow::capture::{read_at, update_guard};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
};

const READ_LIMIT: u64 = 4 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Turn {
    pub floor: u64,
    pub prompt: Option<String>,
    pub at: DateTime<Utc>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Invocation {
    pub background: bool,
    pub name: String,
    pub offset: u64,
    pub progress: Option<(u64, DateTime<Utc>)>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Schedule {
    repeating: bool,
    wakes_at: Option<DateTime<Utc>>,
}
impl Schedule {
    fn observe(&mut self, call: &Value, at: DateTime<Utc>) {
        let Some(tool) = call["name"].as_str() else {
            return;
        };
        match Dialect::Claude.wake(tool, &call["input"], at.into()) {
            Some(Wake::Repeating) => self.repeating = true,
            Some(Wake::Once(after)) => {
                let wake = chrono::Duration::from_std(after).ok();
                let wake = wake.and_then(|after| at.checked_add_signed(after));
                self.wakes_at = self.wakes_at.max(wake);
            }
            None => {}
        }
    }
    pub fn holds(&self, quiet: chrono::Duration, now: DateTime<Utc>) -> bool {
        self.wakes_at.is_some_and(|wake| wake > now)
            || (self.repeating && quiet.to_std().is_ok_and(|quiet| quiet < LONG_IDLE))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub stamp: Stamp,
    pub turn: Option<Turn>,
    pub uses: HashMap<String, Invocation>,
    pub results: HashSet<String>,
    pub local_command: LocalCommand,
    pub standalone_local: bool,
    pub terminal: u64,
    pub stopped: u64,
    pub continued: u64,
    pub progress: Option<(u64, DateTime<Utc>)>,
    pub through: u64,
    pub guard: Vec<u8>,
    pub partial: Vec<u8>,
    pub children: super::background::Children,
    pub schedule: Schedule,
}
impl Frame {
    pub(super) fn caught_up(&self) -> bool {
        self.through == self.stamp.len && self.partial.is_empty()
    }
}
fn time(row: &Value) -> Option<DateTime<Utc>> {
    row["timestamp"].as_str()?.parse().ok()
}
pub(super) fn read(source: &Source, previous: Option<Frame>) -> Option<Frame> {
    let stamp = source.stamp()?;
    let mut file = File::open(&source.path).ok()?;
    let opened = crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(&file);
    #[cfg(unix)]
    if opened
        != (crate::services::cluster::stream_relay::SourceFileIdentity::Unix {
            dev: source.file.0,
            ino: source.file.1,
        })
    {
        return None;
    }
    #[cfg(not(unix))]
    let _ = opened;
    let mut frame = previous.unwrap_or_else(|| Frame {
        stamp: stamp.clone(),
        turn: None,
        uses: HashMap::new(),
        results: HashSet::new(),
        local_command: LocalCommand::default(),
        standalone_local: false,
        terminal: 0,
        stopped: 0,
        continued: 0,
        progress: None,
        through: 0,
        guard: Vec::new(),
        partial: Vec::new(),
        children: Default::default(),
        schedule: Schedule::default(),
    });
    let guard_len = frame.guard.len() as u64;
    if stamp.len < frame.stamp.len
        || (guard_len > 0
            && read_at(&file, frame.through - guard_len, guard_len).ok()? != frame.guard)
    {
        return None;
    }
    frame.stamp = stamp;
    file.seek(SeekFrom::Start(frame.through)).ok()?;
    let mut reader = BufReader::new(file.take(READ_LIMIT));
    let mut line = std::mem::take(&mut frame.partial);
    loop {
        let floor = frame.through - line.len() as u64;
        let read = reader.read_until(b'\n', &mut line).ok()?;
        update_guard(&mut frame.guard, &line[line.len() - read..]);
        frame.through += read as u64;
        if line.len() > crate::services::tui_o::shadow::capture::MAX_PARTIAL_BYTES {
            return None;
        }
        if read == 0 || !line.ends_with(b"\n") {
            frame.partial = line;
            break;
        }
        let offset = frame.through;
        let row: Value = serde_json::from_slice(&line).ok()?;
        line.clear();
        if row["sessionId"]
            .as_str()
            .or_else(|| row["session_id"].as_str())
            .is_some_and(|id| id != source.native)
        {
            return None;
        }
        if row["isSidechain"] == true || row["agentId"].is_string() || row["agent_id"].is_string() {
            continue;
        }
        let closed = frame.terminal.max(frame.stopped) > frame.continued;
        let record = ClaudeRecord::new(&row);
        let written = time(&row).unwrap_or(source.launched);
        if record.kind == ClaudeKind::Assistant && written >= source.launched {
            for call in record.blocks_of("tool_use") {
                frame.schedule.observe(call, written);
            }
        }
        if record.native_notification() {
            frame.children.observe_record(frame.turn.as_ref(), &row);
            continue;
        }
        if record.quiet_stop_summary().is_some() {
            frame.stopped = offset;
        } else if matches!(
            record.kind,
            ClaudeKind::User
                | ClaudeKind::Assistant
                | ClaudeKind::Progress
                | ClaudeKind::ApiRequest
                | ClaudeKind::ScheduledFire
                | ClaudeKind::CompactBoundary
                | ClaudeKind::StopSummary
        ) {
            frame.stopped = 0;
        }
        let content = &row["message"]["content"];
        let blocks = content.as_array();
        let invoking = blocks
            .into_iter()
            .flatten()
            .any(|block| block["type"] == "tool_use");
        let results: Vec<_> = blocks
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_result")
            .collect();
        let text = content.as_str().or_else(|| {
            let blocks = content.as_array()?;
            (blocks.len() == 1 && blocks[0]["type"] == "text")
                .then(|| blocks[0]["text"].as_str())
                .flatten()
        });
        let interrupted = text.is_some_and(|s| {
            matches!(
                s,
                "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
            )
        });
        let local_end = frame.local_command.observe(&row, floor == 0);
        frame.standalone_local = local_end && floor == 0;
        if frame.local_command.pending()
            && !closed
            && (frame.turn.is_some() || !frame.uses.is_empty() || frame.progress.is_some())
        {
            frame.local_command = LocalCommand::default();
            continue;
        }
        let terminal = local_end
            || row["type"] == "result"
            || (row["type"] == "system" && row["subtype"] == "turn_duration")
            || interrupted
            || record.failed_reply(&source.native);
        if terminal {
            frame.terminal = offset;
            frame.uses.clear();
            frame.progress = None;
            continue;
        }
        if row["type"] == "user" && results.is_empty() && row["isMeta"] != true {
            if !record.compact_summary {
                frame.turn = time(&row).map(|at| Turn {
                    floor,
                    prompt: row["promptId"]
                        .as_str()
                        .or_else(|| row["uuid"].as_str())
                        .map(str::to_owned),
                    at,
                });
                frame.terminal = 0;
            }
            frame.uses.clear();
            frame.results.clear();
            frame.progress = None;
        }
        if row["type"] == "progress"
            && row["data"]["type"] == "bash_progress"
            && let (Some(turn), Some(at)) = (&frame.turn, time(&row))
            && at >= turn.at
        {
            let reported = row["parentToolUseID"]
                .as_str()
                .or_else(|| row["toolUseID"].as_str());
            let mut candidates = frame.uses.iter_mut().filter(|(id, invocation)| {
                matches!(invocation.name.as_str(), "Bash" | "REPL")
                    && reported.is_none_or(|reported| reported == id.as_str())
            });
            if let Some((id, invocation)) = candidates.next()
                && candidates.next().is_none()
                && !invocation.background
                && (invocation.name == "REPL" || !frame.results.contains(id))
                && invocation.progress.is_none_or(|(_, old)| at >= old)
            {
                invocation.progress = Some((offset, at));
            }
        }
        for block in results {
            let id = block["tool_use_id"].as_str()?;
            if frame.results.len() >= 4096 && !frame.results.contains(id) {
                return None;
            }
            frame.results.insert(id.into());
            if let Some(invocation) = frame.uses.get_mut(id) {
                invocation.progress = None;
                let result = &row["toolUseResult"];
                if invocation.name == "Poll"
                    && row["type"] == "user"
                    && block["is_error"] != true
                    && let Some(events) = result["content"]
                        .as_str()
                        .or_else(|| block["content"].as_str())
                {
                    frame.children.poll_events(events);
                }
            }
        }
        if row["type"] == "assistant" {
            frame.progress = None;
            if frame.terminal > 0 {
                if let Some(turn) = &mut frame.turn {
                    turn.floor = frame.terminal;
                    if let Some(at) = time(&row) {
                        turn.at = at;
                    } else {
                        frame.turn = None;
                    }
                }
                frame.terminal = 0;
                frame.results.clear();
            }
            for block in blocks
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_use")
            {
                let id = block["id"].as_str()?;
                if frame.uses.len() >= 4096 && !frame.uses.contains_key(id) {
                    return None;
                }
                frame.uses.insert(
                    id.into(),
                    Invocation {
                        background: block["input"]["run_in_background"] == true,
                        name: block["name"].as_str().unwrap_or_default().into(),
                        offset,
                        progress: None,
                    },
                );
            }
            if row["message"]["stop_reason"].is_null() && !invoking {
                frame.progress = time(&row).map(|at| (offset, at));
            }
        }
        frame.children.observe_record(frame.turn.as_ref(), &row);
    }
    (source.stamp().as_ref() == Some(&frame.stamp)).then_some(frame)
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{Entry, Foreground, foreground};
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn fixture_source(file: &tempfile::NamedTempFile) -> Source {
        let meta = file.as_file().metadata().unwrap();
        Source {
            session: "fixture".into(),
            channel: 0,
            owner: "fixture".into(),
            host: None,
            nonce: "fixture".into(),
            native: "00000000-0000-4000-8000-000091090004".into(),
            path: file.path().into(),
            file: (meta.dev(), meta.ino()),
            visit: Utc::now(),
            stop_since: Utc::now(),
            launched: Utc::now(),
        }
    }

    #[test]
    fn tokens_only_recall_result_keeps_background_clear() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let tool = include_str!("../../../../tests/fixtures/claude_letter_active_tool.jsonl")
            .replace("Bash", "mcp__memento__recall");
        let result = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "running"}]},
            "toolUseResult": {"totalTokens": 42}
        });
        std::fs::write(file.path(), format!("{tool}{result}\n")).unwrap();
        let source = fixture_source(&file);
        let frame = read(&source, None).unwrap();
        assert_eq!(
            frame.children.state(&source),
            super::super::Background::Clear
        );
    }

    #[test]
    fn local_command_closes_remote_letter_even_across_reads() {
        use std::io::Write;
        let transcript =
            include_str!("../../../../tests/fixtures/claude_letter_local_command.jsonl");
        let (prompt, output) = transcript.split_once('\n').unwrap();
        for prefix in [format!("{prompt}\n"), String::new()] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            let source = fixture_source(&file);
            file.write_all(prefix.as_bytes()).unwrap();
            let frame = read(&source, None).unwrap();
            assert_eq!(frame.turn.is_some(), !prefix.is_empty());
            file.write_all(output.as_bytes()).unwrap();
            let frame = read(&source, Some(frame)).unwrap();
            assert_eq!(frame.terminal, frame.through);
            assert_eq!(
                foreground(&Entry::default(), &frame, Utc::now(), false, false),
                Foreground::Idle
            );
            assert_eq!(
                crate::services::tui_turn_state::observe_claude_jsonl_turn_state(file.path()),
                crate::services::tui_turn_state::TuiTurnState::Idle
            );
            let tool = include_str!("../../../../tests/fixtures/claude_letter_active_tool.jsonl")
                .lines()
                .nth(1)
                .unwrap();
            writeln!(file, "{tool}").unwrap();
            file.write_all(transcript.as_bytes()).unwrap();
            let frame = read(&source, Some(frame)).unwrap();
            assert_eq!(frame.terminal, 0);
            assert!(frame.uses.contains_key("running"));
            assert!(
                crate::services::tui_turn_state::observe_claude_jsonl_turn_state(file.path())
                    .is_busy()
            );
        }
    }

    #[test]
    fn local_command_preserves_open_turn_before_during_and_after_tool() {
        use crate::services::tui_turn_state::observe_claude_jsonl_turn_state;
        let command = include_str!("../../../../tests/fixtures/claude_letter_local_command.jsonl");
        let tool = include_str!("../../../../tests/fixtures/claude_letter_active_tool.jsonl");
        let user = tool.lines().next().unwrap();
        let result = serde_json::json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"running"}]}});
        for (prefix, running) in [
            (format!("{user}\n"), false),
            (tool.to_owned(), true),
            (format!("{tool}{result}\n"), false),
        ] {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), format!("{prefix}{command}")).unwrap();
            let source = fixture_source(&file);
            let frame = read(&source, None).unwrap();
            let turn = frame.turn.as_ref().unwrap();
            assert_eq!(turn.prompt.as_deref(), Some("real"));
            assert_eq!(frame.terminal, 0);
            if running {
                assert!(frame.uses.contains_key("running"));
            } else {
                let status = |prompted| {
                    foreground(
                        &Entry::default(),
                        &frame,
                        turn.at + chrono::Duration::seconds(2),
                        false,
                        prompted,
                    )
                };
                assert_eq!(status(true), Foreground::Generating);
                assert_eq!(status(false), Foreground::Submitted);
            }
            assert!(observe_claude_jsonl_turn_state(file.path()).is_busy());
        }
    }
}
