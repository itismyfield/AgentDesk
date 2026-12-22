//! Transcript identity rules: which records carry output units, how each unit is keyed,
//! and which records open or close a turn. Changes to keys, seals or turn boundaries require `IDENTITY_VERSION`.

use serde_json::Value;

use crate::services::agent_protocol::claude_record::ClaudeRecord;

use super::{SAFETY_REFUSAL_IDENTITY_VERSION, ShadowProvider, THINKING_LABEL_VERSION, UnitKind};
use crate::services::discord::response_sanitizer::is_standalone_tui_response_chrome;
// Variant values only: the write-zero allowlist audits these two, not ProviderKind's methods.
use crate::services::provider::ProviderKind::{Claude as ClaudeKind, Codex as CodexKind};
use crate::services::tui_turn_state::{ClaudeRefusalPrompts, envelope_is_turn_end_terminator};

/// Visible assistant prose, preserving the block's text and excluding signatures and blank thinking.
pub fn visible_assistant_block_text(block: &serde_json::Value) -> Option<&str> {
    match block.get("type").and_then(serde_json::Value::as_str) {
        Some("text") => block.get("text").and_then(serde_json::Value::as_str),
        Some("thinking") => block
            .get("thinking")
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.trim().is_empty()),
        _ => None,
    }
}

/// What a unit would post; `Excluded` units are recorded but never posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitContent {
    Payload(String),
    /// Text before a tool call, with the same split and seal as Payload.
    Progress(String),
    Thinking(String),
    Excluded(&'static str),
}

/// One thing a transcript record tells the derive step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordFact {
    /// An output unit: native key, kind and what it would post.
    Unit(String, UnitKind, UnitContent),
    /// Output-shaped record without a supported identity; it is never sealed.
    Blocked(String),
    UnplacedResumeChrome,
    /// A unit whose sealing record has not been captured yet.
    Announced(String, UnitKind),
    /// Native user input; `true` when the row itself may open a turn.
    Prompt(bool, String),
    /// Assistant row; after an idle boundary it opens an autonomous turn.
    Assistant,
    TurnStart(Option<String>),
    /// Idle observation (strict E or native completion); it carries no turn authority.
    Idle(Option<String>),
}

pub fn classify(provider: ShadowProvider, record: &Value) -> Vec<RecordFact> {
    classify_with_version(provider, record, super::IDENTITY_VERSION)
}

/// Classifies replay using the identity version stored with the frame.
pub fn classify_with_version(
    provider: ShadowProvider,
    record: &Value,
    identity_version: u32,
) -> Vec<RecordFact> {
    match provider {
        ShadowProvider::Claude => claude(record, identity_version),
        ShadowProvider::Codex => codex(record),
        // The agy format yields a body only after the committed prefix is verified.
        ShadowProvider::Antigravity => Vec::new(),
    }
}

/// Row identity used for turn openers and closers.
pub fn row_key(record: &Value) -> Option<String> {
    str_at(record, "uuid").map(str::to_owned)
}

pub(crate) fn claude_turn_end(record: &Value) -> bool {
    envelope_is_turn_end_terminator(&ClaudeKind, record)
}

#[derive(Default)]
pub(crate) struct RefusalPrompts {
    prompts: ClaudeRefusalPrompts,
    #[cfg(unix)]
    completed_reply: bool,
}

impl RefusalPrompts {
    pub(crate) fn is_empty(&self) -> bool {
        !self.prompts.has_prompt()
    }

    #[cfg(unix)]
    pub(crate) fn may_complete(&self, explicit_success: bool) -> bool {
        !self.prompts.paired() && !self.is_empty() && (explicit_success || self.completed_reply)
    }

    pub(crate) fn observe(
        &mut self,
        value: &Value,
        session: Option<&str>,
        version: u32,
    ) -> Option<String> {
        let row = ClaudeRecord::new(value);
        if row.sidechain || session.zip(row.session_id()).is_some_and(|(a, b)| a != b) {
            return None;
        }
        if row.turn_end() {
            *self = Self::default();
            return None;
        }
        #[cfg(unix)]
        if row.prompt_id().is_some() {
            self.completed_reply = false;
        } else if value["type"] == "assistant" && value["isApiErrorMessage"] != true {
            self.completed_reply |= row.completed_reply();
        }
        let target = if version >= SAFETY_REFUSAL_IDENTITY_VERSION {
            self.prompts.observe(row)
        } else {
            self.prompts.observe_legacy(row, session)
        };
        #[cfg(unix)]
        if target.is_some() {
            self.completed_reply = false;
        }
        target
    }
}

