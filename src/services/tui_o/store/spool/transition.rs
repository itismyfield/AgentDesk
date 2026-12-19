//! The store side of an operator's transition cleanup: one cursor write that retires a source with
//! its audit, and the reads its judgment takes without turning a failed read into a default.

use std::collections::BTreeMap;

use super::{
    ChannelStore, Cursor, StoreError, TransitionCleanup, rejected, source_key, write_cursor,
};
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::cleanup_witness::CleanupWitness;
use crate::services::tui_o::store::rotation::Rotation;

/// Each read as it came back; an error stays an error.
pub(crate) struct TransitionFacts {
    pub rotation: Result<Rotation, String>,
    pub checkpoint: Result<Option<u64>, String>,
    /// By spool key.
    pub witnesses: BTreeMap<String, Result<Option<CleanupWitness>, String>>,
}

impl ChannelStore {
    pub(crate) fn transition_cursors(&self) -> BTreeMap<String, Cursor> {
        self.sources
            .iter()
            .map(|(key, s)| (key.clone(), s.cursor.clone()))
            .collect()
    }

    /// Retires `expected` with `audit` in a single cursor write, only while the cursor is still
    /// exactly `expected` and the audit verified its offset and hash.
    pub(crate) fn retire_transition(
        &mut self,
        expected: &Cursor,
        audit: TransitionCleanup,
        provider: ShadowProvider,
    ) -> Result<(), StoreError> {
        self.mutate(|store| {
            let retention_valid = match provider {
                ShadowProvider::Claude => audit.retention.is_none(),
                ShadowProvider::Codex => audit
                    .retention
                    .as_ref()
                    .is_some_and(|evidence| evidence.valid(expected, &audit, store.init.channel)),
                ShadowProvider::Antigravity => false,
            };
            if !retention_valid {
                return Err(rejected(
                    "transition retention evidence is absent or invalid",
                ));
            }
            let key = source_key(&expected.source);
            let spool =
                (store.sources.get_mut(&key)).ok_or_else(|| rejected("source not attached"))?;
            let verified = &audit.verified;
            if spool.cursor != *expected
                || expected.retired
                || verified.offset != expected.captured_through
                || verified.prefix_hash != expected.prefix_hash
            {
                return Err(rejected("transition cleanup cursor changed"));
            }
            let cursor = Cursor {
                retired: true,
                transition_cleanup: Some(audit),
                ..expected.clone()
            };
            write_cursor(
                &store.dir,
                &key,
                &cursor,
                spool.settled_replay.as_ref(),
                spool.spool_tip.as_ref(),
            )?;
            spool.cursor = cursor;
            store.spool_generation += 1;
            Ok(())
        })
    }

    /// Reads nothing once an I/O error latched the store, as its writes are refused then too.
    pub(crate) fn read_transition_facts(&self, rotation: &Rotation) -> TransitionFacts {
        let latched = match self.io_failure() {
            Some(kind) => Err(format!(
                "the store refuses writes after an I/O error: {kind:?}"
            )),
            None => Ok(()),
        };
        let read = |error: StoreError| format!("{error:?}");
        let witnesses = rotation
            .successors
            .keys()
            .filter_map(|key| {
                let cursor = &self.sources.get(key)?.cursor;
                let witness = latched
                    .clone()
                    .and_then(|()| self.recorded_witness(key, &cursor.source).map_err(read));
                Some((key.clone(), witness))
            })
            .collect();
        let (rotation, checkpoint) =
            match latched.and_then(|()| self.binding_snapshot().map_err(read)) {
                Ok((rotation, checkpoint, _)) => (Ok(rotation), Ok(checkpoint)),
                Err(error) => (Err(error.clone()), Err(error)),
            };
        TransitionFacts {
            rotation,
            checkpoint,
            witnesses,
        }
    }
}
