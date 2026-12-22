use super::placeholder_live_events::{
    notification_is_error, notification_is_terminal, status_events_from_json,
};
use adk_runtime::services::discord::tui_task_card;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use crate::services::agent_protocol::{StatusEvent, SubagentSummary};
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
        summary: Option<SubagentSummary>,
    },
}

pub struct Batch {
    pub events: Vec<Event>,
    pub start: u64,
    pub next: u64,
    pub modified: Option<SystemTime>,
}

pub fn read_events(
    path: &Path,
    offset: Option<u64>,
    since: DateTime<Utc>,
) -> std::io::Result<Batch> {
    let metadata = std::fs::metadata(path)?;
    let len = metadata.len();
    let start = offset.filter(|offset| *offset <= len).unwrap_or_default();
    let mut events = Vec::new();
    let next = read_complete_lines(
        path,
        start,
        start.saturating_add(262_144),
        |offset, line| {
            if let Ok(row) = serde_json::from_str::<Value>(line)
                && row["isSidechain"] != true
                && let Some(at) = row["timestamp"]
                    .as_str()
                    .and_then(|t| t.parse::<DateTime<Utc>>().ok())
                && at >= since
            {
                record_events(&row, offset + line.len() as u64, at, &mut events);
            }
        },
    )?;
    Ok(Batch {
        events,
        start,
        next,
        modified: (next == len).then(|| metadata.modified().ok()).flatten(),
    })
}

fn record_events(row: &Value, offset: u64, at: DateTime<Utc>, events: &mut Vec<Event>) {
    let native = || row["sessionId"].as_str().map(str::to_owned);
    if row["type"] == "user" && row["message"]["content"].is_array() {
        for status in status_events_from_json(row) {
            match status {
                StatusEvent::SubagentStart {
                    tool_use_id: Some(tool),
                    agent_id: Some(agent),
                    background: true,
                    desc,
                    ..
                } => events.push(Event::Start {
                    tool,
                    agent,
                    native: native(),
                    offset,
                    resumed: false,
                    at,
                    description: desc.or_else(|| {
                        row["toolUseResult"]["description"]
                            .as_str()
                            .map(str::to_owned)
                    }),
                }),
                StatusEvent::SubagentEnd {
                    tool_use_id: Some(tool),
                    agent_id: agent,
                    success,
                    summary,
                    ack_only: false,
                    ..
                } => events.push(Event::End {
                    tool: Some(tool),
                    agent,
                    notice_uuid: None,
                    at,
                    success,
                    summary,
                }),
                _ => {}
            }
        }
        if row["toolUseResult"]["success"] == true
            && let Some(agent) = row["toolUseResult"]["resumedAgentId"].as_str()
            && let Some(tool) = row["message"]["content"].as_array().and_then(|blocks| {
                blocks
                    .iter()
                    .find_map(|block| block["tool_use_id"].as_str())
            })
        {
            events.push(Event::Start {
                tool: tool.into(),
                agent: agent.into(),
                description: None,
                native: native(),
                offset,
                resumed: true,
                at,
            });
        }
    }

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
                && row["attachment"]["commandMode"] == "task-notification" =>
        {
            row["attachment"]["prompt"].as_str()
        }
        _ => None,
    };
    let Some(text) = text.filter(|text| {
        super::session_notice::injected_prompt_policy::is_start_anchored_task_notification(text)
    }) else {
        return;
    };
    let note = tui_task_card::parse_task_notification(text);
    let waiting = note.summary.as_deref().is_some_and(|summary| {
        summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
            .ends_with(" is waiting on its own background work")
    });
    if note.kind() == "subagent"
        && !waiting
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

pub(crate) fn read_complete_lines(
    path: &Path,
    start: u64,
    limit: u64,
    mut record: impl FnMut(u64, &str),
) -> std::io::Result<u64> {
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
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
