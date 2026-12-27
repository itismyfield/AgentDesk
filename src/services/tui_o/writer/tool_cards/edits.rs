use std::collections::{BTreeMap, HashMap};

use tokio::time::Instant;

use super::{CardEntry, CardState, ReplChange, ReplError, Row, ToolMeta, UnitKey, WINDOW, payload};

#[derive(Default)]
pub(in crate::services::tui_o::writer) struct Edits {
    cards: BTreeMap<UnitKey, Edit>,
    settled: BTreeMap<UnitKey, Edit>,
    calls: HashMap<String, (UnitKey, usize)>,
    due: Option<Instant>,
}

pub(in crate::services::tui_o::writer) struct Edit {
    rows: Vec<Row>,
    original: String,
    dirty: bool,
}

impl Edit {
    pub(in crate::services::tui_o::writer) fn contents(&self) -> (String, String) {
        (payload(&self.rows, true), self.original.clone())
    }

    pub(in crate::services::tui_o::writer) fn statuses(&self) -> Vec<char> {
        self.rows.iter().map(|row| row.status).collect()
    }

    fn accepts_late_results(&self) -> bool {
        self.shows('·') || self.rows.iter().any(Row::accepts_inner)
    }

    fn shows(&self, status: char) -> bool {
        self.rows.iter().any(|row| row.status == status)
    }
}

impl Edits {
    pub(super) fn track(&mut self, key: UnitKey, rows: &[Row], state: Option<&CardState>) {
        if rows
            .iter()
            .all(|row| !matches!(row.status, '?' | '·') && !row.accepts_inner())
        {
            return;
        }
        let original = payload(rows, false);
        if original.is_empty() {
            return;
        }
        let mut rows = rows.to_vec();
        let dirty = state.is_some_and(|card| card.dirty);
        if let Some(card) = state {
            for (row, status) in rows.iter_mut().zip(&card.edited) {
                row.status = *status;
            }
            for (at, change) in &card.changes {
                rows[*at].change_repl(change);
            }
        }
        self.calls.extend(
            rows.iter()
                .enumerate()
                .filter(|(_, row)| row.status == '?' || row.accepts_inner())
                .map(|(at, row)| (row.meta.id.clone(), (key.clone(), at))),
        );
        let edit = Edit {
            rows,
            original,
            dirty,
        };
        if dirty {
            self.schedule();
        }
        if dirty || edit.shows('?') {
            self.cards.insert(key, edit);
        } else if edit.accepts_late_results() {
            self.settled.insert(key, edit);
        }
    }

    fn schedule(&mut self) {
        self.due.get_or_insert_with(|| Instant::now() + WINDOW);
    }

