use super::*;
use crate::services::tui_o::store::ledger::settlement::ReplayScope;
use std::time::{Duration, SystemTime};

const SPOOL_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

impl super::super::rotation::SourceLink {
    pub(in crate::services::tui_o) fn spool_gc_start(&self) -> Option<(u64, u64)> {
        let super::super::rotation::Boundary::Owed { from } = self.boundary else {
            return None;
        };
        self.hot_candidate
            .as_ref()
            .is_none_or(|hot| self.parent.as_ref() == Some(&hot.parent))
            .then_some((self.seq, from))
    }

    pub(in crate::services::tui_o) fn spool_parents(&self) -> impl Iterator<Item = &SourceId> {
        self.parent
            .iter()
            .chain(self.hot_candidate.iter().map(|hot| &hot.parent))
    }
}

impl ChannelStore {
    pub(in crate::services::tui_o) fn outlived_retention(at: SystemTime, now: SystemTime) -> bool {
        now.duration_since(at)
            .is_ok_and(|age| age >= SPOOL_RETENTION)
    }

    pub(in crate::services::tui_o) fn retained_spools(
        &self,
    ) -> impl Iterator<Item = (&Cursor, usize, Option<SystemTime>)> {
        self.sources
            .values()
            .filter(|spool| !spool.segments.is_empty())
            .map(|spool| {
                let expiry = spool
                    .spool_tip
                    .as_ref()
                    .and_then(|tip| tip.manifest.modified.checked_add(SPOOL_RETENTION));
                (&spool.cursor, spool.segments.len(), expiry)
            })
    }

    pub(in crate::services::tui_o) fn spool_collection_guard(
        &self,
        source: &SourceId,
    ) -> Result<Option<impl Drop + use<>>, StoreError> {
        let Some(guard) = super::super::source_refresh::snapshot(&self.dir)? else {
            return Ok(None);
        };
        let rotation = self.rotation_unlocked()?;
        let pinned = rotation.links.values().any(|link| {
            link.spool_parents().any(|parent| parent == source)
                || (&link.source == source && link.spool_gc_start().is_none())
        });
        Ok((!pinned).then_some(guard))
    }

    pub(in crate::services::tui_o) fn full_spool_proof(
        &self,
        source: &SourceId,
        scope: ReplayScope,
    ) -> bool {
        self.sources.get(&source_key(source)).is_some_and(|spool| {
            spool.replay_proof(&self.ledger).is_some_and(|proof| {
                proof.captured_through == spool.cursor.captured_through
                    && spool.usable(proof, scope).unwrap_or(false)
            })
        })
    }

    pub(in crate::services::tui_o) fn pending_spool_notice(&self, source: &SourceId) -> bool {
        let notices = self.ledger.input_notices();
        notices.evidence.iter().any(|(id, e)| {
            &id.0 == source
                && !notices.unresolved.contains_key(id)
                && !notices.terminal(&self.ledger, id, e)
        })
    }

    pub(in crate::services::tui_o) fn certify_spool_collection(
        &mut self,
        source: &SourceId,
        scope: ReplayScope,
        now: SystemTime,
    ) -> Result<bool, StoreError> {
        self.mutate(|store| {
            let ledger = &store.ledger;
            if ledger.unresolved().is_some()
                || ledger.violation().is_some()
                || !store.gc_allowed(source)?
            {
                return Ok(false);
            }
            let notices = ledger.input_notices();
            let key = source_key(source);
            let Some(spool) = store.sources.get_mut(&key) else {
                return Ok(false);
            };
            let Some(last) = spool.segments.last() else {
                return Ok(false);
            };
            let stamp = last.manifest()?;
            if stamp.end != spool.cursor.captured_through
                || spool
                    .spool_tip
                    .as_ref()
                    .is_none_or(|tip| tip.manifest != stamp)
            {
                return Ok(false);
            }
            let expired = Self::outlived_retention(stamp.modified, now);
            if !expired && !spool.cursor.retired {
                return Ok(false);
            }
            if let Some(proof) = spool.replay_proof(ledger) {
                if !expired
                    && proof.open_holes.iter().any(|hole| {
                        let id = (
                            source.clone(),
                            hole.source_range.start,
                            hole.source_range.end,
                        );
                        !notices
                            .evidence
                            .get(&id)
                            .is_some_and(|e| notices.terminal(ledger, &id, e))
                    })
                {
                    return Ok(false);
                }
                if proof.captured_through == spool.cursor.captured_through
                    && proof.open_holes.is_empty()
                    && proof.scope() == scope
                    && spool.usable(proof, scope)?
                {
                    return Ok(true);
                }
            }
            let Some(proof) = spool.certify(scope, &[], true, None)? else {
                return Ok(false);
            };
            write_cursor(
                &store.dir,
                &key,
                &spool.cursor,
                Some(&proof),
                spool.spool_tip.as_ref(),
            )?;
            spool.settled_replay = Some(proof);
            Ok(true)
        })
    }
}
