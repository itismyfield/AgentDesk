use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;
use tokio::sync::watch;

pub(crate) const CLAUDE_RM_WAIT: &str = "CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT";

#[derive(Default)]
pub struct Requests {
    pub(crate) stopped:
        std::collections::HashMap<(String, Option<String>), chrono::DateTime<chrono::Utc>>,
    pub(crate) live: std::collections::BTreeMap<u64, Pending>,
}

pub(crate) struct Pending {
    pub(crate) channel: u64,
    pub(crate) nonce: String,
    pub(crate) id: String,
    pub(crate) started: chrono::DateTime<chrono::Utc>,
    pub(crate) agent: Value,
    pub(crate) question: ChoiceRequest,
    pub(crate) sender: tokio::sync::oneshot::Sender<bool>,
}

pub static CHOICE_REQUESTS: LazyLock<watch::Sender<Requests>> = LazyLock::new(Default::default);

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
        private: bool,
        allow: Option<String>,
        deny: Option<String>,
    },
    Question {
        title: String,
        options: Vec<(String, String)>,
    },
}

impl ChoiceRequest {
    pub(crate) fn approval(
        name: &str,
        input: &Value,
        agent: &str,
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
        let name = if name.is_empty() { "도구" } else { name };
        let mut detail = format!("{} {}", label(agent), label(name))
            .trim()
            .to_owned();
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
        Self::Approval {
            detail,
            private: !command,
            allow: allow.filter(|_| {
                !command || target.is_some_and(|s| !s.contains("...") && !s.contains('…'))
            }),
            deny,
        }
    }

    pub(crate) fn single(input: &Value, field: &str) -> Option<Self> {
        let [q] = input["questions"].as_array()?.as_slice() else {
            return None;
        };
        Self::question(q, "options", field)
    }

    pub(crate) fn question(q: &Value, options: &str, field: &str) -> Option<Self> {
        let mut items = q[options].as_array()?.as_slice();
        if let [rest @ .., last] = items
            && field == "const"
            && last["const"] == "None of the above"
            && last["description"] == "Provide a different answer in the note field."
        {
            items = rest;
        }
        if q["multiSelect"] == true || q["isSecret"] == true || !(1..=9).contains(&items.len()) {
            return None;
        }
        let option = |it: &Value| {
            let label = if field.is_empty() { it } else { &it[field] };
            let label = label.as_str()?.to_owned();
            let about = it["description"].as_str().unwrap_or_default();
            (!label.trim().is_empty()).then(|| (label, about.into()))
        };
        let title = match field {
            "label" => &q["question"],
            _ => &q["title"],
        };
        let title = title.as_str()?.to_owned();
        let options = items.iter().map(option).collect::<Option<_>>()?;
        Some(Self::Question { title, options })
    }
}
