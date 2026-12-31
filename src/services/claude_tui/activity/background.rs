mod child;
use super::{events, source::Source, transcript::Turn};
pub use child::{ChildCompletion, child_description};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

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
    at: Option<DateTime<Utc>>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    child: Child,
    cursor: Option<child::Cursor>,
}
impl Slot {
    fn open(&self, source: &Source) -> bool {
        self.child.finished.is_none() && self.child.at.is_none_or(|at| at >= source.launched)
    }
    fn accepts(&self, task: Option<&str>, agent: Option<&str>) -> bool {
        let agrees = |known: &Option<String>, incoming: Option<&str>| {
            known.as_deref().zip(incoming).is_none_or(|(a, b)| a == b)
        };
        agrees(&self.child.task_id, task) && agrees(&self.child.agent_id, agent)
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
    fn apply(&self, slots: &mut Slots) -> bool {
        let mut known_agent = false;
        let mut matches = slots.iter_mut().filter(|((_, tool), slot)| {
            let child = &slot.child;
            match self {
                Self::Agent(id, at) => {
                    let same = child.agent_id.as_ref() == Some(id);
                    known_agent |= same && (child.finished.is_some() || child.at.is_some());
                    same && child.finished.is_none() && child.at.is_some_and(|start| *at >= start)
                }
                Self::Task {
                    tool: expected, id, ..
                } => {
                    let task = child.task_id.as_ref().or(child.agent_id.as_ref());
                    tool == expected && task == Some(id)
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
type Slots = BTreeMap<(Option<Turn>, String), Slot>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Children {
    slots: Slots,
    stops: Vec<Stop>,
    lost: bool,
    unread: bool,
}
impl Children {
    pub(crate) fn observe_in_turn(&mut self, row: &Value) {
        self.observe_record(None, row);
    }

    pub(crate) fn has_running_subagent(&self) -> bool {
        !self.overflow()
            && self
                .slots
                .values()
                .any(|s| s.child.subagent && s.child.finished.is_none())
    }

    pub(super) fn merge(&mut self, previous: &Self) {
        self.lost |= previous.lost;
        for (key, old) in &previous.slots {
            let slot = self.slots.entry(key.clone()).or_insert_with(|| old.clone());
            slot.child.at = slot.child.at.or(old.child.at);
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
    fn track(
        &mut self,
        key: (Option<Turn>, String),
        name: &str,
        asynchronous: bool,
        at: Option<DateTime<Utc>>,
    ) -> Option<&mut Slot> {
        if key.1.is_empty()
            || key.1.trim() != key.1
            || (self.slots.len() >= 4096 && !self.slots.contains_key(&key))
        {
            self.lost = true;
            return None;
        }
        let slot = self.slots.entry(key).or_insert_with(|| Slot {
            child: Child {
                tool_name: name.into(),
                agent_id: None,
                task_id: None,
                asynchronous,
                subagent: matches!(name, "Task" | "Agent"),
                finished: None,
                at,
            },
            cursor: None,
        });
        slot.child.at = slot.child.at.or(at);
        Some(slot)
    }
    pub(super) fn observe_record(&mut self, turn: Option<&Turn>, row: &Value) {
        let blocks = row["message"]["content"].as_array();
        let time = || row["timestamp"].as_str()?.parse().ok();
        if row["type"] == "assistant" {
            for block in blocks
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_use")
            {
                let name = block["name"].as_str().unwrap_or("Background");
                let asynchronous = block["input"]["run_in_background"] == true;
                if asynchronous || matches!(name, "Task" | "Agent") {
                    let id = block["id"].as_str().unwrap_or_default();
                    self.track((turn.cloned(), id.into()), name, asynchronous, time());
                }
            }
        }
        let results = blocks
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_result");
        let single = results.clone().nth(1).is_none();
        if results.clone().next().is_none()
            && let Some(task) = events::stopped_task(row)
        {
            self.finish_task(task, false);
        }
        for block in results {
            let aggregate = if single && !block["toolUseResult"].is_object() {
                row
            } else {
                block
            };
            self.observe_result(turn, block, aggregate, time());
        }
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
    fn observe_result(
        &mut self,
        turn: Option<&Turn>,
        block: &Value,
        aggregate: &Value,
        at: Option<DateTime<Utc>>,
    ) {
        use events::TaskResult;
        let result = events::task_result(block, aggregate);
        if let TaskResult::Stopped(task) = result {
            self.finish_task(task, false);
            return;
        }
        if result == TaskResult::Synchronous
            && let Some((task, success)) = events::task_output(aggregate)
        {
            self.finish_task(task, success);
            return;
        }
        let id = block["tool_use_id"].as_str().unwrap_or_default();
        let task = events::background_task_id(aggregate);
        let agent = events::agent_id_from_tool_use_result(aggregate);
        let summary = events::summary_from_tool_use_result(aggregate).is_some();
        let mut matches = self.slots.iter().filter(|((old, tool), slot)| {
            tool == id
                && slot.accepts(task, agent.as_deref())
                && (old.as_ref() == turn
                    || slot.child.finished.is_none()
                    || result != TaskResult::Running
                    || task.is_some_and(|id| slot.child.task_id.as_deref() == Some(id))
                    || agent.is_some() && slot.child.agent_id == agent)
        });
        let key = match (matches.next(), matches.next()) {
            (Some((key, _)), None) => key.clone(),
            _ => (turn.cloned(), id.into()),
        };
        let slot = if result == TaskResult::Running || agent.is_some() || summary {
            let name = if task.is_some() {
                "Background"
            } else {
                "Agent"
            };
            self.track(key, name, true, at)
        } else {
            self.slots.get_mut(&key)
        };
        let Some(slot) = slot else { return };
        if !slot.accepts(task, agent.as_deref()) {
            self.lost = true;
            return;
        }
        let child = &mut slot.child;
        if child.task_id.is_some() {
            return;
        }
        if child.subagent && child.agent_id.is_none() {
            child.agent_id = agent;
        }
        match result {
            TaskResult::Refused => child.finished = Some(false),
            TaskResult::Running => {
                child.asynchronous = true;
                if let Some(id) = task {
                    child.task_id = Some(id.into());
                }
            }
            _ if !child.asynchronous || summary => {
                child.finished = Some(true);
            }
            _ => {}
        }
    }
    pub(super) fn poll_events(&mut self, text: &str) {
        events::poll_notices(text, |s| self.complete(s));
    }
    fn finish_task(&mut self, task: &str, success: bool) {
        let mut targets = self.slots.values_mut().filter(|slot| {
            [&slot.child.task_id, &slot.child.agent_id]
                .into_iter()
                .any(|id| id.as_deref() == Some(task))
        });
        if let (Some(slot), None) = (targets.next(), targets.next()) {
            slot.child.finished = Some(success);
        }
    }

    fn complete(&mut self, text: &str) {
        if let Some(stop) = notice(text) {
            self.remember_stop(stop);
        }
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
        if self.stops.len() >= 4096 {
            self.reconcile_stops();
        }
        if self.stops.len() < 4096 {
            self.stops.push(stop);
        } else {
            self.lost = true;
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
    fn ambiguous_agents(&self) -> bool {
        let mut agents = HashSet::new();
        self.slots
            .values()
            .filter(|slot| slot.child.finished.is_none())
            .filter_map(|slot| slot.child.agent_id.as_ref())
            .any(|id| !agents.insert(id))
    }
    fn overflow(&self) -> bool {
        let mut tools = HashSet::new();
        self.lost
            || self.ambiguous_agents()
            || self.slots.iter().any(|((_, tool), slot)| {
                let child = &slot.child;
                child.finished.is_none() && (child.at.is_none() || !tools.insert(tool))
            })
    }
    pub(super) fn refresh(&mut self, source: &Source) {
        self.reconcile_stops();
        self.unread = false;
        if self.ambiguous_agents() {
            return;
        }
        if self.slots.values().filter(|s| s.open(source)).count() > 32 {
            self.unread = true;
            return;
        }
        for slot in self.slots.values_mut().filter(|s| s.open(source)) {
            if let (Some(id), Some(at)) = (&slot.child.agent_id, slot.child.at) {
                match child::read(source, id, at, &mut slot.cursor) {
                    Ok(Some(success)) => slot.child.finished = Some(success),
                    Ok(None) => {}
                    Err(()) => self.unread = true,
                }
            }
        }
    }
    pub(super) fn state(&self, source: &Source) -> Background {
        let open = self.slots.values().filter(|s| s.open(source));
        if self.overflow() {
            Background::Unknown("overflow")
        } else if self.unread {
            Background::Unknown("unread")
        } else if self.stops.iter().any(|stop| match stop {
            Stop::Agent(..) => true,
            Stop::Task { .. } => false,
        }) {
            Background::Unknown("unmatched_stop")
        } else {
            match open.filter_map(|s| s.child.at).min() {
                None => Background::Clear,
                Some(at) if at < source.visit => Background::Unknown("before_visit"),
                Some(_) => Background::ChildPending,
            }
        }
    }
    pub(super) fn children(&self) -> Vec<Child> {
        if self.overflow() {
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
    let success = events::terminal_success(tag(text, "status")?)?;
    Some(Stop::Task {
        tool: tag(text, "tool-use-id")?.into(),
        id: tag(text, "task-id")?.into(),
        success,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_native_meta_notification_can_close_the_exact_child() {
        let mut children = Children::default();
        for id in ["a", "b"] {
            children.observe_record(
                None,
                &json!({"type":"assistant","message":{"content":[
                    {"type":"tool_use","id":id,"name":"Agent","input":{}}
                ]}}),
            );
            children.observe_record(
                None,
                &json!({"type":"user","timestamp":Utc::now(),"message":{"content":[
                    {"type":"tool_result","tool_use_id":id}
                ]},"toolUseResult":{"isAsync":true,"agentId":id}}),
            );
        }
        let text = "<task-notification><tool-use-id>a</tool-use-id><task-id>a</task-id><status>completed</status></task-notification>";
        for row in [
            json!({"type":"assistant","message":{"content":text}}),
            json!({"type":"user","message":{"content":text}}),
            json!({"type":"user","isMeta":true,"message":{"content":text.replace("<task-id>a</task-id>", "<task-id>other</task-id>")}}),
        ] {
            children.observe_record(None, &row);
            let active = children.children();
            assert_eq!(active.len(), 2);
            assert!(active.iter().all(|child| child.finished.is_none()));
        }
        children.observe_record(
            None,
            &json!({"type":"user","isMeta":true,"message":{"content":text}}),
        );
        let tracked = children.children();
        let finished = |id: &str| {
            tracked
                .iter()
                .find(|child| child.agent_id.as_deref() == Some(id))
                .unwrap()
                .finished
        };
        assert_eq!(finished("a"), Some(true));
        assert_eq!(finished("b"), None);
    }
}
