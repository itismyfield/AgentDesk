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
    pub(super) fn select(provider: &ProviderKind, _channel: u64) -> Option<Self> {
        match provider {
            ProviderKind::Claude => Some(Self::Claude),
            #[cfg(test)]
            ProviderKind::Codex if codex_enabled(_channel) => Some(Self::Codex),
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
        pane: &HerdrTarget,
        target: (&str, &Path, Option<&str>),
        turn_id: Option<String>,
        _message: MessageId,
        input: &Input,
    ) -> InjectAttempt {
        let (session, transcript, _) = target;
        match self {
            Self::Claude => herdr::run(pane, session, transcript, turn_id, input),
            #[cfg(test)]
            Self::Codex => match target.2 {
                Some(turn) => run_codex(
                    pane,
                    (session, transcript, turn),
                    turn_id,
                    Some(_message),
                    input,
                ),
                None => InjectAttempt::NotSent("turn_unknown"),
            },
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
