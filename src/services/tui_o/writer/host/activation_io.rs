use std::path::PathBuf;

use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::writer::activation::ActivationFacts;

/// The facts and queued Legacy bodies read while intake writes are fenced.
pub struct FencedFacts {
    pub hold: crate::db::o_channel_activation::IntakeFence,
    pub facts: ActivationFacts,
    pub queued_bodies: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Custody {
    Free,
    Row,
    PendingStart(Option<(PathBuf, u64)>),
    Active,
    RetainedTerminal,
}

impl Custody {
    /// A pending start or a terminal delivery; strict callers read both as the former `Active`.
    pub fn active(&self) -> bool {
        matches!(self, Self::PendingStart(_)) || self.blocks_takeover()
    }

    pub fn blocks_takeover(&self) -> bool {
        matches!(self, Self::Active | Self::RetainedTerminal)
    }

    pub(in crate::services::tui_o::writer) fn owns_pending(&self, sources: &[InitSource]) -> bool {
        let Self::PendingStart(Some((path, start))) = self else {
            return false;
        };
        sources
            .iter()
            .any(|source| *start >= source.delivery_start && *path == source.source_id.path)
    }
}
