use super::*;
use crate::services::tui_o::store::ledger::settlement::ReplayScope;

impl<B: BindingEvents> Sources<B> {
    pub(in crate::services::tui_o::writer) fn take_spool_retention_due(
        &mut self,
        now: SystemTime,
    ) -> bool {
        self.spool_expiry.take_if(|at| now >= *at).is_some()
    }

    pub(in crate::services::tui_o::writer) fn retry_spool_retention(&mut self, at: SystemTime) {
        self.spool_expiry = Some(self.spool_expiry.map_or(at, |previous| previous.min(at)));
    }

    pub(in crate::services::tui_o::writer) fn retention_caught_up(&self) -> bool {
        !self.log_alarmed
            && self
                .checkpoint
                .is_some_and(|seq| seq >= self.view_tail && seq >= *self.notice.borrow())
    }

    fn spool_pins(&self) -> HashSet<&SourceId> {
        let links = self.rotation.links.values();
        links
            .flat_map(SourceLink::spool_parents)
            .chain(&self.refined)
            .collect()
    }

    fn drained_history(&self, cursor: &Cursor, reader: Option<&Reader>) -> bool {
        self.current.historical(&cursor.source)
            && reader.is_none_or(|r| {
                r.pending.is_none()
                    && r.drain_to.is_none()
                    && r.capture
                        .as_ref()
                        .is_none_or(|c| c.read_through() == c.captured_through())
            })
            && self
                .rotation
                .successors
                .get(&source_key(&cursor.source))
                .and_then(|s| s.drain_to)
                .is_none_or(|end| end <= cursor.captured_through)
    }

    pub(in crate::services::tui_o::writer) fn undecided(
        &self,
        store: &ChannelStore,
        now: SystemTime,
    ) -> HashSet<SourceId> {
        if self.retention_caught_up() {
            return HashSet::new();
        }
        let spools = store.retained_spools();
        spools
            .filter(|(.., expiry)| expiry.is_some_and(|at| at <= now))
            .map(|(cursor, ..)| cursor.source.clone())
            .collect()
    }

    pub(in crate::services::tui_o::writer) fn expire_turns(
        &self,
        deriver: &mut UnitDeriver,
        store: &ChannelStore,
        now: SystemTime,
    ) -> HashSet<SourceId> {
        let mut expired = HashSet::new();
        if !self.retention_caught_up() {
            return expired;
        }
        let pins = self.spool_pins();
        for (cursor, _, expiry) in store.retained_spools() {
            let source = &cursor.source;
            if expiry.is_none_or(|at| at > now) || !self.current.historical(source) {
                continue;
            }
            expired.insert(source.clone());
            let reader = self.readers.iter().find(|r| r.source == *source);
            let unread = reader
                .and_then(Reader::backlog_end)
                .is_some_and(|end| end > cursor.captured_through);
            if !unread && !pins.contains(source) && self.drained_history(cursor, reader) {
                let path_is_live =
                    matches!(&self.current, Current::Known(live) if live.path == source.path);
                deriver.expire_turn(source, path_is_live);
            }
        }
        expired
    }

    pub(in crate::services::tui_o::writer) fn collectable(
        &mut self,
        deriver: &UnitDeriver,
        store: &ChannelStore,
        now: SystemTime,
        archive_ready: bool,
    ) -> Vec<(SourceId, usize, Option<ReplayScope>)> {
        let caught_up = archive_ready && self.retention_caught_up();
        let pins = self.spool_pins();
        let readers: HashMap<_, _> = self.readers.iter().map(|r| (&r.source, r)).collect();
        let mut next = None;
        let mut candidates = Vec::new();
        for (cursor, count, expiry) in store.retained_spools() {
            let source = &cursor.source;
            if self.current.historical(source)
                && let Some(at) = expiry.filter(|at| *at > now)
            {
                next = Some(next.map_or(at, |earlier: SystemTime| earlier.min(at)));
            }
            if pins.contains(source) || deriver.needs_rows_of(source) {
                continue;
            }
            let link = self.rotation.link(source);
            let Some((seq, from)) = link.map_or(Some((0, 0)), SourceLink::spool_gc_start) else {
                continue;
            };
            let reader = readers.get(source).copied();
            let partial = reader.is_some_and(|r| {
                !r.parked && (r.retired_watch.is_some() || !deriver.has_unsealed())
            });
            let archive = caught_up
                && self.native.as_ref().is_none_or(|n| n.settled(source))
                && (cursor.retired || expiry.is_some_and(|at| at <= now))
                && (cursor.retired || !deriver.has_unsealed())
                && self.drained_history(cursor, reader);
            let scope = archive
                .then(|| {
                    let scope = (seq, from, deriver.replay_projection());
                    if reader.is_none() || !self.resume_selected(source) {
                        return (link.is_none_or(|link| link.parent.is_none())
                            && store.full_spool_proof(source, scope))
                        .then_some(scope);
                    }
                    self.replay_scope(source, deriver.replay_projection(), Some(store))
                })
                .flatten();
            let keep = if partial {
                usize::from(reader.is_none_or(|r| r.pending.is_none()))
            } else {
                count
            };
            if scope.is_some() || count > keep {
                candidates.push((source.clone(), keep, scope));
            }
        }
        self.spool_expiry = next;
        candidates
    }
}
