use crate::services::agy_acp::relay;
use crate::services::claude_tui::activity::events::{
    agent_id_from_tool_use_result, summary_from_tool_use_result, tool_use_result_is_async_launch,
};
use crate::services::claude_tui::transcript_tail::find_last_complete_line;
use adk_runtime::services::tui_task_card;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::services::agent_protocol::SubagentSummary;

pub enum Event {
    Start {
        tool: String,
        agent: String,
        description: Option<String>,
        native: Option<String>,
        offset: u64,
        resumed: bool,
        at: DateTime<Utc>,
    },
    End {
        tool: Option<String>,
        agent: Option<String>,
        notice_uuid: Option<String>,
        at: DateTime<Utc>,
        success: bool,
        stopped: bool,
        waiting: bool,
        summary: Option<SubagentSummary>,
    },
    Lost {
        tool: String,
    },
}

pub type Runs = HashMap<String, u64>;
pub const CARD_LIFETIME: chrono::TimeDelta = chrono::TimeDelta::hours(24);

pub struct Batch {
    pub events: Vec<Event>,
    pub runs: Runs,
    pub start: u64,
    pub next: u64,
    pub modified: Option<SystemTime>,
}

fn timed(line: &[u8]) -> Option<(Value, DateTime<Utc>)> {
    let row: Value = serde_json::from_slice(line).ok()?;
    let at = row["timestamp"].as_str()?.parse::<DateTime<Utc>>().ok()?;
    (row["isSidechain"] != true).then_some((row, at))
}

pub fn read_events(
    path: &Path,
    offset: Option<u64>,
    since: DateTime<Utc>,
    runs: &Runs,
) -> std::io::Result<Batch> {
    const BATCH_BYTES: u64 = 262_144;
    if let Some(dir) = relay_dir(path) {
        return read_relay(path, dir, offset, since, runs.clone());
    }
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let len = metadata.len();
    let start = match offset {
        None if len > BATCH_BYTES => {
            let (mut boundary, mut first) = (None, None);
            find_last_complete_line(&mut file, len, |end, line| {
                first.get_or_insert(end);
                let (row, at) = timed(line)?;
                if at >= since {
                    first = Some(end - line.len() as u64 - 1);
                    boundary = None;
                } else if matches!(row["type"].as_str(), Some("assistant" | "user")) {
                    let last = *boundary.get_or_insert(end);
                    return first.filter(|_| last - end >= BATCH_BYTES / 4);
                }
                None
            })?
            .or(first)
            .unwrap_or(0)
            .saturating_sub(BATCH_BYTES / 4)
        }
        _ => offset.filter(|offset| *offset <= len).unwrap_or_default(),
    };
    let mut events = Vec::new();
    let limit = start.saturating_add(BATCH_BYTES);
    let next = read_complete_lines(file, start, limit, |offset, line| {
        if let Some((row, at)) = timed(line.as_bytes())
            && at >= since
        {
            record_events(&row, offset + line.len() as u64, at, &mut events);
        }
    })?;
    Ok(Batch {
        events,
        runs: Runs::default(),
        start,
        next,
        modified: (next == len).then(|| metadata.modified().ok()).flatten(),
    })
}

pub fn relay_dir(path: &Path) -> Option<&Path> {
    path.parent()
        .filter(|_| path.file_name().is_some_and(|name| name == relay::LOG))
}

fn read_relay(
    path: &Path,
    dir: &Path,
    offset: Option<u64>,
    since: DateTime<Utc>,
    mut runs: Runs,
) -> std::io::Result<Batch> {
    let metadata = std::fs::metadata(path)?;
    let mut log = relay::Prefix::at(dir, offset.unwrap_or_default())?;
    let (start, end) = (log.position(), log.durable_end()?);
    let mut events = Vec::new();
    while let Some(entry) = log.next_until(end)? {
        relay_event(&entry, since, &mut runs, &mut events);
    }
    Ok(Batch {
        events,
        runs,
        start,
        next: end,
        modified: (end == metadata.len())
            .then(|| metadata.modified().ok())
            .flatten(),
    })
}

