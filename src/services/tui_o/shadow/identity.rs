use serde_json::Value;

use super::{ShadowProvider, THINKING_LABEL_VERSION, UnitKind};
use crate::domain::provider::ProviderKind::{Claude as ClaudeKind, Codex as CodexKind};
use crate::services::response_sanitizer::is_standalone_tui_response_chrome;
use crate::services::tui_turn_state::envelope_is_turn_end_terminator;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitContent {
    Payload(String),
    Progress(String),
    Thinking(String),
    PayloadIfStarted(String),
    Excluded(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordFact {
    Unit(String, UnitKind, UnitContent),
    Blocked(String),
    UnplacedResumeChrome,
    Announced(String, UnitKind),
    Prompt(bool, String),
    Assistant,
    TurnStart(Option<String>),
    Idle(Option<String>),
}

pub fn classify(provider: ShadowProvider, record: &Value) -> Vec<RecordFact> {
    classify_with_version(provider, record, super::IDENTITY_VERSION)
}

pub fn classify_with_version(
    provider: ShadowProvider,
    record: &Value,
    identity_version: u32,
) -> Vec<RecordFact> {
    match provider {
        ShadowProvider::Claude => claude(record, identity_version),
        ShadowProvider::Codex => codex(record, identity_version),
    }
}

pub fn row_key(record: &Value) -> Option<String> {
    str_at(record, "uuid").map(str::to_owned)
}

pub(crate) fn claude_turn_end(record: &Value) -> bool {
    envelope_is_turn_end_terminator(&ClaudeKind, record)
}

pub(crate) mod claude_response {
    pub(crate) fn api_refusal(record: &serde_json::Value) -> bool {
        record["type"] == "assistant"
            && record["isSidechain"] != true
            && record["isApiErrorMessage"] == true
            && record["message"]["stop_reason"] == "refusal"
    }
}

fn claude(record: &Value, identity_version: u32) -> Vec<RecordFact> {
    if claude_turn_end(record) {
        return vec![RecordFact::Idle(None)];
    }
    match str_at(record, "type") {
        Some("assistant")
            if identity_version >= super::SAFETY_REFUSAL_VERSION
                && claude_response::api_refusal(record) =>
        {
            Vec::new()
        }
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
    let api_error = record.get("isApiErrorMessage") == Some(&Value::Bool(true));
    let synthetic = api_error || str_at(message, "model") == Some("<synthetic>");
    let resumed = synthetic && !api_error;
    let index = record.get("apiBlockIndex").and_then(Value::as_u64);
    let mut facts = Vec::new();
    for (position, block) in (0u64..).zip(blocks) {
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

fn claude_body(resumed: bool, block: &Value) -> UnitContent {
    let text = visible_assistant_block_text(block).unwrap_or("");
    if resumed && is_standalone_tui_response_chrome(text) {
        return UnitContent::Excluded("claude_synthetic_resume_chrome");
    }
    payload(text)
}

pub fn record_is_compact_summary(record: &Value) -> bool {
    ["isCompactSummary", "is_compact_summary"]
        .into_iter()
        .any(|key| record.get(key).and_then(Value::as_bool).unwrap_or(false))
}

fn claude_user(record: &Value, identity_version: u32) -> Vec<RecordFact> {
    let native = record.get("isMeta") != Some(&Value::Bool(true))
        && (identity_version < 7 || !record_is_compact_summary(record));
    match record.pointer("/message/content") {
        Some(Value::String(text)) if native => vec![RecordFact::Prompt(true, text.clone())],
        Some(Value::Array(items)) => {
            let is_result = |item: &&Value| str_at(item, "type") == Some("tool_result");
            let results = items.iter().filter(is_result);
            let mut facts: Vec<_> = results.filter_map(claude_tool_result).collect();
            if native && !items.iter().all(|item| is_result(&item)) {
                let texts: Vec<_> = items
                    .iter()
                    .filter_map(|item| item["text"].as_str())
                    .collect();
                facts.push(RecordFact::Prompt(true, texts.join("\n")));
            }
            facts
        }
        _ => Vec::new(),
    }
}

fn claude_tool_result(item: &Value) -> Option<RecordFact> {
    let Some(id) = str_at(item, "tool_use_id").filter(|id| !id.is_empty()) else {
        return Some(blocked("tool_result without tool_use_id"));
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
    const MISSING: &str =
        "[Tool call interrupted: the session ended before this call's result was recorded";
    if let UnitContent::Payload(text) = &content
        && !matches!(&item["content"], Value::Array(parts) if parts.len() != 1)
        && let Some(rest) = text.trim().strip_prefix(MISSING)
        && let Some(detail) = rest.strip_suffix(']')
        && (detail.is_empty() || detail.starts_with([',', '.', ':', ';']))
        && !detail.contains(['[', ']', '\n', '\r'])
    {
        return None;
    }
    Some(RecordFact::Unit(id.into(), UnitKind::ToolResult, content))
}

pub(crate) fn claude_tool_failed(record: &Value, content: &UnitContent) -> Option<bool> {
    let failed = matches!(content, UnitContent::Payload(_));
    let stopped = failed
        && record["toolDenialKind"] == "user-rejected"
        && record["toolUseResult"] == "User rejected tool use"
        && record["message"]["content"]
            .as_array()
            .is_some_and(|items| items.len() == 1);
    (!stopped).then_some(failed)
}

fn codex(record: &Value, identity_version: u32) -> Vec<RecordFact> {
    if envelope_is_turn_end_terminator(&CodexKind, record) {
        return vec![RecordFact::Idle(None)];
    }
    let payload = record.get("payload").unwrap_or(&Value::Null);
    let turn_id = str_at(payload, "turn_id").map(str::to_owned);
    let fact = match (str_at(record, "type"), str_at(payload, "type")) {
        (Some("response_item"), Some("reasoning")) => (identity_version
            >= super::CODEX_REASONING_SUMMARY_VERSION)
            .then(|| codex_thought(payload))
            .flatten(),
        (Some("response_item"), Some(item_type)) => codex_item(payload, item_type),
        (Some("event_msg"), Some("task_started")) => Some(RecordFact::TurnStart(turn_id)),
        (Some("event_msg"), Some("task_complete")) => Some(RecordFact::Idle(turn_id)),
        (Some("event_msg"), Some("turn_aborted")) => turn_id.map(|id| RecordFact::Idle(Some(id))),
        (Some("event_msg"), Some("item_completed")) => payload
            .get("item")
            .filter(|item| str_at(item, "type") == Some("AgentMessage"))
            .and_then(|item| str_at(item, "id"))
            .map(|id| match codex_async_body(record, identity_version) {
                Some(content) => RecordFact::Unit(id.to_owned(), UnitKind::Body, content),
                None => RecordFact::Announced(id.to_owned(), UnitKind::Body),
            }),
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
            let parts = item
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            let texts: Vec<&str> = parts.filter_map(|part| str_at(part, "text")).collect();
            return Some(RecordFact::Prompt(false, texts.join("\n")));
        }
        ("message" | "agent_message" | "additional_tools" | "configuration_update", _) => {
            return None;
        }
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

fn codex_thought(item: &Value) -> Option<RecordFact> {
    let id = str_at(item, "id").filter(|id| !id.is_empty())?;
    let summary = item.get("summary")?.as_array()?;
    let texts: Vec<&str> = summary
        .iter()
        .filter_map(|part| str_at(part, "text").map(str::trim))
        .filter(|text| !text.is_empty())
        .collect();
    (!texts.is_empty()).then(|| {
        let content = UnitContent::Thinking(texts.join("\n\n"));
        RecordFact::Unit(id.to_owned(), UnitKind::Body, content)
    })
}

pub(crate) fn codex_async_key(native_key: &str) -> bool {
    native_key.starts_with("call_")
}

fn codex_async_body(record: &Value, version: u32) -> Option<UnitContent> {
    let item = record.pointer("/payload/item")?;
    if item["delivery"] != "async" || !str_at(item, "id").is_some_and(codex_async_key) {
        return None;
    }
    if item.get("questions").is_some() {
        if version < super::CODEX_ASYNC_QUESTION_VERSION || item["phase"] != "final_answer" {
            return None;
        }
        return Some(
            codex_question_text(item)
                .map(UnitContent::Payload)
                .unwrap_or(UnitContent::Excluded("empty_payload")),
        );
    }
    let text = codex_announced_body(record)?;
    Some(if version < super::CODEX_ASYNC_MESSAGE_VERSION {
        UnitContent::PayloadIfStarted(text)
    } else {
        UnitContent::Payload(text)
    })
}

fn codex_question_text(item: &Value) -> Option<String> {
    let questions = item["questions"].as_array()?;
    if questions.is_empty() || !item["text"].is_null() {
        return None;
    }
    if !item["content"].is_null() {
        let text = codex_text(item)?;
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    let line = |q: &Value| {
        str_at(q, "title").filter(|t| !t.trim().is_empty())?;
        render_question(q)
    };
    let lines = questions.iter().map(line).collect::<Option<Vec<_>>>()?;
    Some(lines.join("\n\n"))
}

fn render_question(q: &Value) -> Option<String> {
    let mut text = str_at(q, "title")?.to_owned();
    if !q["options"].is_null() {
        for option in q["options"].as_array()? {
            text.push_str("\n- ");
            text.push_str(option.as_str()?);
        }
    }
    Some(text)
}

pub(crate) fn codex_announced_body(record: &Value) -> Option<String> {
    let item = record.pointer("/payload/item")?;
    codex_text(item).filter(|text| !text.trim().is_empty())
}

pub(crate) fn codex_async_question(value: &Value) -> bool {
    let item = &value["payload"]["item"];
    let Some(qs) = item["questions"].as_array() else {
        return false;
    };
    let rendered = |content: &Value| {
        let ([q], Some([part])) = (qs.as_slice(), content.as_array().map(Vec::as_slice)) else {
            return false;
        };
        let options = q["options"].as_array();
        part["type"] == "Text"
            && options.is_some_and(|v| !v.is_empty())
            && render_question(q).is_some_and(|text| part["text"] == text)
    };
    value["type"] == "event_msg"
        && value["payload"]["type"] == "item_completed"
        && item["type"] == "AgentMessage"
        && item["delivery"] == "async"
        && item["id"].as_str().is_some_and(|id| !id.is_empty())
        && item.get("text").is_none()
        && !qs.is_empty()
        && qs.iter().all(|q| q["title"].is_string())
        && item.get("content").is_none_or(rendered)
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

    #[test]
    fn codex_async_question_projects_only_public_text_and_keeps_other_facts() {
        use super::{RecordFact, UnitContent, classify, classify_with_version};
        use crate::services::tui_o::shadow::{CODEX_ASYNC_QUESTION_VERSION, UnitKind};

        let mut row = json!({"type":"event_msg", "payload":{"type":"item_completed", "item":{
            "type":"AgentMessage", "id":"call_a", "phase":"final_answer", "delivery":"async",
            "questions":[{"title":"Choice?", "options":["One", "Two"]}],
            "content":[{"type":"Text", "text":"Choice?\n- One\n- Two"}]
        }}});
        let body = |content| RecordFact::Unit("call_a".into(), UnitKind::Body, content);
        let announced = RecordFact::Announced("call_a".into(), UnitKind::Body);
        assert_eq!(
            classify_with_version(
                ShadowProvider::Codex,
                &row,
                CODEX_ASYNC_QUESTION_VERSION - 1
            ),
            [announced.clone()]
        );
        assert_eq!(
            classify(ShadowProvider::Codex, &row),
            [body(UnitContent::Payload("Choice?\n- One\n- Two".into()))]
        );

        row["payload"]["item"]["phase"] = json!("commentary");
        assert_eq!(classify(ShadowProvider::Codex, &row), [announced]);
        row["payload"]["item"]["phase"] = json!("final_answer");
        row["payload"]["item"]["content"][0]["type"] = json!("Reasoning");
        let excluded = body(UnitContent::Excluded("empty_payload"));
        assert_eq!(classify(ShadowProvider::Codex, &row), [excluded]);
    }

    #[test]
    fn codex_async_question_keeps_developer_text_and_free_form_questions() {
        use super::{RecordFact, UnitContent, classify};
        use crate::services::tui_o::shadow::UnitKind;

        let key = "`API_KEY` 저장 방식을 고르세요\n- 환경변수\n- gh auth status";
        let paths = "어느 파일?\n- src/services/tui_o/shadow/identity.rs\n- src/services/tui_o/writer/pieces.rs";
        let options = json!([
            "src/services/tui_o/shadow/identity.rs",
            "src/services/tui_o/writer/pieces.rs"
        ]);
        for (questions, content, expected) in [
            (
                json!([{"title":"unused"}]),
                json!([{"type":"Text", "text":key}]),
                key,
            ),
            (
                json!([{"title":"어느 파일?", "options":options}]),
                json!(null),
                paths,
            ),
            (
                json!([{"title":"Which scope?"}, {"title":"Why?", "options":null}]),
                json!(null),
                "Which scope?\n\nWhy?",
            ),
        ] {
            let row = json!({"type":"event_msg", "payload":{"type":"item_completed", "item":{
                "type":"AgentMessage", "id":"call_q", "phase":"final_answer", "delivery":"async",
                "questions":questions, "content":content
            }}});
            let body = UnitContent::Payload(expected.into());
            assert_eq!(
                classify(ShadowProvider::Codex, &row),
                [RecordFact::Unit("call_q".into(), UnitKind::Body, body)]
            );
        }
    }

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
        let (dev, ino) =
            file_identity(&crate::services::tui_o::shadow::capture::stat::path(&path).unwrap());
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
