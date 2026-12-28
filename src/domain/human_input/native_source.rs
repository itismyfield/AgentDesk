use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

use crate::domain::host_observation::hosts_sessions;

mod extra;
mod key;
pub use extra::Extra;
pub use key::{Expected, Key};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptRange {
    pub start: u64,
    pub end: u64,
    pub run: u64,
    pub discord: Option<(u64, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged, from = "Value")]
pub enum SourceTarget {
    Known {
        execution_nonce: Value,
        host: Value,
        owner: Value,
        root: Value,
    },
    Other(Value),
}

impl From<Value> for SourceTarget {
    fn from(mut value: Value) -> Self {
        if value.as_object().is_some_and(|fields| fields.len() == 4)
            && ["execution_nonce", "host", "owner", "root"]
                .iter()
                .all(|name| value[*name].is_string())
        {
            Self::Known {
                execution_nonce: value["execution_nonce"].take(),
                host: value["host"].take(),
                owner: value["owner"].take(),
                root: value["root"].take(),
            }
        } else {
            Self::Other(value)
        }
    }
}

impl SourceTarget {
    pub fn value(&self) -> Value {
        serde_json::json!(self)
    }
}

impl std::ops::Index<&str> for SourceTarget {
    type Output = Value;

    fn index(&self, key: &str) -> &Value {
        match (self, key) {
            (
                Self::Known {
                    execution_nonce, ..
                },
                "execution_nonce",
            ) => execution_nonce,
            (Self::Known { host, .. }, "host") => host,
            (Self::Known { owner, .. }, "owner") => owner,
            (Self::Known { root, .. }, "root") => root,
            (Self::Other(value), _) => &value[key],
            _ => &Value::Null,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl std::ops::IndexMut<&str> for SourceTarget {
    fn index_mut(&mut self, key: &str) -> &mut Value {
        if !matches!(key, "execution_nonce" | "host" | "owner" | "root") {
            *self = Self::Other(self.value());
        }
        match (self, key) {
            (
                Self::Known {
                    execution_nonce, ..
                },
                "execution_nonce",
            ) => execution_nonce,
            (Self::Known { host, .. }, "host") => host,
            (Self::Known { owner, .. }, "owner") => owner,
            (Self::Known { root, .. }, "root") => root,
            (Self::Other(value), _) => &mut value[key],
            _ => unreachable!(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceOrigin {
    pub target: SourceTarget,
    pub provider: String,
    pub session_id: String,
    pub transcript: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SourceFields")]
pub struct Source {
    #[serde(flatten, serialize_with = "write_origin")]
    pub origin: Arc<SourceOrigin>,
    pub file: [u64; 2],
    pub offset: u64,
    pub binding_watermark: Option<String>,
}

fn write_origin<S: serde::Serializer>(origin: &SourceOrigin, out: S) -> Result<S::Ok, S::Error> {
    origin.serialize(out)
}

#[derive(Deserialize)]
struct SourceFields {
    target: Value,
    provider: String,
    session_id: String,
    transcript: PathBuf,
    file: [u64; 2],
    offset: u64,
    binding_watermark: Option<String>,
}

impl From<SourceFields> for Source {
    fn from(fields: SourceFields) -> Self {
        Self {
            origin: Self::origin(
                fields.target,
                fields.provider,
                fields.session_id,
                fields.transcript,
            ),
            file: fields.file,
            offset: fields.offset,
            binding_watermark: fields.binding_watermark,
        }
    }
}

impl std::ops::Deref for Source {
    type Target = SourceOrigin;

    fn deref(&self) -> &Self::Target {
        &self.origin
    }
}

impl std::ops::DerefMut for Source {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.origin)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub user_message_id: u64,
    pub turn_nonce: String,
    pub generation: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket<K = Key> {
    pub key: K,
    pub channel_id: u64,
    pub source: Option<Source>,
    pub owning_episode: Option<Episode>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Execution<'a> {
    Hosted(&'a str),
    Tmux { owner: &'a str, nonce: &'a str },
}

impl<'a> Execution<'a> {
    pub fn target(host: &str, owner: Option<&'a str>, nonce: &'a str) -> Option<Self> {
        if nonce.trim().is_empty() {
            return None;
        }
        match host {
            "tmux" => Some(Self::Tmux {
                owner: owner.filter(|name| !name.trim().is_empty())?,
                nonce,
            }),
            _ => hosts_sessions(host).then_some(Self::Hosted(nonce)),
        }
    }

    pub fn projection(
        hosted: Option<&'a str>,
        tmux: Option<&'a str>,
        owner: Option<&'a str>,
        has_hosted_record: bool,
    ) -> Option<Self> {
        match (hosted, tmux) {
            (Some(nonce), None) => (!nonce.trim().is_empty()).then_some(Self::Hosted(nonce)),
            (None, Some(nonce)) if !has_hosted_record => Self::target("tmux", owner, nonce),
            _ => None,
        }
    }

    pub fn matches_row(self, row: &Value, source: Option<&Source>) -> bool {
        let hosted = &row["hosted_execution_nonce"];
        let tmux = &row["tmux_execution_nonce"];
        (hosted.is_null() || hosted.is_string())
            && (tmux.is_null() || tmux.is_string())
            && Execution::projection(
                hosted.as_str(),
                tmux.as_str(),
                row["tmux_session_name"].as_str(),
                !row["hosted_record_id"].is_null() || !row["host_locator"].is_null(),
            ) == Some(self)
            && match (self, source) {
                (Self::Tmux { .. }, Some(source)) => {
                    row["session_id"] == source.session_id
                        && row["output_path"].as_str() == source.transcript.to_str()
                }
                _ => true,
            }
    }
}

impl Ticket {
    pub fn matches_owner(&self, root: &str, current: impl FnOnce() -> bool) -> bool {
        self.owning_episode.is_none()
            || self.key.host() != Some("tmux")
            || self.key.root() == Some(root) && current()
    }
}

impl Key {
    pub fn execution(&self) -> Option<Execution<'_>> {
        Execution::target(self.host()?, self.owner(), self.execution_nonce()?)
    }
}

impl Source {
    pub fn origin(
        target: Value,
        provider: String,
        session_id: String,
        transcript: PathBuf,
    ) -> Arc<SourceOrigin> {
        Arc::new(SourceOrigin {
            target: target.into(),
            provider,
            session_id,
            transcript,
        })
    }

    pub fn execution(&self) -> Option<Execution<'_>> {
        Execution::target(
            self.target["host"].as_str()?,
            self.target["owner"].as_str(),
            self.target["execution_nonce"].as_str()?,
        )
    }
}
