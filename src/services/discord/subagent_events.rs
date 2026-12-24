use crate::services::claude_tui::activity::events::{
    agent_id_from_tool_use_result, summary_from_tool_use_result, tool_use_result_is_async_launch,
};
use crate::services::claude_tui::transcript_tail::find_last_complete_line;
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
        stopped: bool,
        waiting: bool,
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
    const BATCH_BYTES: u64 = 262_144;
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let len = metadata.len();
    let timed = |line: &[u8]| {
        let row: Value = serde_json::from_slice(line).ok()?;
        let at = row["timestamp"].as_str()?.parse::<DateTime<Utc>>().ok()?;
        (row["isSidechain"] != true).then_some((row, at))
    };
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
        start,
        next,
        modified: (next == len).then(|| metadata.modified().ok()).flatten(),
    })
}

fn record_events(row: &Value, offset: u64, at: DateTime<Utc>, events: &mut Vec<Event>) {
    let native = || row["sessionId"].as_str().map(str::to_owned);
    if row["type"] == "user" && row["message"]["content"].is_array() {
        let results = if subagent_parent_tool_use_id(row).is_none() {
            user_status_events(row)
        } else {
            Vec::new()
        };
        for status in results {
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
                    stopped: false,
                    waiting: false,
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
                && row["attachment"]["commandMode"] == "task-notification" =>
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
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed"
            | "done"
            | "finished"
            | "success"
            | "failed"
            | "error"
            | "aborted"
            | "killed"
            | "stopped"
            | "cancelled"
            | "canceled"
    )
}

pub fn notification_is_error(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "aborted" | "killed" | "stopped" | "cancelled" | "canceled"
    )
}

pub(super) fn subagent_parent_tool_use_id(value: &Value) -> Option<String> {
    ["parent_tool_use_id", "parentToolUseId"]
        .into_iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn description_from_tool_use_result(value: &Value) -> Option<String> {
    value
        .get("toolUseResult")?
        .as_object()?
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|desc| !desc.is_empty())
        .map(str::to_string)
}

fn subagent_completion_from_record(
    value: &Value,
) -> Option<(SubagentSummary, Option<String>, Option<String>)> {
    let (summary, agent_id) = summary_from_tool_use_result(value)?;
    let desc = description_from_tool_use_result(value);
    Some((summary, agent_id, desc))
}

fn idful_tool_result_close_events(block: &Value, is_error: bool) -> Option<Vec<StatusEvent>> {
    let id = block
        .get("tool_use_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    Some(vec![
        StatusEvent::ToolEnd { success: !is_error },
        StatusEvent::SubagentEnd {
            success: !is_error,
            agent_id: None,
            desc: None,
            tool_use_id: Some(id.to_string()),
            summary: None,
            ack_only: !is_error,
        },
    ])
}

fn async_launch_promote_events(
    value: &Value,
    blocks: &[Value],
    idx: usize,
    is_error: bool,
) -> Option<Vec<StatusEvent>> {
    let block = blocks.get(idx)?;
    if is_error {
        return None;
    }
    let record_owns_launch =
        tool_use_result_is_async_launch(value) && Some(idx) == first_idful_tool_result_idx(blocks);
    let is_async_launch = tool_use_result_is_async_launch(block) || record_owns_launch;
    if !is_async_launch {
        return None;
    }
    let tool_use_id = block
        .get("tool_use_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let agent_id = agent_id_from_tool_use_result(block).or_else(|| {
        record_owns_launch
            .then(|| agent_id_from_tool_use_result(value))
            .flatten()
    });
    let desc = tool_use_id
        .as_ref()
        .is_none()
        .then(|| {
            description_from_tool_use_result(block).or_else(|| {
                record_owns_launch
                    .then(|| description_from_tool_use_result(value))
                    .flatten()
            })
        })
        .flatten();
    Some(vec![
        StatusEvent::ToolEnd { success: true },
        StatusEvent::SubagentStart {
            subagent_type: None,
            desc,
            agent_id,
            tool_use_id,
            background: true,
        },
    ])
}

fn first_idful_tool_result_idx(blocks: &[Value]) -> Option<usize> {
    blocks.iter().position(|block| {
        block.get("type").and_then(Value::as_str) == Some("tool_result")
            && block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.trim().is_empty())
    })
}

pub(super) fn user_status_events(value: &Value) -> Vec<StatusEvent> {
    let blocks = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let any_block_aggregate = blocks.iter().any(|block| {
        block.get("type").and_then(Value::as_str) == Some("tool_result")
            && summary_from_tool_use_result(block).is_some()
    });

    let record_summary = if any_block_aggregate {
        None
    } else {
        subagent_completion_from_record(value)
    };
    let record_summary_owner_idx = record_summary
        .as_ref()
        .and_then(|_| first_idful_tool_result_idx(blocks));

    blocks
        .iter()
        .enumerate()
        .flat_map(|(idx, block)| {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                return Vec::new();
            }
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(events) = async_launch_promote_events(value, blocks, idx, is_error) {
                return events;
            }

            let block_completion = subagent_completion_from_record(block);
            let completion = block_completion.or_else(|| {
                if Some(idx) == record_summary_owner_idx {
                    record_summary.clone()
                } else {
                    None
                }
            });

            if let Some((summary, agent_id, desc)) = completion {
                let tool_use_id = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                return vec![
                    StatusEvent::ToolEnd { success: !is_error },
                    StatusEvent::SubagentEnd {
                        success: !is_error,
                        agent_id,
                        desc,
                        tool_use_id,
                        summary: Some(summary),
                        ack_only: false,
                    },
                ];
            }

            idful_tool_result_close_events(block, is_error)
                .unwrap_or_else(|| vec![StatusEvent::ToolEnd { success: !is_error }])
        })
        .collect()
}