fn claude(record: &Value, identity_version: u32) -> Vec<RecordFact> {
    // Strict E wins over any other reading of the row, e.g. an interrupt marker user row.
    if claude_turn_end(record) {
        return vec![RecordFact::Idle(None)];
    }
    if identity_version >= SAFETY_REFUSAL_IDENTITY_VERSION
        && record["type"] == "assistant"
        && ClaudeRecord::new(record).is_api_refusal()
    {
        return row_key(record)
            .map(|id| {
                RecordFact::Unit(
                    format!("{id}#safety_refusal_api"),
                    UnitKind::Body,
                    UnitContent::Excluded("safety_classifier_refusal"),
                )
            })
            .into_iter()
            .collect();
    }
    match str_at(record, "type") {
        Some("assistant") => std::iter::once(RecordFact::Assistant)
            .chain(claude_blocks(record, identity_version))
            .collect(),
        Some("user") => claude_user(record, identity_version),
        Some("system")
            if identity_version >= 8 && str_at(record, "subtype") == Some("away_summary") =>
        {
            super::recap::classify(record).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

fn claude_blocks(record: &Value, identity_version: u32) -> Vec<RecordFact> {
    let message = record.get("message").unwrap_or(&Value::Null);
    let content = message.get("content").and_then(Value::as_array);
    #[cfg(test)]
    if V3_RULE.get() && content.map(Vec::len) != Some(1) {
        return vec![blocked("assistant row without exactly one content block")];
    }
    let blocks = match content {
        Some(blocks) if !blocks.is_empty() => blocks,
        _ => return vec![blocked("assistant row without content blocks")],
    };
    // Locally synthesized rows such as API errors have no block index; the row uuid keys them.
    let api_error = record.get("isApiErrorMessage") == Some(&Value::Bool(true));
    let synthetic = api_error || str_at(message, "model") == Some("<synthetic>");
    let resumed = synthetic && !api_error;
    let index = record.get("apiBlockIndex").and_then(Value::as_u64);
    let mut facts = Vec::new();
    for (position, block) in (0u64..).zip(blocks) {
        #[cfg(any(test, feature = "test-support"))]
        if V5_RULE.get() && str_at(block, "type") == Some("thinking") {
            continue;
        }
        let (kind, content) = match str_at(block, "type") {
            Some("thinking") if visible_assistant_block_text(block).is_some() => {
                let content = match (identity_version, claude_body(resumed, block)) {
                    (0..=5, _) => UnitContent::Excluded("pre_v6_thinking"),
                    (THINKING_LABEL_VERSION.., UnitContent::Payload(text)) => {
                        UnitContent::Thinking(text)
                    }
                    (_, content) => content,
                };
                (UnitKind::Body, content)
            }
            Some("thinking" | "redacted_thinking") => continue,
            Some("text") => {
                let content = match claude_body(resumed, block) {
                    UnitContent::Payload(text)
                        if str_at(message, "stop_reason") == Some("tool_use") =>
                    {
                        UnitContent::Progress(text)
                    }
                    content => content,
                };
                (UnitKind::Body, content)
            }
            Some("tool_use") => (UnitKind::Tool, tool_call(block, &["input"])),
            other => return vec![blocked(&format!("unsupported assistant block {other:?}"))],
        };
        let at = index.map(|index| index.checked_add(position));
        let native_key = match (str_at(message, "id"), at, row_key(record)) {
            (Some(id), Some(Some(at)), _) => format!("{id}:{at}"),
            // A uuid keys only one unit, so a synthetic row with several blocks stays unplaced.
            (_, None, Some(uuid)) if synthetic && blocks.len() == 1 => uuid,
            (_, None, Some(uuid))
                if !uuid.trim().is_empty()
                    && record.get("apiBlockIndex").is_none_or(Value::is_null)
                    && str_at(message, "role") == Some("assistant")
                    && content == UnitContent::Excluded("claude_synthetic_resume_chrome") =>
            {
                if !facts.contains(&RecordFact::UnplacedResumeChrome) {
                    facts.push(RecordFact::UnplacedResumeChrome);
                }
                continue;
            }
            _ => return vec![blocked("assistant row without a supported identity")],
        };
        facts.push(RecordFact::Unit(native_key, kind, content));
    }
    facts
}

#[cfg(test)]
thread_local! {
    static V3_RULE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While held, this thread classifies Claude rows by the v3 rule, which blocked every assistant
/// row not holding exactly one block, so tests can build the store a v3 writer stopped on.
#[cfg(test)]
pub(crate) struct V3Rule(());

#[cfg(test)]
impl V3Rule {
    pub(crate) fn hold() -> Self {
        V3_RULE.set(true);
        Self(())
    }
}

#[cfg(test)]
impl Drop for V3Rule {
    fn drop(&mut self) {
        V3_RULE.set(false);
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static V5_RULE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Captures a store using the old thinking-skip rule without creating thinking ledger entries.
#[cfg(any(test, feature = "test-support"))]
pub struct V5Rule(());

#[cfg(any(test, feature = "test-support"))]
impl V5Rule {
    pub fn hold() -> Self {
        V5_RULE.set(true);
        Self(())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for V5Rule {
    fn drop(&mut self) {
        V5_RULE.set(false);
    }
}

/// A cold resume writes a synthetic non-error row holding only TUI chrome; Legacy strips it, so it
/// is not posted. API error rows always post.
fn claude_body(resumed: bool, block: &Value) -> UnitContent {
    let text = visible_assistant_block_text(block).unwrap_or("");
    if resumed && is_standalone_tui_response_chrome(text) {
        return UnitContent::Excluded("claude_synthetic_resume_chrome");
    }
    payload(text)
}

/// Claude's top-level compaction marker, including the underscored spelling.
pub fn record_is_compact_summary(record: &Value) -> bool {
    ["isCompactSummary", "is_compact_summary"]
        .into_iter()
        .any(|key| record.get(key).and_then(Value::as_bool).unwrap_or(false))
}

fn claude_user(record: &Value, identity_version: u32) -> Vec<RecordFact> {
    let native = record.get("isMeta") != Some(&Value::Bool(true))
        && (identity_version < 7 || !record_is_compact_summary(record));
    match record
        .get("message")
        .and_then(|message| message.get("content"))
    {
        Some(Value::String(text)) if native => vec![RecordFact::Prompt(true, text.clone())],
        Some(Value::Array(items)) => {
            let is_result = |item: &&Value| str_at(item, "type") == Some("tool_result");
            let results = items.iter().filter(is_result).map(claude_tool_result);
            let mut facts: Vec<RecordFact> = results.collect();
            // A row made only of tool results is not user input and opens no turn.
            if native && !items.iter().all(|item| is_result(&item)) {
                let texts: Vec<&str> = items
                    .iter()
                    .filter_map(|item| str_at(item, "text"))
                    .collect();
                facts.push(RecordFact::Prompt(true, texts.join("\n")));
            }
            facts
        }
        _ => Vec::new(),
    }
}

/// Each `tool_result` keeps its native key and historical seal; the writer excludes its body.
fn claude_tool_result(item: &Value) -> RecordFact {
    let Some(id) = str_at(item, "tool_use_id").filter(|id| !id.is_empty()) else {
        return blocked("tool_result without tool_use_id");
    };
    let content = match (item.get("is_error"), item.get("content")) {
        (Some(Value::Bool(true)), Some(Value::String(text))) => payload(text),
        (Some(Value::Bool(true)), Some(Value::Array(parts))) => {
            let texts: Vec<&str> = parts
                .iter()
                .filter_map(|part| str_at(part, "text"))
                .collect();
            payload(&texts.join("\n"))
        }
        (Some(Value::Bool(true)), _) => payload(""),
        _ => UnitContent::Excluded("normal_tool_result"),
    };
    RecordFact::Unit(id.to_owned(), UnitKind::ToolResult, content)
}

fn codex(record: &Value) -> Vec<RecordFact> {
    if envelope_is_turn_end_terminator(&CodexKind, record) {
        return vec![RecordFact::Idle(None)];
    }
    let payload = record.get("payload").unwrap_or(&Value::Null);
    let turn_id = str_at(payload, "turn_id").map(str::to_owned);
    let fact = match (str_at(record, "type"), str_at(payload, "type")) {
        (Some("response_item"), Some(item_type)) => codex_item(payload, item_type),
        (Some("event_msg"), Some("task_started")) => Some(RecordFact::TurnStart(turn_id)),
        (Some("event_msg"), Some("task_complete")) => Some(RecordFact::Idle(turn_id)),
        // An abort without a turn id cannot be tied to the parent turn, so only a named one closes.
        (Some("event_msg"), Some("turn_aborted")) => turn_id.map(|id| RecordFact::Idle(Some(id))),
        // `item_completed` usually precedes the response_item it mirrors: it announces, never seals.
        (Some("event_msg"), Some("item_completed")) => payload
            .get("item")
            .filter(|item| str_at(item, "type") == Some("AgentMessage"))
            .and_then(|item| str_at(item, "id"))
            .map(|id| RecordFact::Announced(id.to_owned(), UnitKind::Body)),
        _ => None,
    };
    fact.into_iter().collect()
}

fn codex_item(item: &Value, item_type: &str) -> Option<RecordFact> {
    let (kind, content) = match (item_type, str_at(item, "role")) {
        ("message", Some("assistant")) => match codex_text(item) {
            Some(text) => (UnitKind::Body, payload(&text)),
            None => return Some(blocked("assistant message with non-text content")),
        },
        ("message", Some("user")) => {
            // Native input keeps its text items even beside non-text items such as images.
            let parts = item
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            let texts: Vec<&str> = parts.filter_map(|part| str_at(part, "text")).collect();
            return Some(RecordFact::Prompt(false, texts.join("\n")));
        }
        // Reasoning, other roles, inter-agent traffic, the session's tool list and harness
        // configuration changes such as reasoning effort are not output.
        (
            "message" | "reasoning" | "agent_message" | "additional_tools" | "configuration_update",
            _,
        ) => return None,
        ("function_call" | "custom_tool_call" | "tool_search_call", _) => (
            UnitKind::Tool,
            tool_call(item, &["arguments", "input", "action"]),
        ),
        ("function_call_output" | "custom_tool_call_output" | "tool_search_output", _) => {
            let excluded = UnitContent::Excluded("codex_tool_output");
            return Some(match str_at(item, "call_id").filter(|id| !id.is_empty()) {
                Some(id) => RecordFact::Unit(id.to_owned(), UnitKind::ToolResult, excluded),
                None => blocked("tool output without call_id"),
            });
        }
        (other, _) => return Some(blocked(&format!("unsupported response_item {other}"))),
    };
    Some(match str_at(item, "id").filter(|id| !id.is_empty()) {
        Some(id) => RecordFact::Unit(id.to_owned(), kind, content),
        None => blocked(&format!("response_item {item_type} without payload.id")),
    })
}

pub(crate) fn codex_announced_body(record: &Value) -> Option<String> {
    let item = record.pointer("/payload/item")?;
    codex_text(item).filter(|text| !text.trim().is_empty())
}

fn codex_text(item: &Value) -> Option<String> {
    let parts = item.get("content")?.as_array()?;
    let texts = parts.iter().map(|part| match str_at(part, "type") {
        Some("output_text" | "input_text" | "text") => str_at(part, "text"),
        Some("Text") if str_at(item, "type") == Some("AgentMessage") => str_at(part, "text"),
        _ => None,
    });
    texts
        .collect::<Option<Vec<&str>>>()
        .map(|texts| texts.concat())
}

/// Tool calls post their name and raw input until the writer fixes a richer rendering.
fn tool_call(item: &Value, input_fields: &[&str]) -> UnitContent {
    let name = str_at(item, "name").unwrap_or("");
    match input_fields.iter().find_map(|field| item.get(*field)) {
        Some(Value::String(input)) => payload(&format!("{name}: {input}")),
        Some(input) => payload(&format!("{name}: {input}")),
        None => payload(name),
    }
}

fn payload(text: &str) -> UnitContent {
    UnitContent::Payload(text.to_owned())
}

fn blocked(reason: &str) -> RecordFact {
    RecordFact::Blocked(reason.to_owned())
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::{Value, json};

    use crate::services::tui_o::shadow::capture::file_identity;
    use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
    use crate::services::tui_o::writer::input_facts::{InputFacts, TurnState};

    fn event(kind: &str, turn_id: Option<&str>) -> Value {
        let mut payload = json!({"type": kind, "reason": "interrupted"});
        if let Some(turn_id) = turn_id {
            payload["turn_id"] = turn_id.into();
        }
        json!({"type": "event_msg", "payload": payload})
    }

    #[test]
    fn refusal_tracker_carries_legacy_prompt_across_identity_cutover() {
        let user = serde_json::json!({
            "type": "user", "uuid": "u1", "sessionId": "s", "message": {"content": "prompt"}
        });
        let keyed = serde_json::json!({
            "type": "system", "subtype": "model_refusal_no_fallback",
            "sessionId": "s", "refusedUserMessageUuid": "u1"
        });
        let api = serde_json::json!({
            "type": "assistant", "sessionId": "s", "isApiErrorMessage": true,
            "message": {"stop_reason": "refusal"}
        });
        let modern = SAFETY_REFUSAL_IDENTITY_VERSION;
        for refusal in [keyed, api.clone()] {
            let mut state = RefusalPrompts::default();
            assert_eq!(state.observe(&user, Some("s"), modern - 1), None);
            assert_eq!(state.observe(&api, Some("s"), modern - 1), None);
            assert_eq!(
                state.observe(&refusal, Some("s"), modern).as_deref(),
                Some("u1")
            );
            assert!(state.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn api_error_after_refusal_does_not_prove_joined_prompt_completed() {
        let prompt = |id: &str| {
            serde_json::json!({
                "type": "user", "uuid": id, "sessionId": "s", "message": {"content": "prompt"}
            })
        };
        let reply = serde_json::json!({
            "type": "assistant", "sessionId": "s", "message": {"stop_reason": "end_turn"}
        });
        let keyed = serde_json::json!({
            "type": "system", "subtype": "model_refusal_no_fallback",
            "sessionId": "s", "refusedUserMessageUuid": "u1"
        });
        let err = serde_json::json!({
            "type": "assistant", "sessionId": "s", "isApiErrorMessage": true,
            "message": {"stop_reason": "overloaded"}
        });
        let mut state = RefusalPrompts::default();
        let mut observe =
            |value: &Value| state.observe(value, Some("s"), SAFETY_REFUSAL_IDENTITY_VERSION);
        for user in [prompt("u1"), prompt("u2"), reply.clone()] {
            assert_eq!(observe(&user), None);
        }
        assert_eq!(observe(&keyed).as_deref(), Some("u1"));
        assert_eq!(observe(&err), None);
        assert!(!state.may_complete(false));
        assert!(!state.may_complete(true));
        assert_eq!(
            state.observe(&reply, Some("s"), SAFETY_REFUSAL_IDENTITY_VERSION),
            None
        );
        assert!(state.may_complete(false));
    }

    #[test]
    fn claude_text_stopped_for_tool_use_is_progress() {
        use super::{RecordFact, UnitContent, classify};
        use crate::services::tui_o::shadow::{UnitKind, unit_plan::plan};

        let text = "I’ll check the current status.";
        let answer = UnitContent::Payload(text.into());
        for stop_reason in [Some("tool_use"), Some("end_turn"), None, Some("max_tokens")] {
            let mut row = json!({"type": "assistant", "apiBlockIndex": 0,
                "message": {"id": "msg_1", "content": [{"type": "text", "text": text}]}});
            if let Some(reason) = stop_reason {
                row["message"]["stop_reason"] = json!(reason);
            }
            let facts = classify(ShadowProvider::Claude, &row);
            let [
                RecordFact::Assistant,
                RecordFact::Unit(key, UnitKind::Body, content),
            ] = facts.as_slice()
            else {
                panic!("expected one body unit for {stop_reason:?}, got {facts:?}");
            };
            assert_eq!(key, "msg_1:0");
            assert_eq!(plan(content), plan(&answer), "{stop_reason:?}");
            let expected = match stop_reason {
                Some("tool_use") => UnitContent::Progress(text.into()),
                _ => answer.clone(),
            };
            assert_eq!(content, &expected, "{stop_reason:?}");
        }
    }

    /// Only a synthetic non-error row that is nothing but resume chrome is excluded; API errors
    /// (even chrome-worded), chrome followed by an answer and model text still post under their keys.
    #[test]
    fn claude_synthetic_resume_chrome_alone_is_excluded() {
        use super::{RecordFact, UnitContent, classify};
        use crate::services::tui_o::shadow::UnitKind;
        let row = |uuid: &str, synthetic: bool, text: &str| {
            let (model, index) = if synthetic {
                ("<synthetic>", Value::Null)
            } else {
                ("claude-opus", json!(0))
            };
            json!({"type": "assistant", "uuid": uuid, "isApiErrorMessage": false,
                "apiBlockIndex": index, "message": {"id": "m1", "model": model,
                "content": [{"type": "text", "text": text}]}})
        };
        let api_error = |uuid: &str, text: &str| {
            let mut error = row(uuid, true, text);
            error["isApiErrorMessage"] = true.into();
            error
        };
        let payload = |text: &str| UnitContent::Payload(text.into());
        let excluded = UnitContent::Excluded("claude_synthetic_resume_chrome");
        let cases = [
            (row("s", true, " No response requested.\n"), "s", excluded),
            (
                api_error("err", "API Error: 500"),
                "err",
                payload("API Error: 500"),
            ),
            (
                api_error("err-chrome", "No response requested."),
                "err-chrome",
                payload("No response requested."),
            ),
            (
                row("more", true, "No response requested. But here is more."),
                "more",
                payload("No response requested. But here is more."),
            ),
            (
                row("model", false, "No response requested."),
                "m1:0",
                payload("No response requested."),
            ),
        ];
        for (record, key, content) in cases {
            let unit = RecordFact::Unit(key.into(), UnitKind::Body, content);
            let facts = classify(ShadowProvider::Claude, &record);
            assert_eq!(facts, [RecordFact::Assistant, unit], "{record}");
        }
    }

    /// The session tool list Codex writes in a new session yields nothing, while any other unknown
    /// response item of the same shape still blocks.
    #[test]
    fn codex_tool_list_yields_nothing_and_unknown_items_still_block() {
        use super::{RecordFact, classify};
        let item = |kind: &str| {
            json!({"type": "response_item", "payload": {"type": kind, "id": "at_1",
                "role": "developer", "tools": [{"type": "function", "name": "t"}]}})
        };
        assert_eq!(
            classify(ShadowProvider::Codex, &item("additional_tools")),
            []
        );
        let blocked = RecordFact::Blocked("unsupported response_item definitely_unknown".into());
        let unknown = classify(ShadowProvider::Codex, &item("definitely_unknown"));
        assert_eq!(unknown, [blocked]);
    }

    /// A rollout's configuration update, with placeholder values, carries no answer text.
    #[test]
    fn codex_configuration_update_yields_nothing() {
        let line = r#"{"timestamp":"<ts>","ordinal":0,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"<effort>"}},"metadata":{"history_sequence":0,"sampled_through_sequence":0,"client_authored":false,"harness_authored_configuration":true}}"#;
        let record = serde_json::from_str(line).unwrap();
        assert_eq!(super::classify(ShadowProvider::Codex, &record), []);
    }

    #[test]
    fn codex_turn_aborted_closes_only_the_named_parent_turn() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("parent.jsonl");
        let header = json!({"type":"session_meta","payload":{"id":"parent","cwd":root.path()}});
        std::fs::write(&path, format!("{header}\n")).unwrap();
        let (dev, ino) = file_identity(&std::fs::metadata(&path).unwrap());
        let session_id = "parent".to_string();
        let source = SourceId {
            session_id,
            path: path.clone(),
            dev,
            ino,
        };
        let (channel_id, provider) = (24, ShadowProvider::Codex);
        let binding = SourceBinding {
            channel_id,
            provider,
            source,
        };
        let mut facts = InputFacts::open(binding).unwrap();
        let mut state_after = |records: &[Value]| {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            for record in records {
                writeln!(file, "{record}").unwrap();
            }
            facts.poll(u64::MAX).unwrap().state
        };
        let open = |id: &str| TurnState::Open {
            native_turn_id: Some(id.into()),
        };
        let started = state_after(&[event("task_started", Some("parent"))]);
        assert_eq!(started, open("parent"));
        // An unnamed abort, a child turn's abort and a foreign one leave the parent running.
        for closer in [None, Some("child"), Some("foreign")] {
            let state = state_after(&[event("turn_aborted", closer)]);
            assert_eq!(state, open("parent"), "abort {closer:?}");
        }
        let aborted = state_after(&[event("turn_aborted", Some("parent"))]);
        assert_eq!(aborted, TurnState::Idle);
        state_after(&[event("task_started", Some("next"))]);
        let restarted = state_after(&[
            event("turn_aborted", Some("next")),
            event("task_started", Some("last")),
        ]);
        assert_eq!(restarted, open("last"), "a start after the abort wins");
    }
}
