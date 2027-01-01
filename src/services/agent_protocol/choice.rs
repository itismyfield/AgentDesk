use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;
use tokio::sync::watch;

const UNKNOWN_ACTION: &str = "무엇을 하려는지 확인하지 못했어요.";

pub(crate) const CLAUDE_RM_WAIT: &str = "CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT";

#[derive(Default)]
pub struct Requests {
    pub(crate) stopped: std::collections::HashMap<(String, Option<String>), DateTime<Utc>>,
    pub(crate) expired: std::collections::HashMap<String, DateTime<Utc>>,
    pub(crate) live: std::collections::BTreeMap<u64, Pending>,
}

pub(crate) struct Pending {
    pub(crate) provider: String,
    pub(crate) channel: u64,
    pub(crate) nonce: String,
    pub(crate) id: String,
    pub(crate) call: String,
    pub(crate) started: DateTime<Utc>,
    pub(crate) agent: Value,
    pub(crate) question: ChoiceRequest,
    pub(crate) sender: tokio::sync::oneshot::Sender<(Value, tokio::sync::mpsc::Sender<bool>)>,
}

pub static CHOICE_REQUESTS: LazyLock<watch::Sender<Requests>> = LazyLock::new(Default::default);

pub fn stop_pending(nonce: &str, at: DateTime<Utc>, agent: Option<&Value>) -> bool {
    let mut removed = false;
    CHOICE_REQUESTS.send_modify(|requests| {
        let before = Utc::now() - chrono::Duration::days(1);
        requests.stopped.retain(|_, end| *end > before);
        let mut mark = |owner: &str, id: &Value| {
            let who = (owner.to_owned(), id.as_str().map(str::to_owned));
            let end = requests.stopped.entry(who).or_insert(at);
            *end = (*end).max(at);
        };
        if let Some(id) = agent {
            mark(nonce, id);
        }
        requests.live.retain(|_, p| {
            let matches = agent.map_or_else(|| p.agent.is_string(), |id| *id == p.agent);
            if p.nonce != nonce || p.started > at || !matches {
                return true;
            }
            mark(nonce, &p.agent);
            mark(&p.id, &Value::Null);
            removed = true;
            false
        });
    });
    removed
}

pub(crate) fn permission_call(nonce: &str, payload: &Value) -> String {
    let call = [
        &Value::from(nonce),
        &payload["agent_id"],
        &payload["tool_name"],
        &payload["tool_input"],
    ];
    blake3::hash(serde_json::json!(call).to_string().as_bytes()).to_string()
}

pub(crate) fn expire_pending(nonce: &str, payload: &Value, at: DateTime<Utc>) {
    let call = permission_call(nonce, payload);
    CHOICE_REQUESTS.send_modify(|requests| {
        let before = Utc::now() - chrono::Duration::days(1);
        let Requests { expired, live, .. } = requests;
        expired.retain(|_, end| *end > before);
        live.retain(|_, p| {
            let ended = p.call == call && p.started <= at;
            if ended {
                expired.insert(p.id.clone(), at);
            }
            !ended
        });
        expired.insert(call, at);
    });
}

pub fn permission_expired(id: &str) -> bool {
    CHOICE_REQUESTS.borrow().expired.contains_key(id)
}

pub fn only_permission(nonce: &str) -> bool {
    let requests = CHOICE_REQUESTS.borrow();
    requests.live.values().filter(|p| p.nonce == nonce).count() == 1
}

pub fn permission_stopped(id: &str) -> bool {
    let requests = CHOICE_REQUESTS.borrow();
    requests.stopped.contains_key(&(id.to_owned(), None))
}

