use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Typed {
    attempt: Attempt,
    identity: Identity,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Attempt {
    nonce: Box<str>,
    provider: Box<str>,
    source: AttemptSource,
    target: Target,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Target {
    execution_nonce: Box<str>,
    host: Box<str>,
    owner: Box<str>,
    root: Box<str>,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum AttemptSource {
    Existing {
        file: [u64; 2],
        kind: ExistingKind,
        offset: u64,
        session_id: Box<str>,
        transcript: Box<str>,
    },
    PreSource {
        binding_watermark: Option<Box<str>>,
        expected_session_id: Option<Box<str>>,
        expected_transcript: Option<Box<str>>,
        kind: PreSourceKind,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queued_generation: Option<u64>,
    sources: Box<[Message]>,
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Message {
    message_id: u64,
    queued_generation: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum Shape {
    Typed(Typed),
    Opaque(Value),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key(Arc<Shape>);

pub enum Expected<'a> {
    Existing {
        session_id: &'a str,
        transcript: &'a str,
        file: [u64; 2],
        offset: u64,
    },
    PreSource {
        session_id: Option<&'a str>,
        transcript: Option<&'a str>,
        binding_watermark: Option<&'a str>,
    },
}

impl From<Value> for Key {
    fn from(value: Value) -> Self {
        let typed = Typed::deserialize(&value).ok().filter(|typed| {
            serde_json::to_string(typed)
                .is_ok_and(|encoded| serde_json::to_string(&value).is_ok_and(|raw| raw == encoded))
        });
        Self(Arc::new(typed.map_or(Shape::Opaque(value), Shape::Typed)))
    }
}

impl From<&Value> for Key {
    fn from(value: &Value) -> Self {
        value.clone().into()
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

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &*self.0 {
            Shape::Typed(typed) => typed.hash(state),
            Shape::Opaque(_) => self.nonce().hash(state),
        }
    }
}

impl Serialize for Key {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_ref().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(Self::from)
    }
}

impl Key {
    pub fn to_value(&self) -> Value {
        match &*self.0 {
            Shape::Typed(typed) => serde_json::json!(typed),
            Shape::Opaque(value) => value.clone(),
        }
    }

    pub fn identity(&self) -> Value {
        self.to_value()["identity"].take()
    }

    pub fn target(&self) -> Value {
        self.to_value()["attempt"]["target"].take()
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
            _ => self.target() == other.target(),
        }
    }

    pub fn targets(&self, target: &Value) -> bool {
        match &*self.0 {
            Shape::Typed(typed) => {
                let known = &typed.attempt.target;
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
            Shape::Opaque(value) => expected(&value["attempt"]["source"]),
        }
    }

    pub fn session(&self) -> Option<&str> {
        self.source_text("session_id")
            .or_else(|| self.source_text("expected_session_id"))
    }

    pub fn expected_transcript(&self) -> Option<&str> {
        self.source_text("expected_transcript")
    }

    fn source_text(&self, name: &str) -> Option<&str> {
        match (&*self.0, self.expected()) {
            (Shape::Opaque(value), _) => value["attempt"]["source"][name].as_str(),
            (_, Some(Expected::Existing { session_id, .. })) if name == "session_id" => {
                Some(session_id)
            }
            (_, Some(Expected::PreSource { session_id, .. })) if name == "expected_session_id" => {
                session_id
            }
            (_, Some(Expected::PreSource { transcript, .. })) if name == "expected_transcript" => {
                transcript
            }
            _ => None,
        }
    }

    fn text(&self, known: impl FnOnce(&Typed) -> &str, pointer: &str) -> Option<&str> {
        match &*self.0 {
            Shape::Typed(typed) => Some(known(typed)),
            Shape::Opaque(value) => value.pointer(pointer)?.as_str(),
        }
    }
}

fn expected(source: &Value) -> Option<Expected<'_>> {
    let optional = |name: &str| match &source[name] {
        Value::Null => Some(None),
        value => value.as_str().map(Some),
    };
    match source["kind"].as_str()? {
        "existing" => Some(Expected::Existing {
            session_id: source["session_id"].as_str()?,
            transcript: source["transcript"].as_str()?,
            file: Deserialize::deserialize(&source["file"]).ok()?,
            offset: source["offset"].as_u64()?,
        }),
        "pre_source" => Some(Expected::PreSource {
            session_id: optional("expected_session_id")?,
            transcript: optional("expected_transcript")?,
            binding_watermark: optional("binding_watermark")?,
        }),
        _ => None,
    }
}
