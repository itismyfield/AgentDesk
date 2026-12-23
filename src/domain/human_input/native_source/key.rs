use super::{Execution, Extra};
use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Typed {
    attempt: Box<Attempt>,
    identity: Identity,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Attempt {
    nonce: Box<str>,
    provider: Box<str>,
    source: AttemptSource,
    target: Target,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Target {
    execution_nonce: Box<str>,
    host: Box<str>,
    owner: Box<str>,
    root: Box<str>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum AttemptSource {
    Existing {
        file: [u64; 2],
        #[serde(deserialize_with = "source_kind")]
        kind: ExistingKind,
        offset: u64,
        session_id: Box<str>,
        transcript: Box<str>,
        #[serde(flatten)]
        extra: Extra,
    },
    PreSource {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        binding_watermark: Option<Box<str>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        expected_session_id: Option<Box<str>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        expected_transcript: Option<Box<str>>,
        #[serde(deserialize_with = "source_kind")]
        kind: PreSourceKind,
        #[serde(flatten)]
        extra: Extra,
    },
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExistingKind {
    Existing,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PreSourceKind {
    PreSource,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Identity {
    primary: u64,
    #[serde(
        default,
        deserialize_with = "generation",
        skip_serializing_if = "Option::is_none"
    )]
    queued_generation: Option<u64>,
    sources: Box<[Message]>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Message {
    message_id: u64,
    queued_generation: u64,
    #[serde(flatten)]
    extra: Extra,
}

fn source_kind<'de, D: Deserializer<'de>, K: Deserialize<'de>>(d: D) -> Result<K, D::Error> {
    K::deserialize(String::deserialize(d)?.into_deserializer())
}

fn generation<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}

#[derive(Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(untagged)]
enum Shape {
    Typed(Typed),
    Opaque(Value),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key(Arc<Shape>);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Expected<'a> {
    Existing {
        session_id: &'a str,
        transcript: &'a str,
        file: [u64; 2],
        offset: u64,
    },
    PreSource {
        #[serde(borrow, rename = "expected_session_id")]
        session_id: Option<&'a str>,
        #[serde(borrow, rename = "expected_transcript")]
        transcript: Option<&'a str>,
        #[serde(borrow)]
        binding_watermark: Option<&'a str>,
    },
}

impl From<Value> for Key {
    fn from(value: Value) -> Self {
        Self::from(&value)
    }
}

impl From<&Value> for Key {
    fn from(value: &Value) -> Self {
        Self(Arc::new(match Typed::deserialize(value) {
            Ok(typed) => Shape::Typed(typed),
            Err(_) => Shape::Opaque(value.clone()),
        }))
    }
}

impl From<&Key> for Key {
    fn from(key: &Key) -> Self {
        key.clone()
    }
}

impl PartialEq<Value> for Key {
    fn eq(&self, other: &Value) -> bool {
        self.to_value() == *other
    }
}

impl Typed {
    fn extended(&self) -> bool {
        let source = match &self.attempt.source {
            AttemptSource::Existing { extra, .. } | AttemptSource::PreSource { extra, .. } => extra,
        };
        !self.extra.is_empty()
            || !self.attempt.extra.is_empty()
            || !self.attempt.target.extra.is_empty()
            || !source.is_empty()
            || !self.identity.extra.is_empty()
            || self.identity.sources.iter().any(|s| !s.extra.is_empty())
    }
}

impl Serialize for Key {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &*self.0 {
            Shape::Typed(typed) if typed.extended() => json!(typed).serialize(serializer),
            Shape::Typed(typed) => typed.serialize(serializer),
            Shape::Opaque(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Shape::deserialize(deserializer).map(|shape| Self(Arc::new(shape)))
    }
}

impl Key {
    pub fn to_value(&self) -> Value {
        match &*self.0 {
            Shape::Typed(typed) => json!(typed),
            Shape::Opaque(value) => value.clone(),
        }
    }

    pub fn identity(&self) -> Value {
        match &*self.0 {
            Shape::Typed(typed) => json!(typed.identity),
            Shape::Opaque(value) => value["identity"].clone(),
        }
    }

    pub fn target(&self) -> Value {
        match &*self.0 {
            Shape::Typed(typed) => json!(typed.attempt.target),
            Shape::Opaque(value) => value["attempt"]["target"].clone(),
        }
    }

    pub fn matches_input(&self, input: &Value) -> bool {
        let (identity, attempt) = (&input["identity"], &input["attempt"]);
        match &*self.0 {
            Shape::Typed(typed) => {
                identity["primary"] == typed.identity.primary
                    && Identity::deserialize(identity).is_ok_and(|id| id == typed.identity)
                    && Attempt::deserialize(attempt).is_ok_and(|a| a == *typed.attempt)
            }
            Shape::Opaque(value) => value["identity"] == *identity && value["attempt"] == *attempt,
        }
    }

    pub fn nonce(&self) -> Option<&str> {
        self.text(|typed| &typed.attempt.nonce, "/attempt/nonce")
    }

    pub fn provider(&self) -> Option<&str> {
        self.text(|typed| &typed.attempt.provider, "/attempt/provider")
    }

    pub fn owner(&self) -> Option<&str> {
        self.text(|typed| &typed.attempt.target.owner, "/attempt/target/owner")
    }

    pub fn host(&self) -> Option<&str> {
        self.text(|typed| &typed.attempt.target.host, "/attempt/target/host")
    }

    pub fn root(&self) -> Option<&str> {
        self.text(|typed| &typed.attempt.target.root, "/attempt/target/root")
    }

    pub fn execution_nonce(&self) -> Option<&str> {
        self.text(
            |typed| &typed.attempt.target.execution_nonce,
            "/attempt/target/execution_nonce",
        )
    }

    pub fn execution(&self) -> Option<Execution<'_>> {
        Execution::target(self.host()?, self.owner(), self.execution_nonce()?)
    }

    pub fn primary(&self) -> Option<u64> {
        match &*self.0 {
            Shape::Typed(typed) => Some(typed.identity.primary),
            Shape::Opaque(value) => value["identity"]["primary"].as_u64(),
        }
    }

    pub fn queued_generation(&self) -> Option<u64> {
        match &*self.0 {
            Shape::Typed(typed) => typed.identity.queued_generation,
            Shape::Opaque(value) => value["identity"]["queued_generation"].as_u64(),
        }
    }

    pub fn messages(&self) -> Vec<Option<u64>> {
        match &*self.0 {
            Shape::Typed(typed) => {
                let sources = typed.identity.sources.iter();
                sources.map(|source| Some(source.message_id)).collect()
            }
            Shape::Opaque(value) => {
                let sources = value["identity"]["sources"].as_array();
                let ids = sources.into_iter().flatten();
                ids.map(|source| source["message_id"].as_u64()).collect()
            }
        }
    }

    pub fn same_target(&self, other: &Self) -> bool {
        match (&*self.0, &*other.0) {
            (Shape::Typed(a), Shape::Typed(b)) => a.attempt.target == b.attempt.target,
            (Shape::Opaque(a), _) => other.targets(&a["attempt"]["target"]),
            (_, Shape::Opaque(b)) => self.targets(&b["attempt"]["target"]),
        }
    }

    pub fn targets(&self, target: &Value) -> bool {
        match &*self.0 {
            Shape::Typed(typed) => {
                let known = &typed.attempt.target;
                if !known.extra.is_empty() {
                    return json!(known) == *target;
                }
                target.as_object().is_some_and(|fields| fields.len() == 4)
                    && target["execution_nonce"] == *known.execution_nonce
                    && target["host"] == *known.host
                    && target["owner"] == *known.owner
                    && target["root"] == *known.root
            }
            Shape::Opaque(value) => value["attempt"]["target"] == *target,
        }
    }

    pub fn expected(&self) -> Option<Expected<'_>> {
        match &*self.0 {
            Shape::Typed(typed) => Some(match &typed.attempt.source {
                AttemptSource::Existing {
                    file,
                    offset,
                    session_id,
                    transcript,
                    ..
                } => Expected::Existing {
                    session_id,
                    transcript,
                    file: *file,
                    offset: *offset,
                },
                AttemptSource::PreSource {
                    binding_watermark,
                    expected_session_id,
                    expected_transcript,
                    ..
                } => Expected::PreSource {
                    session_id: expected_session_id.as_deref(),
                    transcript: expected_transcript.as_deref(),
                    binding_watermark: binding_watermark.as_deref(),
                },
            }),
            Shape::Opaque(value) => Expected::deserialize(&value["attempt"]["source"]).ok(),
        }
    }

    pub fn session(&self) -> Option<&str> {
        match &*self.0 {
            Shape::Typed(typed) => match &typed.attempt.source {
                AttemptSource::Existing { session_id, .. } => Some(session_id),
                AttemptSource::PreSource {
                    expected_session_id,
                    extra,
                    ..
                } => extra.text("session_id").or(expected_session_id.as_deref()),
            },
            Shape::Opaque(value) => {
                let source = &value["attempt"]["source"];
                source["session_id"]
                    .as_str()
                    .or_else(|| source["expected_session_id"].as_str())
            }
        }
    }

    pub fn expected_transcript(&self) -> Option<&str> {
        match &*self.0 {
            Shape::Typed(typed) => match &typed.attempt.source {
                AttemptSource::Existing { extra, .. } => extra.text("expected_transcript"),
                AttemptSource::PreSource {
                    expected_transcript,
                    ..
                } => expected_transcript.as_deref(),
            },
            Shape::Opaque(value) => value["attempt"]["source"]["expected_transcript"].as_str(),
        }
    }

    fn text(&self, known: impl FnOnce(&Typed) -> &str, pointer: &str) -> Option<&str> {
        match &*self.0 {
            Shape::Typed(typed) => Some(known(typed)),
            Shape::Opaque(value) => value.pointer(pointer)?.as_str(),
        }
    }
}

#[cfg(test)]
mod measurements {
    use super::{Key, Shape, Value};

    fn json_nodes(value: &Value) -> usize {
        1 + match value {
            Value::Array(items) => items.iter().map(json_nodes).sum::<usize>(),
            Value::Object(fields) => fields.values().map(json_nodes).sum::<usize>(),
            _ => 0,
        }
    }

    impl Key {
        pub(crate) fn json_node_counts(&self) -> (usize, usize) {
            let before = json_nodes(&self.to_value());
            match &*self.0 {
                Shape::Typed(_) => (before, 0),
                Shape::Opaque(_) => (before, before),
            }
        }
    }
}