pub fn permission_open(nonce: &str) -> bool {
    CHOICE_REQUESTS
        .borrow()
        .live
        .values()
        .any(|p| p.nonce == nonce)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChoiceRequest {
    Permission(String, String),
    Approval {
        detail: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        directory: Option<String>,
        private: bool,
        allow: Option<String>,
        deny: Option<String>,
    },
    Question {
        title: String,
        options: Vec<(String, String)>,
        #[serde(default)]
        multiple: bool,
        #[serde(default)]
        written: bool,
    },
}

impl ChoiceRequest {
    pub(crate) fn approval(
        name: &str,
        input: &Value,
        agent: &str,
        reason: Option<&str>,
        allow: Option<String>,
        deny: Option<String>,
    ) -> Self {
        let command = matches!(name, "Bash" | "execute");
        let label = |s: &str| {
            s.chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .take(80)
                .collect::<String>()
        };
        let shown = if name.is_empty() {
            UNKNOWN_ACTION.to_owned()
        } else {
            label(name)
        };
        let mut detail = format!("{} {shown}", label(agent)).trim().to_owned();
        let target = if command {
            input["command"].as_str().filter(|c| !c.trim().is_empty())
        } else if matches!(name, "Edit" | "Write" | "Read" | "edit" | "read") {
            input["file_path"]
                .as_str()
                .and_then(|p| p.rsplit(['/', '\\']).next())
        } else {
            None
        };
        if let Some(value) = target {
            detail.push('\n');
            detail.push_str(value);
        }
        let field = |key: &str| input[key].as_str().map(str::to_owned);
        let complete = |s: &str| {
            !s.contains('…')
                && s.match_indices("...").all(|(at, _)| {
                    s[..at].trim_end().ends_with(['[', '{', '(', ','])
                        && s[at + 3..]
                            .starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
                })
        };
        Self::Approval {
            detail,
            description: field("description")
                .filter(|text| !text.trim().is_empty())
                .map(|text| {
                    if command || matches!(name, "" | "Task") {
                        text
                    } else {
                        format!("{} · {text}", label(name))
                    }
                }),
            reason: reason.map(str::to_owned),
            directory: command.then(|| field("cwd")).flatten(),
            private: !command,
            allow: allow.filter(|_| !command || target.is_some_and(complete)),
            deny,
        }
    }

    pub(crate) fn single(input: &Value, field: &str) -> Option<Self> {
        let [q] = input["questions"].as_array()?.as_slice() else {
            return None;
        };
        Self::question(q, "options", field, None)
    }

    pub(crate) fn question(
        q: &Value,
        options: &str,
        field: &str,
        message: Option<&str>,
    ) -> Option<Self> {
        let array = field == "const" && q["type"] == "array";
        let listed = ["oneOf", "anyOf", "enum"]
            .iter()
            .any(|key| q.get(key).is_some());
        let kind = q["type"].as_str().filter(|_| field == "const" && !listed);
        let written = matches!(kind, Some("string" | "integer" | "number"));
        let yes_no = Value::from(vec!["예", "아니요"]);
        let multiple = array || q["multiSelect"] == true;
        let source = if array { &q["items"] } else { q };
        let (items, field) = if kind == Some("boolean") {
            (&yes_no, "")
        } else if field == "const" && source["enum"].is_array() {
            (&source["enum"], "")
        } else if field == "const" && source["anyOf"].is_array() {
            (&source["anyOf"], field)
        } else {
            (&source[options], field)
        };
        let mut items = match items.as_array() {
            Some(items) => items.as_slice(),
            None if written => &[],
            None => return None,
        };
        if let [rest @ .., last] = items
            && field == "const"
            && last["const"] == "None of the above"
            && last["description"] == "Provide a different answer in the note field."
        {
            items = rest;
        }
        let max = if multiple { 25 } else { 9 };
        if q["isSecret"] == true
            || q["format"] == "password"
            || source["format"] == "password"
            || !written && !(1..=max).contains(&items.len())
        {
            return None;
        }
        let option = |it: &Value| {
            let label = if field.is_empty() { it } else { &it[field] };
            let label = label.as_str()?.to_owned();
            let title = it["title"].as_str().filter(|name| !name.trim().is_empty());
            let description = it["description"].as_str();
            let about = if field == "const" && message.is_some() {
                title.or(description)
            } else {
                description.or(title).filter(|about| *about != label)
            }
            .unwrap_or_default();
            (!label.trim().is_empty()).then(|| (label, about.into()))
        };
        let title = match field {
            "label" => &q["question"],
            _ => &q["title"],
        };
        let title = title.as_str().or_else(|| q["description"].as_str());
        let message = message.map(
            |s| match s.trim().strip_prefix("The agent has a question.") {
                Some(rest) if rest.trim().is_empty() && title.is_none() => {
                    "질문을 확인하고 답해 주세요."
                }
                Some(rest) => rest.trim(),
                None => s.trim(),
            },
        );
        let title = match (message.filter(|s| !s.is_empty()), title) {
            (Some(question), Some(label)) if question != label && !label.is_empty() => {
                format!("{question}\n{label}")
            }
            (Some(question), _) => question.to_owned(),
            (_, title) => title?.to_owned(),
        };
        let options = items.iter().map(option).collect::<Option<_>>()?;
        Some(Self::Question {
            title,
            options,
            multiple,
            written,
        })
    }
}
