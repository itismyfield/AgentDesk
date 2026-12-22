//! Complete root records only; the screen and file age never establish activity.
use super::source::{Source, Stamp};
use crate::services::agent_protocol::claude_record::LocalCommand;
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub stamp: Stamp,
    pub turn: Option<Turn>,
    pub uses: HashMap<String, Invocation>,
    pub results: HashSet<String>,
    pub local_command: LocalCommand,
    pub standalone_local: bool,
    pub terminal: u64,
    pub progress: Option<(u64, DateTime<Utc>)>,
    pub through: u64,
    pub partial: Vec<u8>,
    pub children: super::background::Children,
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
        progress: None,
        through: 0,
        partial: Vec::new(),
        children: Default::default(),
    });
    if stamp.len < frame.stamp.len
        || (stamp.len == frame.stamp.len && stamp.modified != frame.stamp.modified)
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
            && (frame.progress.is_some() || frame.uses.keys().any(|id| !frame.results.contains(id)))
        {
            frame.local_command = LocalCommand::default();
            continue;
        }
        let terminal = local_end
            || row["type"] == "result"
            || (row["type"] == "system" && row["subtype"] == "turn_duration")
            || interrupted;
        if terminal {
            frame.terminal = offset;
            frame.uses.clear();
            frame.progress = None;
            continue;
        }
        if row["type"] == "user" && results.is_empty() && row["isMeta"] != true {
            frame.turn = time(&row).map(|at| Turn {
                floor,
                prompt: row["promptId"]
                    .as_str()
                    .or_else(|| row["uuid"].as_str())
                    .map(str::to_owned),
                at,
            });
            frame.uses.clear();
            frame.results.clear();
            frame.terminal = 0;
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
#[test]
fn local_command_closes_remote_letter_even_across_reads() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    let transcript = include_str!("../../../../tests/fixtures/claude_letter_local_command.jsonl");
    let (prompt, output) = transcript.split_once('\n').unwrap();
    for prefix in [format!("{prompt}\n"), String::new()] {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let meta = file.as_file().metadata().unwrap();
        let source = Source {
            session: "fixture".into(),
            channel: 0,
            owner: "fixture".into(),
            host: None,
            nonce: "fixture".into(),
            native: "010fc561-79d3-414b-86db-2c86b8acb843".into(),
            path: file.path().into(),
            file: (meta.dev(), meta.ino()),
            visit: Utc::now(),
        };
        file.write_all(prefix.as_bytes()).unwrap();
        let frame = read(&source, None).unwrap();
        assert_eq!(frame.turn.is_some(), !prefix.is_empty());
        file.write_all(output.as_bytes()).unwrap();
        let frame = read(&source, Some(frame)).unwrap();
        assert_eq!(frame.terminal, frame.through);
        assert_eq!(
            super::foreground(&super::Entry::default(), &frame, Utc::now(), false, false),
            super::Foreground::Idle
        );
        assert_eq!(
            crate::services::tui_turn_state::observe_claude_jsonl_turn_state(file.path()),
            crate::services::tui_turn_state::TuiTurnState::Idle
        );
        let tool = serde_json::json!({"type":"assistant","timestamp":"2026-12-22T05:16:52.769Z",
            "message":{"content":[{"type":"tool_use","id":"running","name":"Bash"}]}});
        writeln!(file, "{tool}").unwrap();
        file.write_all(transcript.as_bytes()).unwrap();
        let frame = read(&source, Some(frame)).unwrap();
        assert_eq!(frame.terminal, 0);
        assert!(frame.uses.contains_key("running"));
    }
}
