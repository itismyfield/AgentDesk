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
    PendingStart(Option<(PathBuf, u64)>),
}

impl Custody {
    pub fn active(&self) -> bool {
        matches!(self, Self::PendingStart(_))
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
