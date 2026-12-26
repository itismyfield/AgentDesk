use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{LedgerEntry, LedgerState, PieceOutcome};
use crate::services::tui_o::shadow::{UnitKey, UnitKind};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolMeta {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) summary: Option<String>,
    pub(crate) repl_summary: Option<String>,
    #[serde(default)]
    pub(crate) skill: Option<String>,
    #[serde(default)]
    pub(crate) detail: Option<String>,
    pub(crate) claude_poll: bool,
    #[serde(default)]
    pub(crate) repl_parent: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) minimal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repl_eval: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub(crate) key: UnitKey,
    pub(crate) meta: ToolMeta,
    pub(crate) status: char,
}

pub(crate) fn card_key(last: &UnitKey) -> UnitKey {
    let mut key = last.clone();
    key.native_key.push_str("#card");
    key
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CardEntry {
    Closed { rows: Vec<Row> },
    Edited { key: UnitKey, statuses: Vec<char> },
}

impl From<CardEntry> for LedgerEntry {
    fn from(entry: CardEntry) -> Self {
        Self::ToolCard {
            entry: Box::new(entry),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CardState {
    pub(crate) members: Vec<UnitKey>,
    pub(crate) original: Vec<Row>,
    pub(crate) edited: Vec<char>,
}

impl CardState {
    fn release_rows(&mut self) {
        self.original = Vec::new();
        self.edited = Vec::new();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Cards {
    groups: BTreeMap<UnitKey, CardState>,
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
            self.members.retain(|member| !card.members.contains(member));
        } else if let Some(index) = self.members.iter().position(|member| {
            member.native_key == last
                && member.provider == key.provider
                && member.channel_id == key.channel_id
        }) {
            let members = self.members.drain(..=index).collect();
            self.groups.insert(
                key.clone(),
                CardState {
                    members,
                    original: Vec::new(),
                    edited: Vec::new(),
                },
            );
        }
    }
}

impl LedgerState {
    pub(crate) fn tool_cards(&self) -> impl Iterator<Item = (&UnitKey, &CardState)> {
        self.tool_cards.groups.iter()
    }

    pub(crate) fn tool_card_released(&self, key: &UnitKey) -> bool {
        let card = self.tool_cards.groups.get(key);
        card.is_some_and(|card| card.original.is_empty())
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
            let members = rows.iter().map(|row| row.key.clone()).collect();
            if state.tool_cards.groups.contains_key(&key) {
                state.violate("tool card membership closed twice".into());
                return;
            }
            state.tool_cards.groups.insert(
                key,
                CardState {
                    members,
                    original: rows,
                    edited: Vec::new(),
                },
            );
        }
        CardEntry::Edited { key, statuses } => {
            if state.tool_card_message(&key).is_none() {
                return state.violate("tool card edited without a post".into());
            }
            let Some(card) = state.tool_cards.groups.get_mut(&key) else {
                return state.violate("tool card edit missing membership".into());
            };
            if statuses.len() != card.original.len() || statuses.is_empty() {
                return state.violate("tool card edit changed membership".into());
            }
            if statuses.contains(&'?') {
                card.edited = statuses;
            } else {
                card.release_rows();
            }
        }
    }
}

pub(super) fn posted(state: &mut LedgerState, serial: u64) {
    let Some(piece) = state.pieces.get(&serial) else {
        return;
    };
    if piece.unit_key.kind == UnitKind::Tool
        && let Some(card) = state.tool_cards.groups.get_mut(&piece.unit_key)
        && card.original.iter().all(|row| row.status != '?')
    {
        card.release_rows();
    }
}

pub(super) fn excluded(state: &mut LedgerState, key: &UnitKey) {
    if let Some(card) = state.tool_cards.groups.get_mut(key) {
        card.release_rows();
    }
}
