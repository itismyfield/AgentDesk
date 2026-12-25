use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};
use std::borrow::Cow;

const KNOWN: [&str; 9] = [
    "any_key",
    "closed_episode_ack",
    "closed_episode_proof",
    "control_intent",
    "control_proof",
    "execution",
    "foreign_prompt_barrier",
    "native_proof",
    "not_sent",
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Extra(Vec<(Cow<'static, str>, Stored)>);

impl Extra {
    fn position(&self, name: &str) -> Result<usize, usize> {
        self.0
            .binary_search_by(|(known, _)| known.as_ref().cmp(name))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn text(&self, name: &str) -> Option<&str> {
        match &self.0[self.position(name).ok()?].1 {
            Stored::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.position(name).is_ok()
    }

    pub fn is_true(&self, name: &str) -> bool {
        self.position(name)
            .is_ok_and(|at| self.0[at].1 == Stored::Flag(true))
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        self.position(name).ok().map(|at| self.0[at].1.value())
    }

    pub fn insert(&mut self, name: String, value: Value) -> Option<Value> {
        let stored = Stored::from(value);
        match self.position(&name) {
            Ok(at) => Some(std::mem::replace(&mut self.0[at].1, stored).value()),
            Err(at) => {
                let known = KNOWN.into_iter().find(|known| *known == name);
                self.0.reserve_exact(1);
                self.0
                    .insert(at, (known.map_or(Cow::Owned(name), Cow::Borrowed), stored));
                None
            }
        }
    }

    pub fn remove(&mut self, name: &str) -> Option<Value> {
        let at = self.position(name).ok()?;
        Some(self.0.remove(at).1.value())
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
        serializer.collect_map(self.0.iter().map(|(name, stored)| (name, stored)))
    }
}

impl<'de> Deserialize<'de> for Extra {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Map::deserialize(deserializer)?.into_iter().collect())
    }
}
