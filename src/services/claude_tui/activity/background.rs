mod child;
use super::{events, source::Source, transcript::Turn};
pub use child::{ChildCompletion, child_description};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Unknown(&'static str),
    ChildPending,
    Clear,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Child {
    pub tool_name: String,
    pub agent_id: Option<String>,
    task_id: Option<String>,
    asynchronous: bool,
    pub subagent: bool,
    pub finished: Option<bool>,
    at: DateTime<Utc>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    child: Child,
    cursor: Option<child::Cursor>,
}
impl Slot {
    fn open(&self, source: &Source) -> bool {
        self.child.finished.is_none() && self.child.at >= source.launched
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stop {
    Agent(String, DateTime<Utc>),
    Task {
        tool: String,
        id: String,
        success: bool,
    },
}
impl Stop {
    fn apply(&self, slots: &mut BTreeMap<(Turn, String), Slot>) -> bool {
        let mut known_agent = false;
        let mut matches = slots.iter_mut().filter(|((_, tool), slot)| {
            let child = &slot.child;
            match self {
                Self::Agent(id, at) => {
                    let same = child.agent_id.as_ref() == Some(id);
                    known_agent |= same;
                    same && child.finished.is_none() && *at >= child.at
                }
                Self::Task {
                    tool: expected, id, ..
                } => {
                    let task = if child.subagent {
                        &child.agent_id
                    } else {
                        &child.task_id
                    };
                    tool == expected && task.as_ref() == Some(id)
                }
            }
        });
        let (Some((_, slot)), None) = (matches.next(), matches.next()) else {
            return known_agent;
        };
        slot.child.finished = Some(match self {
            Self::Agent(..) => true,
            Self::Task { success, .. } => *success,
        });
        true
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Children {
    slots: BTreeMap<(Turn, String), Slot>,
    stops: Vec<Stop>,
    overflow: bool,
    unread: bool,
}
impl Children {
    pub(super) fn merge(&mut self, previous: &Self) {
        self.overflow |= previous.overflow;
        for (key, old) in &previous.slots {
            let slot = self.slots.entry(key.clone()).or_insert_with(|| old.clone());
            slot.child.asynchronous |= old.child.asynchronous;
            if slot.child.task_id.is_none() {
                slot.child.task_id.clone_from(&old.child.task_id);
            }
            if old.child.finished.is_some() {
                slot.child.finished = old.child.finished;
            }
            if let Some(cursor) = &old.cursor
                && slot
                    .cursor
                    .as_ref()
                    .is_none_or(|current| current.through < cursor.through)
            {
                slot.cursor = Some(cursor.clone());
            }
        }
        for stop in &previous.stops {
            self.remember_stop(stop.clone());
        }
        self.reconcile_stops();
    }
    pub(super) fn observe_record(&mut self, turn: Option<&Turn>, row: &Value) {
        let Some(turn) = turn else {
            return;
        };
        let blocks = row["message"]["content"].as_array();
        if row["type"] == "assistant" {
            for block in blocks
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_use")
            {
                let subagent = matches!(block["name"].as_str(), Some("Task" | "Agent"));
                if !subagent && block["input"]["run_in_background"] != true {
                    continue;
                }
                let Some(id) = block["id"]
                    .as_str()
                    .filter(|id| !id.trim().is_empty() && id.trim() == *id)
                else {
                    self.overflow = true;
                    continue;
                };
                let Some(at) = row["timestamp"]
                    .as_str()
                    .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                else {
                    self.overflow = true;
                    continue;
                };
                let key = (turn.clone(), id.to_owned());
                if self
                    .slots
                    .keys()
                    .any(|(old, tool)| tool == id && old != turn)
                {
                    self.overflow = true;
                }
                if self.slots.len() >= 4096 && !self.slots.contains_key(&key) {
                    self.overflow = true;
                    continue;
                }
                self.slots.entry(key).or_insert_with(|| Slot {
                    child: Child {
                        tool_name: block["name"].as_str().unwrap_or("Background").into(),
                        agent_id: None,
                        task_id: None,
                        asynchronous: block["input"]["run_in_background"] == true,
                        subagent,
                        finished: None,
                        at,
                    },
                    cursor: None,
                });
            }
        }
        let results = blocks
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_result")
            .filter_map(|block| Some((block, block["tool_use_id"].as_str()?)));
        for (i, (block, id)) in results.enumerate() {
            let aggregate = if i == 0 && !block["toolUseResult"].is_object() {
                row
            } else {
                block
            };
            let agent = events::agent_id_from_tool_use_result(aggregate);
            let Some(slot) = self.unique_tool(id) else {
                if events::tool_use_result_is_async_launch(aggregate)
                    || agent.is_some()
                    || events::summary_from_tool_use_result(aggregate).is_some()
                {
                    self.overflow = true;
                }
                continue;
            };
            if block["is_error"] == true {
                slot.child.finished = Some(false);
                continue;
            }
            let task = aggregate["toolUseResult"]["backgroundTaskId"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            if events::tool_use_result_is_async_launch(aggregate) || task.is_some() {
                slot.child.asynchronous = true;
                slot.child.agent_id = agent;
                slot.child.task_id = task;
            } else if !slot.child.asynchronous
                || events::summary_from_tool_use_result(aggregate).is_some()
            {
                if slot.child.subagent && slot.child.agent_id.is_none() {
                    slot.child.agent_id = agent;
                }
                slot.child.finished = Some(true);
            }
        }
        if let Some(task) = stopped_task(row)
            && let Some(slot) = self.slots.values_mut().find(|slot| {
                slot.child.finished.is_none()
                    && [&slot.child.task_id, &slot.child.agent_id]
                        .into_iter()
                        .any(|id| id.as_deref() == Some(task))
            })
        {
            slot.child.finished = Some(false);
        }
        let mut agents = std::collections::HashSet::new();
        self.overflow |= self
            .slots
            .values()
            .filter(|slot| slot.child.asynchronous)
            .filter_map(|slot| slot.child.agent_id.as_ref())
            .any(|id| !agents.insert(id));
        if let Some(text) = native_notice(row) {
            self.complete(text);
        }
        let attachment = &row["attachment"];
        if row["type"] == "attachment"
            && attachment["type"] == "poll_events"
            && let Some(events) = attachment["envelopes"].as_array()
        {
            for event in events.iter().filter_map(Value::as_str) {
                self.poll_events(event);
            }
        }
    }
    pub(super) fn poll_events(&mut self, text: &str) {
        let mut rest = text.trim();
        if rest.starts_with("<system>")
            && let Some((_, tail)) = rest.split_once("</system>")
        {
            rest = tail.trim_start();
        }
        while let Some(event) = rest.strip_prefix("<event ")
            && let Some((header, body)) = event.split_once('>')
            && let Some((nonce, kind)) = header
                .strip_prefix("nonce=\"")
                .and_then(|s| s.split_once("\" kind=\""))
            && !nonce.is_empty()
            && !nonce.contains('"')
            && let Some((content, tail)) = body
                .split_once(&format!("</event nonce=\"{nonce}\">"))
                .or_else(|| body.split_once("</event>"))
        {
            if kind.starts_with("task-notification\"") {
                self.complete(content);
            }
            rest = tail.trim_start();
        }
    }
    fn complete(&mut self, text: &str) {
        if let Some(stop) = notice(text) {
            self.remember_stop(stop);
        }
    }
    fn unique_tool(&mut self, id: &str) -> Option<&mut Slot> {
        let mut matches = self.slots.iter_mut().filter(|((_, tool), _)| tool == id);
        let (_, slot) = matches.next()?;
        if matches.next().is_some() {
            self.overflow = true;
            return None;
        }
        Some(slot)
    }
    fn remember_stop(&mut self, stop: Stop) {
        if stop.apply(&mut self.slots) {
            return;
        }
        for old in &mut self.stops {
            match (old, &stop) {
                (Stop::Agent(a, seen), Stop::Agent(b, at)) if a == b => {
                    *seen = (*seen).max(*at);
                    return;
                }
                (a, b) if a == b => return,
                _ => {}
            }
        }
        if self.stops.len() < 4096 {
            self.stops.push(stop);
        } else {
            self.overflow = true;
        }
    }
    pub(super) fn stop(&mut self, source: &Source, payload: &Value, at: DateTime<Utc>) {
        let Some(id) = payload["agent_id"].as_str() else {
            return;
        };
        let Some(expected) = child::path(source, id) else {
            return;
        };
        if payload["agent_transcript_path"]
            .as_str()
            .map(std::path::Path::new)
            == Some(expected.as_path())
        {
            self.remember_stop(Stop::Agent(id.into(), at));
        }
    }
    fn reconcile_stops(&mut self) {
        self.stops.retain(|stop| !stop.apply(&mut self.slots));
    }
    pub(super) fn refresh(&mut self, source: &Source) {
        self.reconcile_stops();
        self.unread = false;
        if self.slots.values().filter(|s| s.open(source)).count() > 32 {
            self.unread = true;
            return;
        }
        for slot in self.slots.values_mut().filter(|s| s.open(source)) {
            if let Some(id) = &slot.child.agent_id {
                match child::read(source, id, slot.child.at, &mut slot.cursor) {
                    Ok(Some(success)) => slot.child.finished = Some(success),
                    Ok(None) => {}
                    Err(()) => self.unread = true,
                }
            }
        }
    }
    pub(super) fn state(&self, source: &Source) -> Background {
        let open = self.slots.values().filter(|s| s.open(source));
        if self.overflow {
            Background::Unknown("overflow")
        } else if self.unread {
            Background::Unknown("unread")
        } else if self.stops.iter().any(|stop| match stop {
            Stop::Agent(..) => true,
            Stop::Task { .. } => false,
        }) {
            Background::Unknown("unmatched_stop")
        } else {
            match open.map(|s| s.child.at).min() {
                None => Background::Clear,
                Some(at) if at < source.visit => Background::Unknown("before_visit"),
                Some(_) => Background::ChildPending,
            }
        }
    }
    pub(super) fn children(&self) -> Vec<Child> {
        if self.overflow {
            Vec::new()
        } else {
            self.slots.values().map(|s| s.child.clone()).collect()
        }
    }
}
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, body) = text.split_once(&format!("<{name}>"))?;
    let (value, _) = body.split_once(&format!("</{name}>"))?;
    Some(value.trim())
}
fn stopped_task(row: &Value) -> Option<&str> {
    let result = &row["toolUseResult"];
    result["task_type"].as_str()?;
    result["task_id"].as_str().filter(|id| !id.is_empty())
}
fn native_notice(row: &Value) -> Option<&str> {
    let native = |record: &Value| record["origin"]["kind"] == "task-notification";
    let content = match row["type"].as_str()? {
        "user" if native(row) || (row["isMeta"] == true && row["origin"]["kind"] != "human") => {
            &row["message"]["content"]
        }
        "attachment"
            if row["attachment"]["type"] == "queued_command" && native(&row["attachment"]) =>
        {
            &row["attachment"]["prompt"]
        }
        _ => return None,
    };
    content
        .as_str()
        .or_else(|| match content.as_array()?.as_slice() {
            [block] if block["type"] == "text" => block["text"].as_str(),
            _ => None,
        })
}
fn notice(text: &str) -> Option<Stop> {
    let text = text
        .trim()
        .strip_prefix("<task-notification>")?
        .split_once("</task-notification>")?
        .0;
    let success = match tag(text, "status")? {
        "completed" | "done" | "finished" | "success" => true,
        "failed" | "error" | "aborted" | "killed" | "stopped" | "cancelled" => false,
        _ => return None,
    };
    Some(Stop::Task {
        tool: tag(text, "tool-use-id")?.into(),
        id: tag(text, "task-id")?.into(),
        success,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Children {
        let at = Utc::now();
        let turn = Turn {
            floor: 1,
            prompt: Some("turn".into()),
            at,
        };
        let mut children = Children::default();
        for id in ["a", "b"] {
            children.slots.insert(
                (turn.clone(), id.into()),
                Slot {
                    child: Child {
                        tool_name: "Agent".into(),
                        agent_id: Some(id.into()),
                        task_id: None,
                        asynchronous: true,
                        subagent: true,
                        finished: None,
                        at,
                    },
                    cursor: None,
                },
            );
        }
        children
    }
    #[test]
    fn only_native_meta_notification_can_close_the_exact_child() {
        let mut children = fixture();
        let turn = children.slots.keys().next().unwrap().0.clone();
        let text = "<task-notification><tool-use-id>a</tool-use-id><task-id>a</task-id><status>completed</status></task-notification>";
        for row in [
            serde_json::json!({"type":"assistant","message":{"content":text}}),
            serde_json::json!({"type":"user","message":{"content":text}}),
            serde_json::json!({"type":"user","isMeta":true,"message":{"content":text.replace("<task-id>a</task-id>", "<task-id>other</task-id>")}}),
        ] {
            children.observe_record(Some(&turn), &row);
            assert!(children.slots.values().all(|s| s.child.finished.is_none()));
        }
        children.observe_record(
            Some(&turn),
            &serde_json::json!({"type":"user","isMeta":true,"message":{"content":text}}),
        );
        assert_eq!(
            children
                .slots
                .iter()
                .find(|((_, tool), _)| tool == "a")
                .unwrap()
                .1
                .child
                .finished,
            Some(true)
        );
        assert!(
            children
                .slots
                .iter()
                .find(|((_, tool), _)| tool == "b")
                .unwrap()
                .1
                .child
                .finished
                .is_none()
        );
    }
}