fn relay_event(
    entry: &relay::Entry,
    since: DateTime<Utc>,
    runs: &mut Runs,
    events: &mut Vec<Event>,
) -> Option<()> {
    let run = |agent: &str, start: u64| format!("{agent}@{start}");
    let raw = match &entry.record {
        relay::Record::Inbound { raw, .. } => raw,
        relay::Record::Exit { .. } | relay::Record::Seal => {
            for (agent, start) in runs.drain() {
                let tool = run(&agent, start);
                close_run(events, since, &tool, Event::Lost { tool: tool.clone() });
            }
            return None;
        }
        _ => return None,
    };
    let frame: Value = serde_json::from_slice(raw).ok()?;
    let params = &frame["params"];
    let update = &params["update"];
    let from_child = params["sessionId"].as_str()?.contains(":subagent:");
    if from_child || update["sessionUpdate"] != "subagent_update" {
        return None;
    }
    let agent = update["sessionId"].as_str()?.to_owned();
    let at = DateTime::from_timestamp_millis(entry.observed_ms?)?;
    let state = &update["state"];
    let (state, reason) = (state["state"].as_str()?, state["stopReason"].as_str());
    if matches!(state, "running" | "requires_action") {
        let offset = entry.span.start;
        if !runs.contains_key(&agent) {
            runs.insert(agent.clone(), offset);
            if at >= since - CARD_LIFETIME {
                events.push(Event::Start {
                    tool: run(&agent, offset),
                    agent,
                    description: None,
                    native: None,
                    offset,
                    resumed: false,
                    at,
                });
            }
        }
        return Some(());
    }
    if !matches!(state, "idle" | "unknown") {
        return None;
    }
    let tool = run(&agent, runs.remove(&agent)?);
    let event = match reason.filter(|_| state == "idle") {
        Some(reason @ ("end_turn" | "error" | "cancelled")) => Event::End {
            tool: Some(tool.clone()),
            agent: Some(agent),
            notice_uuid: None,
            at,
            success: reason == "end_turn",
            stopped: reason == "cancelled",
            waiting: false,
            summary: None,
        },
        _ => Event::Lost { tool: tool.clone() },
    };
    close_run(events, since, &tool, event);
    Some(())
}

fn close_run(events: &mut Vec<Event>, since: DateTime<Utc>, run: &str, end: Event) {
    events.retain(
        |event| !matches!(event, Event::Start { tool, at, .. } if tool == run && *at < since),
    );
    events.push(end);
}

pub fn native_session(log: &Path) -> std::io::Result<Option<(String, PathBuf)>> {
    let Some(dir) = relay_dir(log) else {
        return Ok(None);
    };
    let mut log = relay::Prefix::at(dir, 0)?;
    let end = log.durable_end()?;
    let mut cwd = None;
    while let Some(entry) = log.next_until(end)? {
        let relay::Record::Accepted { action, .. } = entry.record else {
            continue;
        };
        let frame: Value = serde_json::from_slice(&action.raw)?;
        let params = &frame["params"];
        cwd = params["cwd"].as_str().map(PathBuf::from).or(cwd);
        if frame["method"] == "session/prompt" {
            return Ok(params["sessionId"].as_str().map(str::to_owned).zip(cwd));
        }
    }
    Ok(None)
}

pub fn recorded_launch(
    path: &Path,
    offset: u64,
    launched: DateTime<Utc>,
    agent: &str,
    tool: &str,
) -> std::io::Result<Option<Event>> {
    let mut file = std::fs::File::open(path)?;
    if offset == 0 || offset > file.metadata()?.len() {
        return Ok(None);
    }
    if let Some(dir) = relay_dir(path) {
        let mut log = relay::Prefix::at(dir, offset)?;
        let end = log.durable_end()?;
        let mut events = Vec::new();
        if let Some(entry) = log.next_until(end)? {
            relay_event(&entry, launched, &mut Runs::default(), &mut events);
        }
        return Ok(events.into_iter().find(|event| {
            matches!(event, Event::Start { agent: a, tool: t, .. } if a == agent && t == tool)
        }));
    }
    find_last_complete_line(&mut file, offset, |end, line| {
        let mut events = Vec::new();
        if end == offset && let Some((row, at)) = timed(line) && at == launched {
            record_events(&row, end, launched, &mut events);
        }
        Some(events.into_iter().find(|event| matches!(event, Event::Start { agent: a, tool: t, .. } if a == agent && t == tool)))
    }).map(Option::flatten)
}

