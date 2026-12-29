use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;
use tokio::sync::watch;

pub static CHOICE_REQUESTS: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChoiceRequest {
    Permission(String, String),
    Approval {
        detail: String,
        allow: Option<String>,
        deny: Option<String>,
    },
    Question {
        title: String,
        options: Vec<(String, String)>,
    },
}

impl ChoiceRequest {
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
