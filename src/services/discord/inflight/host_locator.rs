//! Optional inflight host locator. An unknown or truncated locator keeps the row and
//! becomes `Unknown` with its original JSON, so a re-save never downgrades it to tmux.
#![cfg_attr(not(test), allow(dead_code))]

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::InflightTurnState;
use crate::services::session_host::{HostKind, HostedRuntimeLocator};
use crate::services::tui_o::cutover::{BodyClaim, claude_thread};

#[derive(Debug, Clone, PartialEq)]
pub enum PersistedHostLocator {
    Known(HostedRuntimeLocator),
    /// Unknown host, missing/mistyped/blank field or an unrecognized key; the
    /// value is kept verbatim and must never admit a tmux-only path.
    Unknown(serde_json::Value),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocatorWire {
    host_kind: String,
    host_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_node: Option<String>,
}

fn non_blank(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(|text| !text.trim().is_empty())
}

impl PersistedHostLocator {
    fn from_raw(raw: serde_json::Value) -> Self {
        // serde reads a positional array into a struct; only an object can be a locator.
        if !raw.is_object() {
            return Self::Unknown(raw);
        }
        let known = serde_json::from_value::<LocatorWire>(raw.clone())
            .ok()
            .and_then(|wire| {
                let host_kind = HostKind::from_persisted(&wire.host_kind)?;
                let complete = !wire.host_session_id.trim().is_empty()
                    && non_blank(&wire.pane)
                    && non_blank(&wire.execution_node)
                    && (host_kind != HostKind::Herdr || wire.pane.is_some());
                complete.then_some(HostedRuntimeLocator {
                    execution_node: wire.execution_node,
                    host_kind,
                    host_session_id: wire.host_session_id,
                    pane: wire.pane,
                })
            });
        known.map_or(Self::Unknown(raw), Self::Known)
    }
}

impl Serialize for PersistedHostLocator {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Known(locator) => LocatorWire {
                host_kind: locator.host_kind.as_str().to_string(),
                host_session_id: locator.host_session_id.clone(),
                pane: locator.pane.clone(),
                execution_node: locator.execution_node.clone(),
            }
            .serialize(serializer),
            Self::Unknown(raw) => raw.serialize(serializer),
        }
    }
}

/// Field hook: a present key (even `null`) is a locator, so only an absent key is `None`.
pub(in crate::services::discord) fn deserialize_present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PersistedHostLocator>, D::Error> {
    PersistedHostLocator::deserialize(deserializer).map(Some)
}

impl<'de> Deserialize<'de> for PersistedHostLocator {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde_json::Value::deserialize(deserializer).map(Self::from_raw)
    }
}

impl InflightTurnState {
    #[track_caller]
    pub(in crate::services::discord) fn tui_body_claim(
        &self,
        destination: u64,
    ) -> BodyClaim<'static> {
        if self.channel_id != destination {
            return BodyClaim::new(destination, None);
        }
        let session = self.tmux_session_name.as_deref();
        let kind = if self.runtime_kind_unknown_on_disk {
            None
        } else {
            self.runtime_kind.or_else(|| {
                claude_thread::restored_kind(destination, session, self.session_id.as_deref())
            })
        };
        BodyClaim::new(destination, kind)
            .for_turn(self.turn_nonce.as_deref())
            .for_source(self.output_path.as_deref())
            .for_tmux_session(session)
    }
}
