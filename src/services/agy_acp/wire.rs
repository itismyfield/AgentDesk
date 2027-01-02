use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::dialect::Dialect;
use crate::domain::memory::{ANCHOR_CONTEXT_END, ANCHOR_CONTEXT_START};
use crate::domain::message_split::discord_message_units;
use crate::domain::tool_summary::CardText;
use crate::domain::tool_text::CardChanges;
use crate::services::agent_protocol::choice::ChoiceRequest;
use crate::services::response_sanitizer::PromptSection;

pub(super) const PROTOCOL_VERSION: u64 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Agent {
    pub system_prompt_append: bool,
}

pub(super) fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
        "clientInfo": {"name": "agentdesk", "version": env!("CARGO_PKG_VERSION")},
    })
}

pub(super) fn parse_initialize(result: &Value) -> Result<Agent, String> {
    let version = result.get("protocolVersion").and_then(Value::as_u64);
    if version != Some(PROTOCOL_VERSION) {
        return Err(format!(
            "agy acp speaks ACP protocol version {}, AgentDesk supports only {PROTOCOL_VERSION}",
            result.get("protocolVersion").unwrap_or(&Value::Null)
        ));
    }
    Ok(Agent {
        system_prompt_append: Dialect::of_agent(result).appends_system(result),
    })
}

pub(super) fn open_params(
    dialect: Dialect,
    cwd: &str,
    system_append: Option<&str>,
    mode: Option<&str>,
) -> Value {
    let mut params = json!({"cwd": cwd, "mcpServers": []});
    dialect.open_session(&mut params, system_append, mode);
    params
}

pub(super) fn parse_session_id(result: &Value) -> Result<String, String> {
    result
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "agy acp session/new returned no sessionId".to_string())
}

#[derive(Clone, Default)]
pub(super) struct SystemHash {
    pub full: Option<blake3::Hash>,
    pub sections: BTreeMap<String, String>,
}

const PREVIOUS_SESSION: &str = "[직전 세션";
const RESTORED_HISTORY: &str = "[이전 대화 복원";

fn sections(mut text: &str) -> Option<Vec<(&'static str, &str)>> {
    let headings = [
        "[Shared Agent Knowledge]",
        "[ANCHOR MEMORY]",
        ANCHOR_CONTEXT_START,
        PREVIOUS_SESSION,
        RESTORED_HISTORY,
    ];
    let mut parts = Vec::new();
    let mut unframed = "role";
    while !text.is_empty() {
        let (key, part, rest) = if text.starts_with("<adk:") {
            let (section, (part, rest)) = PromptSection::ALL
                .into_iter()
                .find_map(|section| Some((section, section.split_prefix(text)?)))?;
            unframed = match section {
                PromptSection::LongtermMemory => "longterm_catalog",
                _ => "role",
            };
            (section.boundary().0, part, rest)
        } else if text.starts_with(ANCHOR_CONTEXT_START) {
            let end = text.find(ANCHOR_CONTEXT_END)? + ANCHOR_CONTEXT_END.len();
            (ANCHOR_CONTEXT_START.trim_end(), &text[..end], &text[end..])
        } else {
            let key = headings
                .into_iter()
                .find(|h| text.starts_with(h))
                .unwrap_or(unframed);
            if matches!(key, PREVIOUS_SESSION | RESTORED_HISTORY) {
                parts.push((key, text));
                break;
            }
            let end = text
                .match_indices("\n\n")
                .find_map(|(i, _)| {
                    let next = text[i + 2..].trim_start_matches('\n');
                    (next.starts_with("<adk:") || headings.iter().any(|h| next.starts_with(h)))
                        .then_some(i)
                })
                .unwrap_or(text.len());
            (key, &text[..end], &text[end..])
        };
        if parts.iter().any(|&(name, _)| name == key) {
            return None;
        }
        parts.push((key, part));
        text = rest.trim_start_matches('\n');
    }
    (parts.len() > 1 || parts.first()?.0 != "role").then_some(parts)
}

pub(super) fn system_hash(text: &str) -> SystemHash {
    SystemHash::measure(text, &BTreeMap::new()).0
}