fn record_events(row: &Value, offset: u64, at: DateTime<Utc>, events: &mut Vec<Event>) {
    if row["type"] == "user"
        && let Some(blocks) = row["message"]["content"].as_array()
    {
        if subagent_parent_tool_use_id(row).is_none() {
            record_tool_results(row, blocks, offset, at, events);
        }
        if row["toolUseResult"]["success"] == true
            && let Some(agent) = row["toolUseResult"]["resumedAgentId"].as_str()
            && let Some(tool) = blocks
                .iter()
                .find_map(|block| block["tool_use_id"].as_str())
        {
            events.push(Event::Start {
                tool: tool.into(),
                agent: agent.into(),
                description: None,
                native: row["sessionId"].as_str().map(str::to_owned),
                offset,
                resumed: true,
                at,
            });
        }
    }

    let Some(note) = task_notice(row) else {
        return;
    };
    let waiting = notice_is_waiting(&note);
    if note.kind() == "subagent"
        && let Some(status) = note.status.filter(|s| notification_is_terminal(s))
    {
        events.push(Event::End {
            tool: note.tool_use_id,
            agent: note.task_id,
            notice_uuid: row["uuid"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            at,
            success: !notification_is_error(&status),
            stopped: tui_task_card::notice_title(&status, "").0 == "🛑",
            waiting,
            summary: Some(SubagentSummary {
                tool_count: note.tool_uses.and_then(|n| n.parse().ok()),
                tokens: note.subagent_tokens.and_then(|n| n.parse().ok()),
                duration_secs: note
                    .duration_ms
                    .and_then(|n| n.parse::<u64>().ok())
                    .map(|ms| ms.div_ceil(1000)),
            }),
        });
    }
}

pub(crate) fn task_notice(row: &Value) -> Option<tui_task_card::TaskNotification> {
    let origin = &row["origin"]["kind"];
    let native_notice = row["type"] == "user" && origin == "task-notification";
    let text = match row["type"].as_str() {
        Some("user") if native_notice || (row["isMeta"] == true && origin != "human") => {
            let content = &row["message"]["content"];
            content
                .as_str()
                .or_else(|| content.as_array()?.first()?["text"].as_str())
        }
        Some("attachment")
            if row["attachment"]["type"] == "queued_command"
                && (row["attachment"]["commandMode"] == "task-notification"
                    || row["attachment"]["origin"]["kind"] == "task-notification") =>
        {
            row["attachment"]["prompt"].as_str()
        }
        _ => None,
    };
    text.filter(|text| {
        super::session_notice::injected_prompt_policy::is_start_anchored_task_notification(text)
    })
    .map(tui_task_card::parse_task_notification)
}

pub(crate) fn notice_is_waiting(note: &tui_task_card::TaskNotification) -> bool {
    note.summary.as_deref().is_some_and(|summary| {
        summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
            .ends_with(" is waiting on its own background work")
    })
}

pub(crate) fn read_complete_lines(
    file: std::fs::File,
    start: u64,
    limit: u64,
    mut record: impl FnMut(u64, &str),
) -> std::io::Result<u64> {
    let mut reader = std::io::BufReader::new(file);
    let mut offset = start.saturating_sub(1);
    reader.seek(SeekFrom::Start(offset))?;
    let mut line = Vec::new();
    if start > 0 {
        let read = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(start);
        }
        offset += read as u64;
    }
    while offset < limit {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        if let Ok(line) = std::str::from_utf8(&line) {
            record(offset, line);
        }
        offset += read as u64;
    }
    Ok(offset)
}

pub fn terminal_status(success: bool, stopped: bool) -> &'static str {
    match (success, stopped) {
        (true, _) => "완료",
        (_, true) => "멈춤",
        _ => "실패",
    }
}

pub fn notification_is_terminal(status: &str) -> bool {
    notification_is_error(status)
        || matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "completed" | "done" | "finished" | "success"
        )
}

pub fn notification_is_error(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "aborted" | "killed" | "stopped" | "cancelled" | "canceled"
    )
}

fn subagent_parent_tool_use_id(value: &Value) -> Option<&str> {
    ["parent_tool_use_id", "parentToolUseId"]
        .into_iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

fn record_tool_results(
    row: &Value,
    blocks: &[Value],
    offset: u64,
    at: DateTime<Utc>,
    events: &mut Vec<Event>,
) {
    let tool_id = |block: &Value| {
        block["tool_use_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    };
    let results = || blocks.iter().filter(|block| block["type"] == "tool_result");
    let mut row_free = true;
    let row_launched = tool_use_result_is_async_launch(row);
    let mut row_summary = if results().any(|block| summary_from_tool_use_result(block).is_some()) {
        None
    } else {
        summary_from_tool_use_result(row)
    };
    for block in results() {
        let success = block["is_error"] != true;
        let tool = tool_id(block);
        let owns_row = tool.is_some() && std::mem::take(&mut row_free);
        if success && (tool_use_result_is_async_launch(block) || owns_row && row_launched) {
            let agent = agent_id_from_tool_use_result(block).or_else(|| {
                (owns_row && row_launched)
                    .then(|| agent_id_from_tool_use_result(row))
                    .flatten()
            });
            if let (Some(tool), Some(agent)) = (tool, agent) {
                events.push(Event::Start {
                    tool,
                    agent,
                    description: row["toolUseResult"]["description"]
                        .as_str()
                        .map(str::to_owned),
                    native: row["sessionId"].as_str().map(str::to_owned),
                    offset,
                    resumed: false,
                    at,
                });
            }
            continue;
        }
        let (tool, agent, summary) = match summary_from_tool_use_result(block)
            .or_else(|| owns_row.then(|| row_summary.take()).flatten())
        {
            Some((summary, agent)) => (
                block["tool_use_id"].as_str().map(str::to_owned),
                agent,
                Some(summary),
            ),
            None if success => continue,
            None => (tool, None, None),
        };
        if tool.is_some() {
            events.push(Event::End {
                tool,
                agent,
                notice_uuid: None,
                at,
                success,
                stopped: false,
                waiting: false,
                summary,
            });
        }
    }
}
