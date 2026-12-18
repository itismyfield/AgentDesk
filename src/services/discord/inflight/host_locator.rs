//! Optional inflight host locator. An unknown or truncated locator keeps the row and
//! becomes `Unknown` with its original JSON, so a re-save never downgrades it to tmux.
#![cfg_attr(not(test), allow(dead_code))]

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::InflightTurnState;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostKind, HostedRuntimeLocator};
use crate::services::tui_o::cutover::{self, BodyClaim, IdentityError, claude_thread};

use super::super::routine_presentation::{ProcessThread, process_thread_policy_kind};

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
    pub fn has_confirmed_tui_runtime(&self) -> bool {
        !self.runtime_kind_unknown_on_disk
            && matches!(
                self.runtime_kind,
                Some(RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui)
            )
    }

    pub fn pin_process_thread(&mut self, parent: u64) -> Result<(), IdentityError> {
        let turn_nonce = self
            .turn_nonce
            .clone()
            .ok_or(IdentityError::ChildDeliveryHeld)?;
        self.runtime_kind = Some(RuntimeHandoffKind::ProcessBackend);
        self.routine_presentation.process_thread = Some(ProcessThread {
            parent_channel_id: parent,
            channel_id: self.channel_id,
            provider: self.provider.clone(),
            turn_nonce,
        });
        Ok(())
    }

    fn process_thread_scope(
        &self,
        destination: u64,
    ) -> Option<Result<(u64, RuntimeHandoffKind), IdentityError>> {
        let thread = self.routine_presentation.process_thread.as_ref()?;
        let scope = process_thread_policy_kind(&thread.provider).filter(|_| {
            !self.runtime_kind_unknown_on_disk
                && self.runtime_kind == Some(RuntimeHandoffKind::ProcessBackend)
                && self.channel_id == destination
                && thread.channel_id == destination
                && thread.provider == self.provider
                && !thread.turn_nonce.is_empty()
                && self.turn_nonce.as_deref() == Some(thread.turn_nonce.as_str())
                && !self.silent_turn
                && self.host_locator.is_none()
                && self.tmux_session_name.is_none()
                && self.input_fifo_path.is_none()
                && self.output_path.is_none()
        });
        Some(
            scope
                .map(|kind| (thread.parent_channel_id, kind))
                .ok_or(IdentityError::ChildDeliveryHeld),
        )
    }

    pub(in crate::services::discord) async fn restore_process_thread_scope(
        &self,
        destination: u64,
    ) -> Result<(), IdentityError> {
        if let Some(scope) = self.process_thread_scope(destination) {
            let (parent, kind) = scope?;
            cutover::resolve_process_thread(destination, parent, kind).await?;
        }
        Ok(())
    }

    pub fn is_confirmed_claude_or_codex_tui(&self, destination: u64) -> bool {
        use {ProviderKind as P, RuntimeHandoffKind as K};
        if self.process_thread_scope(destination).is_some() {
            return false;
        }
        matches!(
            (
                self.provider_kind(),
                self.body_runtime_kind_for(destination)
            ),
            (Some(P::Claude), Some(K::ClaudeTui)) | (Some(P::Codex), Some(K::CodexTui))
        )
    }

    pub(in crate::services::discord) fn has_pane_body_runtime(&self, destination: u64) -> bool {
        matches!(
            self.body_runtime_kind_for(destination),
            Some(RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui)
        )
    }

    fn body_runtime_kind_for(&self, destination: u64) -> Option<RuntimeHandoffKind> {
        if self.channel_id != destination || self.runtime_kind_unknown_on_disk {
            return None;
        }
        self.runtime_kind.or_else(|| {
            claude_thread::restored_kind(
                destination,
                self.tmux_session_name.as_deref(),
                self.session_id.as_deref(),
            )
        })
    }

    #[track_caller]
    pub(in crate::services::discord) fn tui_body_claim(
        &self,
        destination: u64,
    ) -> BodyClaim<'static> {
        if let Some(scope) = self.process_thread_scope(destination) {
            return BodyClaim::process_thread(destination, scope);
        }
        if self.channel_id != destination {
            return BodyClaim::new(destination, None);
        }
        let session = self.tmux_session_name.as_deref();
        BodyClaim::new(destination, self.body_runtime_kind_for(destination))
            .for_turn(self.turn_nonce.as_deref())
            .for_tmux_session(session)
    }

    /// The runtime kind recorded or restored for the row's own channel; `None` when unknown.
    pub(in crate::services::discord) fn own_channel_kind(
        &self,
        destination: u64,
    ) -> Option<RuntimeHandoffKind> {
        if self.process_thread_scope(destination).is_some() {
            return None;
        }
        self.body_runtime_kind_for(destination)
    }

    pub(in crate::services::discord) fn body_runtime_kind(&self) -> Option<RuntimeHandoffKind> {
        self.body_runtime_kind_for(self.channel_id)
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse_inflight_state_content;
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::provider::ProviderKind;

    const CHANNEL: u64 = 5340;

    fn row(runtime_kind: Option<RuntimeHandoffKind>) -> InflightTurnState {
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            CHANNEL,
            Some("adk-codex".to_string()),
            222,
            333,
            444,
            "hello".to_string(),
            None,
            Some("AgentDesk-codex-adk-codex".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            None,
            0,
        );
        state.runtime_kind = runtime_kind;
        state
    }

    #[test]
    fn obsolete_routine_thread_pin_does_not_change_its_rows_runtime_or_survive_a_save() {
        let kind = RuntimeHandoffKind::from_label("process_backend").unwrap();
        let mut source = row(Some(kind));
        source.tmux_session_name = None;
        source.output_path = None;
        let mut wire = serde_json::to_value(&source).unwrap();
        wire["routine_presentation"] = serde_json::json!({"isolation": "per_run", "routine": true});
        let plain = parse_inflight_state_content(&wire.to_string()).unwrap();
        wire["routine_presentation"]["process_thread"] = serde_json::json!({
            "parent_channel_id": CHANNEL - 1,
            "channel_id": CHANNEL,
            "provider": source.provider,
            "turn_nonce": source.turn_nonce.as_deref().unwrap()
        });
        let restored = parse_inflight_state_content(&wire.to_string()).unwrap();
        assert_eq!(plain.own_channel_kind(CHANNEL), Some(kind));
        assert_eq!(restored.own_channel_kind(CHANNEL), plain.own_channel_kind(CHANNEL));
        assert_eq!(restored.tui_body_claim(CHANNEL).runtime_kind(), Some(kind));
        assert_eq!(restored.own_channel_kind(CHANNEL - 1), None);
        assert_eq!(restored.tui_body_claim(CHANNEL - 1).runtime_kind(), None);
        assert!(restored.routine_presentation.out_of_conversation());
        assert_eq!(serde_json::to_value(restored).unwrap(), serde_json::to_value(plain).unwrap());
    }

    #[test]
    fn rows_without_a_locator_keep_their_exact_bytes_for_every_runtime_kind() {
        let without_runtime = serde_json::to_string_pretty(&row(None)).unwrap();
        let process_backend = without_runtime.replacen(
            r#""runtime_kind": null"#,
            r#""runtime_kind": "process_backend""#,
            1,
        );
        for (literal, written) in [
            (RuntimeHandoffKind::LegacyTmuxWrapper, "legacy_tmux_wrapper"),
            (RuntimeHandoffKind::ClaudeTui, "claude_tui"),
            (RuntimeHandoffKind::CodexTui, "codex_tui"),
        ]
        .map(|(kind, literal)| {
            (
                Some(literal),
                serde_json::to_string_pretty(&row(Some(kind))).unwrap(),
            )
        })
        .into_iter()
        .chain([
            (Some("process_backend"), process_backend),
            (None, without_runtime),
        ]) {
            if let Some(literal) = literal {
                assert!(written.contains(&format!("\"runtime_kind\": \"{literal}\"")));
            }
            assert!(
                !written.contains("host_locator"),
                "{literal:?}: a row without a locator must not gain the key"
            );
            let restored = parse_inflight_state_content(&written).unwrap();
            assert_eq!(restored.host_locator, None, "{literal:?}");
            assert_eq!(
                serde_json::to_string_pretty(&restored).unwrap(),
                written,
                "{literal:?}: an old row must re-serialize byte-identically"
            );
        }
    }
}