impl SystemHash {
    fn measure(text: &str, previous: &BTreeMap<String, String>) -> (Self, Vec<String>) {
        let mut current = Self {
            full: Some(blake3::hash(text.as_bytes())),
            ..Self::default()
        };
        let mut delta = Vec::new();
        for (key, part) in sections(text).unwrap_or_default() {
            let hash = blake3::hash(part.as_bytes()).to_string();
            if !previous.is_empty() && previous.get(key) != Some(&hash) {
                delta.push(part.to_owned());
            }
            current.sections.insert(key.to_owned(), hash);
        }
        if !current.sections.is_empty() {
            for key in previous.keys() {
                if !current.sections.contains_key(key)
                    && !matches!(key.as_str(), PREVIOUS_SESSION | RESTORED_HISTORY)
                {
                    delta.push(format!("{key} 안내를 더 이상 적용하지 않는다."));
                }
            }
        }
        (current, delta)
    }
}

pub(super) fn foreground_prompt(
    session: &str,
    text: &str,
    system: Option<&str>,
    applied: Option<SystemHash>,
) -> (Value, Option<SystemHash>) {
    let previous = applied.unwrap_or_default();
    let Some(system) = system.filter(|s| Some(blake3::hash(s.as_bytes())) != previous.full) else {
        return (prompt_params(session, text), None);
    };
    let (hash, delta) = SystemHash::measure(system, &previous.sections);
    if !previous.sections.is_empty() && !hash.sections.is_empty() && delta.is_empty() {
        return (prompt_params(session, text), None);
    }
    let update = (!delta.is_empty()).then(|| super::refresh_guide(&delta.join("\n\n")));
    let message = super::compose_envelope(update.as_deref().unwrap_or(system), text);
    (prompt_params(session, &message), Some(hash))
}

pub(super) fn prompt_params(session: &str, text: &str) -> Value {
    json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]})
}

pub(super) fn cancel_notification(session: &str) -> Value {
    super::rpc::notification("session/cancel", json!({"sessionId": session}))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Other(String),
}

impl StopReason {
    pub(super) fn completed(&self) -> bool {
        matches!(
            self,
            Self::EndTurn | Self::MaxTokens | Self::MaxTurnRequests
        )
    }
}

pub(super) fn parse_stop_reason(result: &Value) -> StopReason {
    match result
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("")
    {
        "end_turn" => StopReason::EndTurn,
        "max_tokens" => StopReason::MaxTokens,
        "max_turn_requests" => StopReason::MaxTurnRequests,
        "refusal" => StopReason::Refusal,
        "cancelled" => StopReason::Cancelled,
        other => StopReason::Other(other.to_owned()),
    }
}

const LINK_BYTES: usize = 900;
const SCOPE_UNITS: usize = 300;
pub(super) const COMMAND_KEYS: [&str; 4] =
    ["CommandLine", "command_line", "commandLine", "command"];
pub(super) const CWD_KEYS: [&str; 5] = [
    "Cwd",
    "WorkingDirectory",
    "working_dir",
    "workingDir",
    "cwd",
];
pub(super) const PATH_KEYS: [&str; 6] = [
    "AbsolutePath",
    "TargetFile",
    "SearchPath",
    "path",
    "file_path",
    "Path",
];
pub(super) const TOOL_TEXT_BYTES: usize = 2000;

