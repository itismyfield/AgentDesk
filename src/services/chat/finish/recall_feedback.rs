use std::collections::VecDeque;

use serde_json::Value;

use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};

pub(in super::super) struct RecallFeedbackTurnAnalysis {
    pub recall_count: usize,
    pub manual_feedback_count: usize,
    pub manual_covered_recall_count: usize,
}

#[derive(Debug, Clone)]
struct PendingToolCall {
    name: String,
    input: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MementoToolKind {
    Recall,
    ToolFeedback,
}

#[derive(Debug, Clone)]
struct CompletedMementoToolCall {
    kind: MementoToolKind,
    input: String,
    output: String,
    completed_at: usize,
}

#[derive(Debug, Clone)]
struct Observation {
    completed_at: usize,
    search_event_id: Option<String>,
    fragment_ids: Vec<String>,
}

pub(in super::super) fn analyze_recall_feedback_turn(
    events: &[SessionTranscriptEvent],
) -> RecallFeedbackTurnAnalysis {
    let completed_calls = completed_memento_tool_calls(events);
    let recalls = completed_calls
        .iter()
        .filter_map(|call| match call.kind {
            MementoToolKind::Recall => Some(parse_recall_observation(call)),
            MementoToolKind::ToolFeedback => None,
        })
        .collect::<Vec<_>>();
    let feedbacks = completed_calls
        .iter()
        .filter_map(|call| match call.kind {
            MementoToolKind::ToolFeedback => parse_tool_feedback_observation(call),
            MementoToolKind::Recall => None,
        })
        .collect::<Vec<_>>();

    let mut matched_recalls = vec![false; recalls.len()];
    for feedback in &feedbacks {
        if let Some(index) = find_matching_recall(&recalls, &matched_recalls, feedback) {
            matched_recalls[index] = true;
        }
    }

    RecallFeedbackTurnAnalysis {
        recall_count: recalls.len(),
        manual_feedback_count: feedbacks.len(),
        manual_covered_recall_count: matched_recalls
            .into_iter()
            .filter(|matched| *matched)
            .count(),
    }
}

pub(in super::super) fn transcript_contains_explicit_memento_tool_call(
    events: &[SessionTranscriptEvent],
) -> bool {
    events.iter().any(|event| {
        matches!(
            event.kind,
            SessionTranscriptEventKind::ToolUse
                | SessionTranscriptEventKind::ToolResult
                | SessionTranscriptEventKind::Error
        ) && event
            .tool_name
            .as_deref()
            .and_then(explicit_memento_tool_kind)
            .is_some()
    })
}

fn completed_memento_tool_calls(
    events: &[SessionTranscriptEvent],
) -> Vec<CompletedMementoToolCall> {
    let mut pending = VecDeque::<PendingToolCall>::new();
    let mut completed = Vec::new();

    for (index, event) in events.iter().enumerate() {
        match event.kind {
            SessionTranscriptEventKind::ToolUse => {
                pending.push_back(PendingToolCall {
                    name: event.tool_name.clone().unwrap_or_default(),
                    input: event.content.clone(),
                });
            }
            SessionTranscriptEventKind::ToolResult | SessionTranscriptEventKind::Error => {
                let Some(pending_call) = pending.pop_front() else {
                    continue;
                };
                if event.is_error || event.kind == SessionTranscriptEventKind::Error {
                    continue;
                }
                let tool_name = event
                    .tool_name
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or(&pending_call.name);
                let Some(kind) = canonical_memento_tool_kind(tool_name) else {
                    continue;
                };
                completed.push(CompletedMementoToolCall {
                    kind,
                    input: pending_call.input,
                    output: event.content.clone(),
                    completed_at: index,
                });
            }
            _ => {}
        }
    }

    completed
}

fn parse_recall_observation(call: &CompletedMementoToolCall) -> Observation {
    let payload = serde_json::from_str::<Value>(&call.output).unwrap_or(Value::Null);
    Observation {
        completed_at: call.completed_at,
        search_event_id: string_field(
            &payload,
            &["_searchEventId", "searchEventId", "search_event_id"],
        ),
        fragment_ids: recall_fragment_ids(&payload),
    }
}

fn parse_tool_feedback_observation(call: &CompletedMementoToolCall) -> Option<Observation> {
    let payload = serde_json::from_str::<Value>(&call.input).ok()?;
    let tool_name = string_field(&payload, &["tool_name", "toolName"])?;
    if canonical_memento_tool_kind(&tool_name) != Some(MementoToolKind::Recall) {
        return None;
    }

    Some(Observation {
        completed_at: call.completed_at,
        search_event_id: string_field(&payload, &["search_event_id", "searchEventId"]),
        fragment_ids: string_array_field(&payload, &["fragment_ids", "fragmentIds"]),
    })
}

fn find_matching_recall(
    recalls: &[Observation],
    matched_recalls: &[bool],
    feedback: &Observation,
) -> Option<usize> {
    let latest = |same: &dyn Fn(&Observation) -> bool| {
        recalls.iter().enumerate().rposition(|(index, recall)| {
            !matched_recalls[index] && recall.completed_at < feedback.completed_at && same(recall)
        })
    };
    let (event, fragments) = (&feedback.search_event_id, &feedback.fragment_ids);
    latest(&|recall| event.is_some() && recall.search_event_id == *event)
        .or_else(|| latest(&|recall| recall.fragment_ids.iter().any(|id| fragments.contains(id))))
        .or_else(|| latest(&|_| true))
}

fn canonical_memento_tool_kind(name: &str) -> Option<MementoToolKind> {
    match name.trim().to_ascii_lowercase().as_str() {
        "context" | "recall" => Some(MementoToolKind::Recall),
        "tool_feedback" => Some(MementoToolKind::ToolFeedback),
        _ => explicit_memento_tool_kind(name),
    }
}

fn explicit_memento_tool_kind(name: &str) -> Option<MementoToolKind> {
    let normalized = name.trim().to_ascii_lowercase();
    let segments = normalized.split("__").collect::<Vec<_>>();
    if segments.len() < 2 || !segments.iter().any(|segment| *segment == "memento") {
        return None;
    }
    match segments.last().copied() {
        Some("context") | Some("recall") => Some(MementoToolKind::Recall),
        Some("tool_feedback") => Some(MementoToolKind::ToolFeedback),
        _ => None,
    }
}

fn recall_fragment_ids(payload: &Value) -> Vec<String> {
    if let Some(fragments) = payload.get("fragments").and_then(Value::as_array) {
        let ids = fragments
            .iter()
            .filter_map(|fragment| {
                fragment
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToString::to_string)
            })
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            return ids;
        }
    }

    string_array_field(payload, &["fragment_ids", "fragmentIds"])
}

fn string_field(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        payload
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    })
}

fn string_array_field(payload: &Value, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_array))
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}