    pub(super) fn change_repl(
        &mut self,
        id: &str,
        change: ReplChange,
        inner: Option<Box<ToolMeta>>,
        entries: &mut Vec<CardEntry>,
    ) -> bool {
        let Some((key, at)) = self.calls.get(id).cloned() else {
            return false;
        };
        let Some(edit) = self
            .cards
            .get_mut(&key)
            .or_else(|| self.settled.get_mut(&key))
        else {
            return false;
        };
        let row = &mut edit.rows[at];
        if !row.change_repl(&change) {
            return false;
        }
        let minimal = row.meta.minimal;
        if !matches!(change, ReplChange::Error(_) | ReplChange::Dispatch(_)) {
            if row.status != '?' && !row.accepts_inner() {
                self.calls.remove(id);
            }
            edit.dirty = true;
            if let Some(entry) = self.settled.remove_entry(&key) {
                self.cards.extend([entry]);
            }
            self.schedule();
        }
        entries.push(CardEntry::Repl {
            key,
            at,
            change,
            inner,
        });
        minimal
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &Row> {
        self.cards
            .values()
            .chain(self.settled.values())
            .flat_map(|edit| &edit.rows)
    }

    pub(in crate::services::tui_o::writer) fn retain_visible(
        &mut self,
        visible: impl Fn(&UnitKey) -> bool,
    ) {
        self.cards.retain(|key, _| visible(key));
        self.settled.retain(|key, _| visible(key));
        self.calls.retain(|_, (key, _)| visible(key));
        self.reset_deadline();
    }

    pub(super) fn finish_repls(&mut self, entries: &mut Vec<CardEntry>, turn_boundary: bool) {
        for (key, edit) in self.cards.iter_mut().chain(&mut self.settled) {
            for (at, row) in edit.rows.iter_mut().enumerate() {
                if row.status == '?' || !row.accepts_inner() {
                    continue;
                }
                let change = match (&row.meta.repl_error, turn_boundary) {
                    (None, true) if row.status == '✗' => {
                        ReplChange::Error(ReplError::AwaitingLate)
                    }
                    (Some(ReplError::AwaitingLate), _) | (_, true) => {
                        self.calls.remove(&row.meta.id);
                        ReplChange::Dispatch(None)
                    }
                    _ => continue,
                };
                row.change_repl(&change);
                entries.push(CardEntry::Repl {
                    key: key.clone(),
                    at,
                    change,
                    inner: None,
                });
            }
        }
        self.settled.retain(|_, edit| edit.accepts_late_results());
    }

    pub(super) fn forget_settled(&mut self) {
        self.settled.clear();
    }

    pub(super) fn fail_settled(&mut self, id: &str, code: i64) {
        let failed = |row: &Row| row.meta.id == id && row.status == '·';
        let settled = self
            .settled
            .iter()
            .find(|(_, edit)| edit.rows.iter().any(failed))
            .map(|(key, _)| key.clone());
        if let Some(entry) = settled.and_then(|key| self.settled.remove_entry(&key)) {
            self.cards.extend([entry]);
        }
        for edit in self.cards.values_mut() {
            if let Some(row) = edit.rows.iter_mut().find(|row| failed(row)) {
                row.status = '✗';
                row.meta.exit_code = Some(code);
                edit.dirty = true;
                self.due.get_or_insert_with(|| Instant::now() + WINDOW);
            }
        }
    }

    pub(super) fn resolve(&mut self, id: &str, status: char, code: Option<i64>) {
        let Some((key, at)) = self.calls.get(id) else {
            return;
        };
        let Some(edit) = self.cards.get_mut(key) else {
            return;
        };
        let row = &mut edit.rows[*at];
        if row.meta.repl_eval.is_some() {
            return;
        }
        self.calls.remove(id);
        row.status = status;
        row.meta.exit_code = code;
        edit.dirty = true;
        self.schedule();
    }

    pub(in crate::services::tui_o::writer) fn deadline(&self) -> Option<Instant> {
        self.due
    }

    pub(super) fn dirty(&self) -> usize {
        self.cards.values().filter(|edit| edit.dirty).count()
    }

    pub(in crate::services::tui_o::writer) fn due(&mut self, now: Instant) -> Vec<UnitKey> {
        if self.due.is_none_or(|due| now < due) {
            return Vec::new();
        }
        self.due = Some(now + WINDOW);
        self.cards
            .iter()
            .filter(|(_, edit)| edit.dirty)
            .map(|(key, _)| key.clone())
            .collect()
    }

    pub(in crate::services::tui_o::writer) fn edit(&self, key: &UnitKey) -> &Edit {
        &self.cards[key]
    }

    pub(in crate::services::tui_o::writer) fn ack(&mut self, key: &UnitKey) {
        let edit = self.cards.get_mut(key).expect("in-flight tool card edit");
        edit.dirty = false;
        if !edit.shows('?')
            && let Some(edit) = self.cards.remove(key)
            && edit.accepts_late_results()
        {
            self.settled.insert(key.clone(), edit);
        }
        self.reset_deadline();
    }

    fn reset_deadline(&mut self) {
        if self.cards.values().all(|edit| !edit.dirty) {
            self.due = None;
        }
    }
}