pub(super) enum SessionUpdate<'a> {
    Text(String, Option<&'a str>),
    Thought(String),
    Tool(&'a Value),
    Subagent(&'a Value),
    Usage(&'a Value),
    Config(&'a Value),
    Plan(&'a Value),
    Other,
}

impl SessionUpdate<'_> {
    pub(super) fn is_progress(&self, dialect: Dialect) -> bool {
        matches!(
            self,
            Self::Text(..) | Self::Thought(_) | Self::Tool(_) | Self::Usage(_)
        ) || dialect == Dialect::Codex && matches!(self, Self::Subagent(_))
    }
}

pub(super) fn session_update<'a>(params: &'a Value, session: &str) -> Option<SessionUpdate<'a>> {
    if params.get("sessionId")?.as_str()? != session {
        return None;
    }
    let update = params.get("update")?;
    Some(match update["sessionUpdate"].as_str()? {
        "agent_message_chunk" => SessionUpdate::Text(
            flatten_content(&update["content"]),
            update["messageId"].as_str(),
        ),
        "agent_thought_chunk" => SessionUpdate::Thought(flatten_content(&update["content"])),
        "tool_call" | "tool_call_update" => SessionUpdate::Tool(update),
        "subagent_update" => SessionUpdate::Subagent(update),
        "usage_update" => SessionUpdate::Usage(update),
        "config_option_update" => SessionUpdate::Config(update),
        "plan" => SessionUpdate::Plan(&update["entries"]),
        _ => SessionUpdate::Other,
    })
}

pub(super) fn starts_compaction(update: &Value) -> bool {
    update["_meta"]["jetbrains"]["air"]["contextCompaction"].is_object()
        || update["kind"] == "think" && update["title"] == "Compact conversation"
}

pub(super) fn announces(capabilities: &Value, name: &str) -> bool {
    capabilities["_meta"]["jetbrains"]["air"]["capabilities"]
        .as_array()
        .is_some_and(|known| known.iter().any(|known| known == name))
}

pub(super) fn launches_subagent(update: &Value) -> bool {
    update["_meta"]["claudeCode"]["toolResponse"]["status"] == "async_launched"
}

pub(super) fn tool_open(new_call: bool, status: Option<&str>) -> Option<bool> {
    match status {
        Some("completed" | "failed" | "cancelled" | "canceled") => Some(false),
        Some("pending" | "in_progress") => Some(true),
        _ => new_call.then_some(true),
    }
}

fn flatten_content(content: &Value) -> String {
    match content {
        Value::Array(items) => items.iter().map(flatten_content).collect(),
        Value::Object(map) => map
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| map.get("content").map(flatten_content))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

pub(super) fn bounded(text: &str) -> String {
    if text.len() <= TOOL_TEXT_BYTES {
        return text.to_owned();
    }
    let mut end = TOOL_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

pub(super) fn plan_exit(params: &Value) -> Option<&str> {
    let options = params["options"].as_array()?;
    if params["toolCall"]["kind"] != "switch_mode" {
        return None;
    }
    let mut exits = options
        .iter()
        .filter_map(|option| match option["optionId"].as_str()? {
            id @ ("exit-plan-bypass" | "implement_plan") => Some(id),
            _ => None,
        });
    let exit = exits.next()?;
    exits.next().is_none().then_some(exit)
}

pub(super) fn permission_outcome(option: Option<&str>) -> Value {
    match option {
        Some(id) => json!({"outcome":{"outcome":"selected","optionId":id}}),
        None => json!({"outcome":{"outcome":"cancelled"}}),
    }
}

pub(super) fn changes_mode(p: &Value) -> bool {
    p["toolCall"]["kind"] == "switch_mode" || p["_meta"]["claudeCode"]["toolName"] == "ExitPlanMode"
}

pub(super) fn names_tool(p: &Value) -> bool {
    let call = &p["toolCall"];
    [
        &call["kind"],
        &p["_meta"]["claudeCode"]["toolName"],
        &call["_meta"]["claudeCode"]["toolName"],
    ]
    .iter()
    .any(|name| name.as_str().is_some_and(|name| !name.is_empty()))
}

pub(super) fn opens_link(p: &Value) -> bool {
    p["mode"] == "url"
}

pub(super) fn asks_permission(method: &str, p: &Value) -> bool {
    method == "session/request_permission" || method == "elicitation/create" && opens_link(p)
}

pub(super) fn approval_outcome(p: &Value, option: Option<&str>) -> Value {
    if opens_link(p) {
        json!({"action": option.unwrap_or("cancel")})
    } else {
        permission_outcome(option)
    }
}

pub(super) fn is_approval_outcome(result: &Value, p: &Value, option: Option<&str>) -> bool {
    let expected = approval_outcome(p, option);
    if opens_link(p) {
        result["action"] == expected["action"]
    } else {
        result["outcome"] == expected["outcome"]
    }
}

pub(super) fn has_refusal_reason(result: &Value) -> bool {
    result["_meta"]["reason"]
        .as_str()
        .is_some_and(|reason| !reason.trim().is_empty())
}

pub(super) fn headless_refusal_outcome(p: &Value, allowed_cwd: &str) -> Value {
    let (deny, what) = match approval(p) {
        ChoiceRequest::Approval {
            detail,
            description,
            deny,
            ..
        } => {
            let summary = match description {
                Some(desc) if !detail.contains('\n') && !desc.trim().is_empty() => desc,
                _ => detail,
            };
            let rendered = CardText::Permission.render(&summary, &mut CardChanges::default());
            let collapsed = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
            (deny, bounded(&collapsed))
        }
        _ => (None, "권한 요청".to_owned()),
    };
    let mut outcome = approval_outcome(p, deny.as_deref());
    let reason = format!(
        "무인 프로젝트 실행에서는 추가 권한 승인을 받을 수 없어 요청을 거절했습니다. 거절된 요청: {what}. 허용된 작업 폴더: {allowed_cwd}. 허용된 작업 폴더 안에서 추가 권한이 필요 없는 방법으로 작업을 이어 가세요."
    );
    if let Some(map) = outcome.as_object_mut() {
        map.insert(
            "_meta".to_owned(),
            json!({
                "reason": reason,
                "allowedWorkingDirectory": allowed_cwd,
            }),
        );
    }
    outcome
}

fn shown_whole(text: &str) -> bool {
    let mut changes = CardChanges::default();
    let shown = CardText::Permission.render(text, &mut changes);
    changes.unchanged_except_home()
        && shown.split_whitespace().collect::<Vec<_>>().join(" ") == shown
        && discord_message_units(&shown) <= SCOPE_UNITS
}

fn link_approval(
    (server, url, message): (Option<&str>, &str, Option<&str>),
    allow: Option<String>,
    deny: Option<String>,
) -> ChoiceRequest {
    let server = server.map_or_else(
        || "연결 프로그램이 알려 주지 않음".to_owned(),
        |name| name.chars().take(80).collect(),
    );
    let whole = server.chars().all(|c| !c.is_control())
        && (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= LINK_BYTES
        && url.bytes().all(|byte| byte.is_ascii_graphic())
        && CardText::Permission.render(url, &mut CardChanges::default()) == url;
    let message = message.unwrap_or_default();
    ChoiceRequest::Approval {
        detail: format!("서버 이름: {server}\n{url}"),
        description: Some(format!(
            "링크 열기. 아래 주소를 복사해 직접 열어 주세요. {message}"
        )),
        reason: None,
        directory: None,
        private: false,
        allow: allow.filter(|_| whole),
        deny,
    }
}

fn permission_scope(asked: &Value) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for (key, value) in asked.as_object()?.iter().filter(|(_, v)| !v.is_null()) {
        match key.as_str() {
            "network" => {
                for (key, value) in value.as_object()?.iter().filter(|(_, v)| !v.is_null()) {
                    match (key.as_str(), value.as_bool()) {
                        ("enabled", Some(true)) => parts.push("네트워크 연결".into()),
                        ("enabled", Some(false)) => {}
                        _ => return None,
                    }
                }
            }
            "fileSystem" => {
                for (access, paths) in value.as_object()?.iter().filter(|(_, v)| !v.is_null()) {
                    if access == "globScanMaxDepth" {
                        continue;
                    }
                    for entry in paths.as_array()? {
                        let (access, path) = match access.as_str() {
                            "read" | "write" => (access.as_str(), entry.as_str()?.to_owned()),
                            "entries" => {
                                let path = &entry["path"];
                                let path = match path["type"].as_str()? {
                                    "path" => path["path"].as_str()?.to_owned(),
                                    "glob_pattern" => path["pattern"].as_str()?.to_owned(),
                                    "special" => path.get("value")?.to_string(),
                                    _ => return None,
                                };
                                (entry["access"].as_str()?, path)
                            }
                            _ => return None,
                        };
                        let access = match access {
                            "read" => "읽기",
                            "write" => "쓰기",
                            other => other,
                        };
                        let part = format!("{access} {path}");
                        if !parts.contains(&part) {
                            parts.push(part);
                        }
                    }
                }
            }
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

pub(super) fn with_deadline(mut params: Value, observed_ms: Option<i64>) -> Value {
    if let Some(limit) = params["_meta"]["codex"]["autoResolutionMs"].as_i64() {
        params["_meta"]["codex"]["answerBy"] =
            observed_ms.map(|at| at.saturating_add(limit)).into();
    }
    params
}

pub(super) fn approval(p: &Value) -> ChoiceRequest {
    if opens_link(p) {
        let link = (
            None,
            p["url"].as_str().unwrap_or_default(),
            p["message"].as_str(),
        );
        return link_approval(link, Some("accept".into()), Some("decline".into()));
    }
    let call = &p["toolCall"];
    let options = p["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let once = |kind: &str, required: Option<&str>| {
        let mut matches = options
            .iter()
            .filter(|o| o["kind"] == kind && required.is_none_or(|id| o["optionId"] == id));
        let id = matches.next()?["optionId"].as_str()?;
        (!id.is_empty()
            && matches.next().is_none()
            && options.iter().filter(|o| o["optionId"] == id).count() == 1)
            .then(|| id.to_owned())
    };
    let identified = call["toolCallId"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    let raw = &call["rawInput"];
    let allow = once("allow_once", Some("allow_permissions_turn"))
        .or_else(|| once("allow_once", None))
        .filter(|_| identified);
    let deny = once("reject_once", Some("decline")).or_else(|| once("reject_once", None));
    if call["kind"] == "fetch"
        && let (Some(server), Some(url)) = (raw["serverName"].as_str(), raw["url"].as_str())
    {
        return link_approval(
            (Some(server), url, raw["description"].as_str()),
            allow,
            deny,
        );
    }
    let asks_scope = raw.get("permissions").is_some()
        || allow
            .as_deref()
            .is_some_and(|id| id.starts_with("allow_permissions"));
    let scope = permission_scope(&raw["permissions"]);
    let unique = |keys: &[&str]| {
        let mut values = keys.iter().filter_map(|key| raw.get(*key));
        let first = values.next()?;
        values.all(|v| v == first).then_some(first)
    };
    let input = json!({
        "command":unique(&COMMAND_KEYS),
        "file_path":unique(&PATH_KEYS),
        "description":scope.as_deref().map(Value::from).or_else(|| unique(&["description", "toolSummary"]).cloned()),
        "cwd":unique(&CWD_KEYS)
    });
    let kind = call["kind"].as_str().unwrap_or_default();
    let name = p["_meta"]["claudeCode"]["toolName"]
        .as_str()
        .or_else(|| call["_meta"]["claudeCode"]["toolName"].as_str())
        .filter(|name| kind != "execute" || *name == "Bash")
        .or((!kind.is_empty()).then_some(kind))
        .or(input["command"]
            .as_str()
            .and_then(|command| (!command.trim().is_empty()).then_some("execute")))
        .unwrap_or_default();
    let mut request = ChoiceRequest::approval(
        name,
        &input,
        "",
        raw["justification"]
            .as_str()
            .or_else(|| p["permission_reason"].as_str())
            .or_else(|| {
                let told = &p["_meta"]["jetbrains"]["air"]["permission"]["description"];
                told.as_str()?.strip_prefix("Reason: ")
            }),
        allow,
        deny,
    );
    if let ChoiceRequest::Approval {
        description, allow, ..
    } = &mut request
        && asks_scope
        && (scope.is_none() || !description.as_deref().is_some_and(shown_whole))
    {
        *allow = None;
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::agy_acp::{compose_envelope, refresh_guide};

    #[test]
    fn anchor_boundaries_preserve_wrapped_and_standalone_memory() {
        let base = PromptSection::Base.frame("base");
        let bare = "[ANCHOR MEMORY]\n- one";
        let wrapped = format!("{ANCHOR_CONTEXT_START}policy\n\n{bare}{ANCHOR_CONTEXT_END}");
        for anchor in [bare, &wrapped] {
            for prefix in [base.clone(), format!("{base}\n\nrole body\n")] {
                let system = format!("{prefix}\n\n{anchor}");
                let next = system.replace("- one", "- two");
                let (params, _) =
                    foreground_prompt("sid", "hi", Some(&next), Some(system_hash(&system)));
                let delta = refresh_guide(&anchor.replace("- one", "- two"));
                assert_eq!(params["prompt"][0]["text"], compose_envelope(&delta, "hi"));
            }
        }
        let broken = format!("{base}\n\n{ANCHOR_CONTEXT_START}policy\n\n{bare}");
        let (params, _) = foreground_prompt("sid", "hi", Some(&broken), Some(system_hash(&base)));
        assert_eq!(params["prompt"][0]["text"], compose_envelope(&broken, "hi"));
    }

    #[test]
    fn system_resend_skips_expired_recovery_and_separator_only_changes() {
        let base = PromptSection::Base.frame("base");
        let guide = PromptSection::RuntimeGuide.frame("guide");
        let regular = format!("{base}\n\n{guide}");
        let restored = format!(
            "{regular}\n\n[직전 세션 session_id=old]\n\n[이전 대화 복원]\nquoted\n\n[이전 대화 복원 끝]"
        );
        let spaced = format!("{base}\n\n\n{guide}");
        for previous in [&restored, &spaced] {
            let (params, changed) =
                foreground_prompt("sid", "next", Some(&regular), Some(system_hash(previous)));
            assert_eq!(params, prompt_params("sid", "next"));
            assert!(changed.is_none());
        }
        let updated = PromptSection::RuntimeGuide.frame("updated");
        let next = format!("{base}\n\n{updated}");
        let (params, _) = foreground_prompt("sid", "hi", Some(&next), Some(system_hash(&restored)));
        assert_eq!(
            params["prompt"][0]["text"],
            compose_envelope(&refresh_guide(&updated), "hi")
        );
    }
}
