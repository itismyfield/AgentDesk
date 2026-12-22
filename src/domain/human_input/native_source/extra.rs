use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stored {
    Flag(bool),
    Text(Box<str>),
    Encoded(Box<str>),
    Exact(Box<Value>),
}

impl From<Value> for Stored {
    fn from(value: Value) -> Self {
        match value {
            Value::Bool(flag) => Self::Flag(flag),
            Value::String(text) => Self::Text(text.into()),
            value => {
                let encoded = value.to_string();
                if serde_json::from_str::<Value>(&encoded).is_ok_and(|decoded| decoded == value) {
                    Self::Encoded(encoded.into())
                } else {
                    Self::Exact(Box::new(value))
                }
            }
        }
    }
}

impl Stored {
    fn value(&self) -> Value {
        match self {
            Self::Flag(flag) => Value::Bool(*flag),
            Self::Text(text) => Value::String(text.to_string()),
            Self::Encoded(encoded) => serde_json::from_str(encoded).unwrap_or_default(),
            Self::Exact(value) => value.as_ref().clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extra(Vec<(Cow<'static, str>, Stored)>);

impl Extra {
    fn position(&self, name: &str) -> Result<usize, usize> {
        self.0
            .binary_search_by(|(known, _)| known.as_ref().cmp(name))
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
        serializer.collect_map(self.0.iter().map(|(name, stored)| (name, stored.value())))
    }
}

impl<'de> Deserialize<'de> for Extra {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Map::deserialize(deserializer)?.into_iter().collect())
    }
}
