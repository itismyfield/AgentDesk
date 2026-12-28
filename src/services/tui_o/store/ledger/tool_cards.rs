use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{LedgerEntry, LedgerState, PieceOutcome};
use crate::services::tui_o::shadow::{UnitKey, UnitKind};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolMeta {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exit_code: Option<i64>,
    pub(crate) repl_summary: Option<String>,
    #[serde(default)]
    pub(crate) skill: Option<String>,
    #[serde(default)]
    pub(crate) detail: Option<String>,
    pub(crate) claude_poll: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) described: bool,
    #[serde(default)]
    pub(crate) repl_parent: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) minimal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repl_eval: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repl_error: Option<ReplError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) repl_calls: Vec<(u64, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub(crate) key: UnitKey,
    pub(crate) meta: ToolMeta,
    pub(crate) status: char,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplError {
    AwaitingLate,
    Folded(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplChange {
    Error(ReplError),
    Dispatch(Option<u64>),
    Settled(bool),
    Awaited(String),
    Inner(u64, String),
}

impl Row {
    pub(crate) fn accepts_inner(&self) -> bool {
        self.meta.minimal && self.meta.repl_eval.is_some()
    }

    pub(crate) fn change_repl(&mut self, change: &ReplChange) -> bool {
        match change {
            ReplChange::Error(error) => self.meta.repl_error = Some(error.clone()),
            ReplChange::Dispatch(eval)
                if self.meta.label == "REPL"
                    && (eval.is_none() || self.status == '?')
                    && self.meta.repl_eval != *eval =>
            {
                self.meta.repl_eval = *eval;
            }
            ReplChange::Settled(failed) if self.status == '?' => {
                self.status = if *failed { '✗' } else { '✓' };
            }
            ReplChange::Awaited(name) if self.meta.claude_poll && self.meta.summary.is_none() => {
                self.meta.repl_summary = Some(name.clone());
            }
            ReplChange::Inner(index, label) if self.meta.minimal && self.meta.label == "REPL" => {
                if self.meta.repl_calls.iter().any(|(seen, _)| seen == index) {
                    return false;
                }
                self.meta.repl_calls.push((*index, label.clone()));
            }
            _ => return false,
        }
        true
    }
}

pub(crate) fn card_key(last: &UnitKey) -> UnitKey {
    let mut key = last.clone();
    key.native_key.push_str("#card");
    key
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CardEntry {
    Closed {
        rows: Vec<Row>,
    },
    Edited {
        key: UnitKey,
        statuses: Vec<char>,
    },
    Repl {
        key: UnitKey,
        at: usize,
        change: ReplChange,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inner: Option<Box<ToolMeta>>,
    },
}

impl From<CardEntry> for LedgerEntry {
    fn from(entry: CardEntry) -> Self {
        Self::ToolCard {
            entry: Box::new(entry),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CardState {
    pub(crate) original: Vec<Row>,
    pub(crate) edited: Vec<char>,
    pub(crate) changes: Vec<(usize, ReplChange)>,
    pub(crate) dirty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CardGroup {
    pub(crate) members: Box<[Arc<UnitKey>]>,
    pub(crate) state: Option<Box<CardState>>,
}

impl CardGroup {
    fn release_finished(&mut self) {
        if let Some(card) = self.state.as_ref()
            && !card.dirty
            && card.original.iter().enumerate().all(|(at, row)| {
                card.edited.get(at).copied().unwrap_or(row.status) != '?' && !row.accepts_inner()
            })
        {
            self.state = None;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Cards {
    groups: BTreeMap<UnitKey, CardGroup>,
    members: Vec<UnitKey>,
}

impl Cards {
    pub(super) fn observe_member(&mut self, key: &UnitKey) {
        if key.kind == UnitKind::Tool {
            self.members.push(key.clone());
        }
    }

    pub(super) fn awaits_card(&self, key: &UnitKey) -> bool {
        self.members.contains(key)
    }

    pub(super) fn settle_membership(&mut self, key: &UnitKey) {
        let Some(last) = key.card_last_member() else {
            return;
        };
        if let Some(card) = self.groups.get(key) {
            self.members
                .retain(|member| !card.members.iter().any(|key| key.as_ref() == member));
        } else if let Some(index) = self.members.iter().position(|member| {
            member.native_key == last
                && member.provider == key.provider
                && member.channel_id == key.channel_id
        }) {
            let members = self.members.drain(..=index).map(Arc::new).collect();
            self.groups.insert(
                key.clone(),
                CardGroup {
                    members,
                    state: None,
                },
            );
        }
    }
}

impl LedgerState {
    pub(crate) fn tool_cards(&self) -> impl Iterator<Item = (&UnitKey, &CardGroup)> {
        self.tool_cards.groups.iter()
    }

    pub(crate) fn tool_card_released(&self, key: &UnitKey) -> bool {
        let card = self.tool_cards.groups.get(key);
        card.is_some_and(|card| card.state.is_none())
    }

    pub(crate) fn tool_card_message(&self, key: &UnitKey) -> Option<(u64, u64)> {
        let (serial, piece) = self.latest_piece(key, 0)?;
        match piece.outcome {
            Some(PieceOutcome::Posted(id)) => Some((serial, id)),
            _ => None,
        }
    }
}

pub(super) fn apply(state: &mut LedgerState, entry: CardEntry) {
    match entry {
        CardEntry::Closed { rows } => {
            let Some(last) = rows.last() else {
                return state.violate("empty tool card membership".into());
            };
            let key = card_key(&last.key);
            if state.tool_cards.groups.contains_key(&key) {
                state.violate("tool card membership closed twice".into());
                return;
            }
            let members = rows.iter().map(|row| Arc::new(row.key.clone())).collect();
            state.tool_cards.groups.insert(
                key,
                CardGroup {
                    members,
                    state: Some(Box::new(CardState {
                        original: rows,
                        ..CardState::default()
                    })),
                },
            );
        }
        CardEntry::Repl {
            key, at, change, ..
        } => {
            let posted = state.tool_card_message(&key).is_some();
            let Some(group) = state.tool_cards.groups.get_mut(&key) else {
                return state.violate("REPL update missing card".into());
            };
            let Some(card) = group.state.as_mut().filter(|card| at < card.original.len()) else {
                return state.violate("REPL update missing parent".into());
            };
            let row = &mut card.original[at];
            if let ReplChange::Error(error) = change {
                row.meta.repl_error = Some(error);
            } else if let ReplChange::Dispatch(eval) = change {
                row.meta.repl_eval = eval;
                if posted {
                    group.release_finished();
                }
            } else {
                card.changes.push((at, change));
                card.dirty = true;
            }
        }
        CardEntry::Edited { key, statuses } => {
            if state.tool_card_message(&key).is_none() {
                return state.violate("tool card edited without a post".into());
            }
            let Some(group) = state.tool_cards.groups.get_mut(&key) else {
                return state.violate("tool card edit missing membership".into());
            };
            let Some(card) = group
                .state
                .as_mut()
                .filter(|card| statuses.len() == card.original.len())
            else {
                return state.violate("tool card edit changed membership".into());
            };
            card.dirty = false;
            card.edited = statuses;
            group.release_finished();
        }
    }
}

pub(super) fn posted(state: &mut LedgerState, serial: u64) {
    let Some(piece) = state.pieces.get(&serial) else {
        return;
    };
    if piece.unit_key.kind == UnitKind::Tool
        && let Some(group) = state.tool_cards.groups.get_mut(&piece.unit_key)
    {
        group.release_finished();
    }
}

pub(super) fn excluded(state: &mut LedgerState, key: &UnitKey) {
    if let Some(card) = state.tool_cards.groups.get_mut(key) {
        card.state = None;
    }
}
