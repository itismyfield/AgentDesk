use std::collections::{BTreeMap, HashMap};

use tokio::time::Instant;

use super::{Row, UnitKey, WINDOW, payload};

#[derive(Default)]
pub(in crate::services::tui_o::writer) struct Edits {
    cards: BTreeMap<UnitKey, Edit>,
    settled: BTreeMap<UnitKey, Edit>,
    calls: HashMap<String, UnitKey>,
    due: Option<Instant>,
}

pub(in crate::services::tui_o::writer) struct Edit {
    rows: Vec<Row>,
    inner: Vec<Row>,
    original: String,
    dirty: bool,
}

impl Edit {
    pub(in crate::services::tui_o::writer) fn contents(&self) -> (String, String) {
        let rows = [self.rows.as_slice(), &self.inner].concat();
        (payload(&rows, true), self.original.clone())
    }

    pub(in crate::services::tui_o::writer) fn statuses(&self) -> Vec<char> {
        self.rows.iter().map(|row| row.status).collect()
    }

    fn shows(&self, status: char) -> bool {
        self.rows.iter().any(|row| row.status == status)
    }
}

impl Edits {
    pub(super) fn track(&mut self, key: UnitKey, rows: &[Row], statuses: &[char]) {
        if rows.iter().all(|row| !matches!(row.status, '?' | '·')) {
            return;
        }
        let original = payload(rows, false);
        if original.is_empty() {
            return;
        }
        let mut rows = rows.to_vec();
        for (row, status) in rows.iter_mut().zip(statuses) {
            row.status = *status;
        }
        self.calls.extend(
            rows.iter()
                .filter(|row| row.status == '?')
                .map(|row| (row.meta.id.clone(), key.clone())),
        );
        let edit = Edit {
            rows,
            inner: Vec::new(),
            original,
            dirty: false,
        };
        if edit.shows('?') {
            self.cards.insert(key, edit);
        } else {
            self.settled.insert(key, edit);
        }
    }

    pub(super) fn rows_mut(&mut self) -> impl Iterator<Item = &mut Row> {
        self.cards.values_mut().flat_map(|edit| &mut edit.rows)
    }

    pub(super) fn adopt(&mut self, inner: &Row) -> bool {
        let owns =
            |row: &Row| row.meta.minimal && inner.meta.repl_parent.as_ref() == Some(&row.meta.id);
        let edit = self
            .cards
            .values_mut()
            .find(|edit| edit.rows.iter().any(owns));
        if let Some(edit) = edit {
            let mut inner = inner.clone();
            inner.meta.minimal = true;
            edit.inner.push(inner);
            return true;
        }
        false
    }

    pub(super) fn forget_settled(&mut self) {
        self.settled.clear();
    }

    pub(super) fn fail_settled(&mut self, id: &str) {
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
                edit.dirty = true;
                self.due.get_or_insert_with(|| Instant::now() + WINDOW);
            }
        }
    }

    pub(super) fn resolve(&mut self, id: &str, status: char) {
        let Some(key) = self.calls.remove(id) else {
            return;
        };
        let edit = self.cards.get_mut(&key).expect("indexed tool card");
        let row = edit
            .rows
            .iter_mut()
            .find(|row| row.meta.id == id)
            .expect("indexed tool card row");
        row.status = status;
        edit.dirty = true;
        self.due.get_or_insert_with(|| Instant::now() + WINDOW);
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
            && edit.shows('·')
        {
            self.settled.insert(key.clone(), edit);
        }
        if self.cards.values().all(|edit| !edit.dirty) {
            self.due = None;
        }
    }
}
