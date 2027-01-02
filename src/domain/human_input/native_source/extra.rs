use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};
use std::borrow::Cow;
use std::sync::Arc;

const KNOWN: &[&str] = &[
    "agent_id",
    "any_key",
    "channel_name",
    "closed_episode_ack",
    "closed_episode_proof",
    "control_intent",
    "control_proof",
    "execution",
    "followup_reply_context",
    "foreign_prompt_barrier",
    "input_origin_ids",
    "logical_channel_id",
    "native_proof",
    "not_sent",
    "person_wrote",
    "request_owner_user_id",
    "session_key",
    "started_at",
    "thread_id",
    "thread_title",
    "tmux_session_name",
    "user_text",
    "worktree_path",
];

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
enum Stored {
    Flag(bool),
    Text(Box<str>),
    Null,
    Number(Number),
    Array(Box<[Stored]>),
    Object(Extra),
}

impl From<Value> for Stored {
    fn from(value: Value) -> Self {
        match value {
            Value::Bool(flag) => Self::Flag(flag),
            Value::String(text) => Self::Text(text.into()),
            Value::Null => Self::Null,
            Value::Number(number) => Self::Number(number),
            Value::Array(items) => Self::Array(items.into_iter().map(Self::from).collect()),
            Value::Object(fields) => Self::Object(fields.into_iter().collect()),
        }
    }
}

impl Stored {
    fn value(&self) -> Value {
        serde_json::json!(self)
    }
}

type Field = (Cow<'static, str>, Stored);

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Extra(Option<Arc<Vec<Field>>>);

impl Extra {
    fn fields(&self) -> &[Field] {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }

    fn position(&self, name: &str) -> Result<usize, usize> {
        self.fields()
            .binary_search_by(|(known, _)| known.as_ref().cmp(name))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn text(&self, name: &str) -> Option<&str> {
        match &self.fields()[self.position(name).ok()?].1 {
            Stored::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.position(name).is_ok()
    }

    pub fn is_true(&self, name: &str) -> bool {
        self.position(name)
            .is_ok_and(|at| self.fields()[at].1 == Stored::Flag(true))
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        self.position(name)
            .ok()
            .map(|at| self.fields()[at].1.value())
    }

    pub fn insert(&mut self, name: String, value: Value) -> Option<Value> {
        let stored = Stored::from(value);
        let position = self.position(&name);
        let fields = Arc::make_mut(self.0.get_or_insert_default());
        match position {
            Ok(at) => Some(std::mem::replace(&mut fields[at].1, stored).value()),
            Err(at) => {
                let known = KNOWN.binary_search(&name.as_str()).ok().map(|at| KNOWN[at]);
                fields.reserve_exact(1);
                fields.insert(at, (known.map_or(Cow::Owned(name), Cow::Borrowed), stored));
                None
            }
        }
    }

    pub fn remove(&mut self, name: &str) -> Option<Value> {
        let at = self.position(name).ok()?;
        let fields = Arc::make_mut(self.0.as_mut()?);
        let value = fields.remove(at).1.value();
        if fields.is_empty() {
            self.0 = None;
        }
        Some(value)
    }
}

impl FromIterator<(String, Value)> for Extra {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(fields: I) -> Self {
        let mut extra = Self::default();
        for (name, value) in fields {
            extra.insert(name, value);
        }
        extra
    }
}

impl Serialize for Extra {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.fields().iter().map(|(name, stored)| (name, stored)))
    }
}

impl<'de> Deserialize<'de> for Extra {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Map::deserialize(deserializer)?.into_iter().collect())
    }
}
