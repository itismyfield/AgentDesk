//! Provider effects and native receipt selection for the durable queued-head owner.
use std::path::Path;

use super::queued_reconcile::{self, Bound, Proof, Recorded};
use super::*;
use crate::services::turn_orchestrator::PendingQueueItem;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueuedProvider {
    Claude,
    #[cfg(test)]
    Codex,
}

impl QueuedProvider {
    pub(super) fn select(provider: &ProviderKind, channel: u64) -> Option<Self> {
        #[cfg(not(test))]
        let _ = channel;
        match provider {
            ProviderKind::Claude => Some(Self::Claude),
            #[cfg(test)]
            ProviderKind::Codex if codex_enabled(channel) => Some(Self::Codex),
            _ => None,
        }
    }

    pub(super) fn runtime(self) -> RuntimeHandoffKind {
        match self {
            Self::Claude => RuntimeHandoffKind::ClaudeTui,
            #[cfg(test)]
            Self::Codex => RuntimeHandoffKind::CodexTui,
        }
    }

    pub(super) fn session(self, path: &Path, bound: Option<&str>) -> Option<String> {
        match self {
            Self::Claude => queued_reconcile::transcript_session(path, bound),
            #[cfg(test)]
            Self::Codex => {
                let meta =
                    crate::services::codex_tui::rollout_index::read_rollout_session_meta(path)?;
                let id = meta.id.filter(|id| !id.trim().is_empty())?;
                bound.is_none_or(|bound| bound == id).then_some(id)
            }
        }
    }

    pub(super) fn run(
        self,
        pane: (
            &Result<busy_inject::BusyTarget, String>,
            Option<&HerdrTarget>,
        ),
        target: (&str, &Path, Option<&str>),
        turn_id: Option<String>,
        message: MessageId,
        input: &Input,
    ) -> InjectAttempt {
        #[cfg(not(test))]
        let _ = message;
        let (session, transcript, _) = target;
        match self {
            Self::Claude => run_claude(
                (pane.0.as_ref().ok(), pane.1),
                (session, transcript),
                turn_id,
                input,
                &busy_inject::TIMING,
            ),
            #[cfg(test)]
            Self::Codex if pane.1.is_some() => InjectAttempt::NotSent("provider_unsupported"),
            #[cfg(test)]
            Self::Codex => {
                let Ok(checked) = pane.0 else {
                    return InjectAttempt::NotSent("unverified_session_owner");
                };
                match target.2 {
                    Some(turn) => run_codex(
                        checked,
                        (session, transcript, turn),
                        turn_id,
                        Some(message),
                        input,
                    ),
                    None => InjectAttempt::NotSent("turn_unknown"),
                }
            }
        }
    }

    pub(super) fn proof(
        self,
        original: &PendingQueueItem,
        recorded: Option<Recorded>,
        bound: &Bound,
    ) -> Option<Proof> {
        match self {
            Self::Claude => queued_reconcile::claude_proof(original, recorded, bound),
            #[cfg(test)]
            Self::Codex => {
                let recorded = recorded.filter(|attempt| attempt.matches(bound))?;
                codex_inject::submitted(&bound.path, recorded.offset, &recorded.nonce)?;
                Some(Proof {
                    nonce: recorded.nonce,
                    session: bound.session_id.clone(),
                    offset: recorded.offset,
                })
            }
        }
    }
}

#[cfg(test)]
pub(super) struct ReceiptAdapter<K> {
    provider: QueuedProvider,
    history: crate::services::tui_input::human_frame::history::v2::Registry,
    namespace: String,
    key: K,
    encoded: serde_json::Value,
}
#[cfg(test)]
impl QueuedProvider {
    pub(super) fn receipt_adapter<K: serde::Serialize + Clone>(
        self,
        history: &crate::services::tui_input::human_frame::history::v2::Registry,
        namespace: &str,
        key: &K,
    ) -> Result<ReceiptAdapter<K>, String> {
        let encoded = serde_json::to_value(key).map_err(|e| e.to_string())?;
        // Legacy Claude reconcile does not yet carry the full receipt identity.
        if self != Self::Codex || encoded["attempt"]["provider"] != "codex" {
            return Err("exact provider receipt unavailable".into());
        }
        history
            .source(namespace, &encoded)?
            .validate(&(&encoded).into())?;
        Ok(ReceiptAdapter {
            provider: self,
            history: history.clone(),
            namespace: namespace.into(),
            key: key.clone(),
            encoded,
        })
    }
}
#[cfg(test)]
impl<K: Clone> ReceiptAdapter<K> {
    pub(super) fn run(
        &self,
        pane: (
            &Result<busy_inject::BusyTarget, String>,
            Option<&HerdrTarget>,
        ),
        target: (&str, &Path, Option<&str>),
        turn: Option<String>,
        message: MessageId,
        input: &Input,
    ) -> Result<(InjectAttempt, K), String> {
        crate::services::tui_input::human_frame::history::v2::with_attempt(
            &self.history,
            &self.namespace,
            &self.encoded,
            || {
                (
                    self.provider.run(pane, target, turn, message, input),
                    self.key.clone(),
                )
            },
        )
    }
    pub(super) fn proof(&self, bound: &Bound) -> Option<Proof> {
        let source = self.history.source(&self.namespace, &self.encoded).ok()?;
        let recorded = Recorded {
            nonce: self.encoded["attempt"]["nonce"].as_str()?.into(),
            transcript: source.transcript.display().to_string(),
            session_id: source.session_id,
            file: (source.file[0], source.file[1]),
            offset: source.offset,
        };
        if !recorded.matches(bound) || source.target["owner"] != bound.session {
            return None;
        }
        crate::services::tui_input::human_frame::history::v2::with_attempt(
            &self.history,
            &self.namespace,
            &self.encoded,
            || super::codex_inject::submitted(&bound.path, recorded.offset, &recorded.nonce),
        )
        .ok()??;
        Some(Proof {
            nonce: recorded.nonce,
            session: bound.session_id.clone(),
            offset: recorded.offset,
        })
    }
}

#[cfg(all(test, unix))]
#[path = "queued_provider/history_pg_tests.rs"]
mod history_pg_tests;
