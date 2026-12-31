use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use super::exclusion_reason::{
    ExclusionReason, IMAGE_ATTEMPTED, SHARED_REASONS, TOOL_CALL_CARD, TURN_SUMMARY_REPLACED,
};
use super::{
    CardKey, CardSnapshot, CompactKey, LedgerState, NativeExclusions, PieceOutcome, Prefix,
    ResultKey, TextExclusions, prefix,
};
use crate::services::tui_o::shadow::{
    ShadowProvider, TURN_SUMMARY_SUFFIX, UnitKey, UnitKeyRef, UnitKind,
};
use crate::services::tui_o::size_estimate::map_bytes;

impl CompactKey {
    fn id(id: &str) -> Option<[u8; 24]> {
        let bytes: [u8; 24] = id.as_bytes().try_into().ok()?;
        bytes.iter().all(u8::is_ascii_alphanumeric).then_some(bytes)
    }

    fn parse(key: &str) -> Option<Self> {
        if let Some(id) = key.strip_prefix("toolu_") {
            return Some(Self::Tool(Self::id(id)?));
        }
        if let Some(id) = key.strip_prefix("msg_") {
            let (id, index) = id.split_once(':')?;
            if index.starts_with('+') || (index.len() > 1 && index.starts_with('0')) {
                return None;
            }
            return Some(Self::Message(Self::id(id)?, index.parse().ok()?));
        }
        let repl = key.strip_prefix("repl_");
        let id = repl.unwrap_or(key);
        if id.len() != 36 {
            return None;
        }
        let uuid = uuid::Uuid::try_parse(id).ok()?;
        (uuid.hyphenated().encode_lower(&mut [0; 36]) == id)
            .then_some(Self::Uuid(uuid, repl.is_some()))
    }

    fn native_key(self) -> String {
        let mut text = String::with_capacity(46);
        match self {
            Self::Tool(bytes) => write!(text, "toolu_{}", std::str::from_utf8(&bytes).unwrap()),
            Self::Message(bytes, index) => {
                write!(text, "msg_{}:{index}", std::str::from_utf8(&bytes).unwrap())
            }
            Self::Uuid(id, true) => write!(text, "repl_{id}"),
            Self::Uuid(id, false) => write!(text, "{id}"),
        }
        .unwrap();
        text
    }
}

impl<'a> ResultKey<&'a str> {
    pub(in crate::services::tui_o) fn parse(text: &'a str) -> Self {
        CompactKey::parse(text).map_or(Self::Text(text), Self::Compact)
    }

    pub(in crate::services::tui_o) fn shared(self) -> Arc<CardKey> {
        Arc::new(self.owned())
    }

    pub(in crate::services::tui_o) fn owned(self) -> CardKey {
        match self {
            Self::Compact(key) => CardKey::Compact(key),
            Self::Text(text) => CardKey::Text(text.into()),
        }
    }
}

impl hashbrown::Equivalent<Arc<CardKey>> for ResultKey<&str> {
    fn equivalent(&self, key: &Arc<CardKey>) -> bool {
        *self == key.borrowed()
    }
}

impl CardKey {
    pub(in crate::services::tui_o) fn is_tool_name(&self) -> bool {
        !matches!(self, CardKey::Text(text) if text.contains('#'))
    }

    fn borrowed(&self) -> ResultKey<&str> {
        match self {
            Self::Compact(key) => ResultKey::Compact(*key),
            Self::Text(text) => ResultKey::Text(text),
        }
    }

    pub(in crate::services::tui_o) fn native_key(&self) -> String {
        match self {
            Self::Compact(key) => key.native_key(),
            Self::Text(text) => text.to_string(),
        }
    }

    pub(in crate::services::tui_o) fn unit(&self, (channel_id, provider, kind): Prefix) -> UnitKey {
        UnitKey {
            channel_id,
            provider,
            kind,
            native_key: self.native_key(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum ResultEntry {
    Compact(CompactKey, u8),
    Text(Box<str>, u8),
    Custom(Box<(ResultKey<Box<str>>, ExclusionReason)>),
}

impl ResultEntry {
    fn new(native_key: String, reason: ExclusionReason) -> Self {
        let compact = CompactKey::parse(&native_key);
        if let Some(id) = reason.shared_id() {
            return match compact {
                Some(key) => Self::Compact(key, id),
                None => Self::Text(native_key.into_boxed_str(), id),
            };
        }
        let key = compact.map_or_else(
            || ResultKey::Text(native_key.into_boxed_str()),
            ResultKey::Compact,
        );
        Self::Custom(Box::new((key, reason)))
    }

    fn key(&self) -> ResultKey<&str> {
        match self {
            Self::Compact(key, _) => ResultKey::Compact(*key),
            Self::Text(text, _) => ResultKey::Text(text),
            Self::Custom(pair) => pair.0.borrowed(),
        }
    }

    fn reason(&self) -> &str {
        match self {
            Self::Compact(_, id) | Self::Text(_, id) => SHARED_REASONS[*id as usize],
            Self::Custom(pair) => pair.1.as_str(),
        }
    }

    fn heap_bytes(&self) -> usize {
        let key = match self.key() {
            ResultKey::Text(text) => text.len(),
            ResultKey::Compact(_) => 0,
        };
        key + match self {
            Self::Custom(pair) => size_of_val(pair.as_ref()) + pair.1.owned_bytes(),
            _ => 0,
        }
    }
}

impl Eq for NativeExclusions {}

impl PartialEq for NativeExclusions {
    fn eq(&self, other: &Self) -> bool {
        self.iter().count() == other.iter().count()
            && self
                .iter()
                .all(|entry| other.get(entry.key()) == Some(entry.reason()))
    }
}

impl NativeExclusions {
    fn insert(&mut self, entry: ResultEntry) {
        let entries = if self.updates.is_empty()
            && let Some(entries) = Arc::get_mut(&mut self.initial)
        {
            entries
        } else {
            &mut self.updates
        };
        let key = entry.key();
        entries
            .entry(
                self.hasher.hash_one(key),
                |e| e.key() == key,
                |e| self.hasher.hash_one(e.key()),
            )
            .insert(entry);
    }

    fn get(&self, key: ResultKey<&str>) -> Option<&str> {
        let hash = self.hasher.hash_one(key);
        let matches = |entry: &ResultEntry| entry.key() == key;
        self.updates
            .find(hash, matches)
            .or_else(|| self.initial.find(hash, matches))
            .map(ResultEntry::reason)
    }

    fn reason(&self, key: &str) -> Option<&str> {
        self.get(ResultKey::parse(key))
    }

    pub(in crate::services::tui_o) fn contains(&self, key: &str) -> bool {
        self.reason(key).is_some()
    }

    fn iter(&self) -> impl Iterator<Item = &ResultEntry> {
        self.initial
            .iter()
            .filter(|e| {
                self.updates.is_empty()
                    || self
                        .updates
                        .find(self.hasher.hash_one(e.key()), |u| u.key() == e.key())
                        .is_none()
            })
            .chain(self.updates.iter())
    }

    fn estimated_bytes(&self) -> usize {
        [&*self.initial, &self.updates]
            .into_iter()
            .map(|table| {
                map_bytes(table.iter().map(|e| (e, &())), |(entry, _)| {
                    entry.heap_bytes()
                })
            })
            .sum()
    }
}

impl PartialEq for TextExclusions {
    fn eq(&self, other: &Self) -> bool {
        self.iter().count() == other.iter().count()
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}

impl TextExclusions {
    fn insert(&mut self, key: Box<str>, reason: ExclusionReason) {
        let entries = if self.updates.is_empty()
            && let Some(entries) = Arc::get_mut(&mut self.initial)
        {
            entries
        } else {
            &mut self.updates
        };
        entries.insert(key, reason);
    }

    fn remove(&mut self, key: &str) -> bool {
        let updated = self.updates.remove(key).is_some();
        if self.initial.contains_key(key) {
            Arc::make_mut(&mut self.initial).remove(key);
            return true;
        }
        updated
    }

    fn get(&self, key: &str) -> Option<&ExclusionReason> {
        self.updates.get(key).or_else(|| self.initial.get(key))
    }

    fn iter(&self) -> impl Iterator<Item = (&str, &ExclusionReason)> {
        self.initial
            .iter()
            .filter(|(key, _)| !self.updates.contains_key(*key))
            .chain(self.updates.iter())
            .map(|(key, reason)| (key.as_ref(), reason))
    }

    fn estimated_bytes(&self) -> usize {
        [&*self.initial, &self.updates]
            .into_iter()
            .map(|map| map_bytes(map.iter(), |(key, reason)| key.len() + reason.owned_bytes()))
            .sum()
    }
}

type CallTable = hashbrown::HashSet<Arc<CardKey>, RandomState>;

#[derive(Clone, Debug, Default, Eq)]
pub(in crate::services::tui_o) struct CardCalls {
    initial: Arc<CallTable>,
    updates: CallTable,
    unexcluded: CallTable,
}

impl PartialEq for CardCalls {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self.unexcluded == other.unexcluded
            && self.keys().all(|key| other.contains(key.borrowed()))
    }
}

impl CardCalls {
    fn get(&self, native: ResultKey<&str>) -> Option<&Arc<CardKey>> {
        self.initial
            .get(&native)
            .or_else(|| self.updates.get(&native))
    }

    pub(in crate::services::tui_o) fn contains(&self, native: ResultKey<&str>) -> bool {
        self.get(native).is_some()
    }

    pub(in crate::services::tui_o) fn excluded(&self, native: ResultKey<&str>) -> bool {
        self.contains(native) && !self.unexcluded.contains(&native)
    }

    fn call(&mut self, native: ResultKey<&str>, exclude: bool) -> (Arc<CardKey>, bool) {
        let mut inserted = false;
        let create = |_: &ResultKey<&str>| {
            inserted = true;
            native.shared()
        };
        let key = if self.updates.is_empty()
            && let Some(initial) = Arc::get_mut(&mut self.initial)
        {
            initial.get_or_insert_with(&native, create)
        } else if let Some(key) = self.initial.get(&native) {
            key
        } else {
            self.updates.get_or_insert_with(&native, create)
        };
        if inserted && !exclude {
            self.unexcluded.insert(key.clone());
        }
        let first = exclude && (inserted || self.unexcluded.remove(&native));
        (key.clone(), first)
    }

    fn clear(&mut self, native: ResultKey<&str>) {
        if let Some(key) = self.get(native) {
            self.unexcluded.insert(key.clone());
        }
    }

    fn len(&self) -> usize {
        self.initial.len() + self.updates.len()
    }

    fn keys(&self) -> impl Iterator<Item = &Arc<CardKey>> {
        self.initial.iter().chain(&self.updates)
    }

    pub(in crate::services::tui_o) fn iter(&self) -> impl Iterator<Item = (&Arc<CardKey>, bool)> {
        self.keys().map(|key| (key, !self.unexcluded.contains(key)))
    }

    fn estimated_bytes(&self) -> usize {
        let calls: usize = [&*self.initial, &self.updates]
            .into_iter()
            .map(|table| {
                map_bytes(table.iter().map(|key| (key, &())), |(key, _)| {
                    size_of::<CardKey>()
                        + match key.as_ref() {
                            CardKey::Compact(_) => 0,
                            CardKey::Text(text) => text.len(),
                        }
                })
            })
            .sum();
        calls
            + size_of_val(self.initial.as_ref())
            + self.unexcluded.len() * size_of::<Arc<CardKey>>()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Exclusions {
    groups: HashMap<Prefix, TextExclusions>,
    results: HashMap<(u64, ShadowProvider), NativeExclusions>,
    card_calls: CardSnapshot,
}

impl Exclusions {
    pub(super) fn estimated_bytes(&self) -> usize {
        map_bytes(self.groups.iter(), |(_, entries)| entries.estimated_bytes())
            + map_bytes(self.results.iter(), |(_, entries)| {
                entries.estimated_bytes()
            })
            + map_bytes(self.card_calls.iter(), |(_, calls)| calls.estimated_bytes())
    }

    fn call(&mut self, key: &UnitKey, exclude: bool) -> (Arc<CardKey>, bool) {
        self.card_calls
            .entry(prefix(key))
            .or_default()
            .call(ResultKey::parse(&key.native_key), exclude)
    }

    pub(super) fn card_member(&mut self, key: &UnitKey) -> Arc<CardKey> {
        if key.kind == UnitKind::Tool {
            self.call(key, false).0
        } else {
            ResultKey::parse(&key.native_key).shared()
        }
    }

    fn record(&mut self, key: UnitKey, reason: ExclusionReason) -> Option<(Prefix, Arc<CardKey>)> {
        if key.kind == UnitKind::ToolResult {
            self.results
                .entry((key.channel_id, key.provider))
                .or_default()
                .insert(ResultEntry::new(key.native_key, reason));
            return None;
        }
        let prefix = prefix(&key);
        if key.kind == UnitKind::Tool {
            if reason.as_str() == TOOL_CALL_CARD {
                let replaced = self
                    .groups
                    .get_mut(&prefix)
                    .is_some_and(|entries| entries.remove(&key.native_key));
                let (member, first) = self.call(&key, true);
                return (first && !replaced).then_some((prefix, member));
            }
            if let Some(calls) = self.card_calls.get_mut(&prefix) {
                calls.clear(ResultKey::parse(&key.native_key));
            }
        }
        self.groups
            .entry(prefix)
            .or_default()
            .insert(key.native_key.into_boxed_str(), reason);
        None
    }

    pub(super) fn get(&self, key: &UnitKey) -> Option<&str> {
        if key.kind == UnitKind::Tool
            && let Some(calls) = self.card_calls.get(&prefix(key))
            && calls.excluded(ResultKey::parse(&key.native_key))
        {
            return Some(TOOL_CALL_CARD);
        }
        if key.kind == UnitKind::ToolResult {
            return self
                .results
                .get(&(key.channel_id, key.provider))?
                .reason(&key.native_key);
        }
        self.native_reason(key.into())
    }

    fn native_reason(&self, key: UnitKeyRef<'_>) -> Option<&str> {
        self.groups
            .get(&(key.channel_id, key.provider, key.kind))?
            .get(key.native_key)
            .map(ExclusionReason::as_str)
    }

    fn cleared_turn(&self, mark: UnitKeyRef<'_>) -> bool {
        let Some(native_key) = mark.native_key.strip_suffix("#turn") else {
            return false;
        };
        [UnitKind::Body, UnitKind::Tool].into_iter().any(|kind| {
            self.native_reason(UnitKeyRef {
                native_key,
                kind,
                ..mark
            }) == Some(super::CLEAR_REJECTED)
        })
    }

    pub(super) fn text_entries(&self) -> impl Iterator<Item = (UnitKeyRef<'_>, &str)> {
        self.groups
            .iter()
            .flat_map(|(&(channel_id, provider, kind), entries)| {
                entries.iter().map(move |(native_key, reason)| {
                    let key = UnitKeyRef {
                        channel_id,
                        provider,
                        native_key,
                        kind,
                    };
                    (key, reason.as_str())
                })
            })
    }

    fn card_exclusions(&self) -> impl Iterator<Item = (Prefix, &Arc<CardKey>)> {
        self.card_calls.iter().flat_map(|(&scope, calls)| {
            calls
                .iter()
                .filter_map(move |(key, excluded)| excluded.then_some((scope, key)))
        })
    }

    fn result_keys(&self, include: fn(&str) -> bool) -> impl Iterator<Item = UnitKey> {
        self.results
            .iter()
            .flat_map(move |(&(channel_id, provider), results)| {
                results
                    .iter()
                    .filter(move |entry| include(entry.reason()))
                    .map(move |entry| UnitKey {
                        channel_id,
                        provider,
                        kind: UnitKind::ToolResult,
                        native_key: match entry.key() {
                            ResultKey::Compact(key) => key.native_key(),
                            ResultKey::Text(text) => text.to_owned(),
                        },
                    })
            })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn keys(&self) -> impl Iterator<Item = UnitKey> {
        self.text_entries()
            .map(|(key, _)| key.into_owned())
            .chain(self.card_exclusions().map(|(scope, key)| key.unit(scope)))
            .chain(self.result_keys(|_| true))
    }
}

impl LedgerState {
    pub(in crate::services::tui_o::store) fn posted_provider(&self) -> Option<ShadowProvider> {
        let mut providers = self.pieces.values().map(|piece| piece.unit_key.provider);
        let provider = providers.next()?;
        (!self.posted.is_empty()
            && providers.all(|p| p == provider)
            && self.excluded.groups.keys().all(|key| key.1 == provider)
            && self.excluded.results.keys().all(|key| key.1 == provider)
            && self.excluded.card_calls.keys().all(|key| key.1 == provider))
        .then_some(provider)
    }

    pub(in crate::services::tui_o) fn has_cleared_rejection(&self) -> bool {
        self.excluded
            .text_entries()
            .any(|(_, reason)| reason == super::CLEAR_REJECTED)
            || self
                .excluded
                .results
                .values()
                .flat_map(NativeExclusions::iter)
                .any(|entry| entry.reason() == super::CLEAR_REJECTED)
    }

    pub(in crate::services::tui_o) fn committed_tool_results(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> NativeExclusions {
        self.excluded
            .results
            .get(&(channel, provider))
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn index_resolved(&mut self, serial: u64) {
        if let Some(piece) = self.pieces.get(&serial)
            && piece.outcome != Some(PieceOutcome::NotSent)
        {
            self.unsent_originals.remove(&serial);
        }
        if let Some(piece) = self.pieces.get(&serial)
            && piece.next_send(serial).is_some()
            && (!piece.needs_origin()
                || (self.reply_to(serial).is_some() && self.output_origin(serial).is_none()))
            && self
                .latest_piece(&piece.unit_key, piece.piece_index)
                .is_some_and(|(latest, _)| latest == serial)
            && self.excluded(&piece.unit_key).is_none()
        {
            self.budget_roots.insert(serial);
        } else {
            self.budget_roots.remove(&serial);
        }
    }

    pub(super) fn record_exclusion(&mut self, key: UnitKey, reason: ExclusionReason) {
        let other_unit = |serial: &u64| {
            self.pieces
                .get(serial)
                .is_some_and(|piece| piece.unit_key != key)
        };
        self.budget_roots.retain(other_unit);
        if reason.as_str() != IMAGE_ATTEMPTED {
            self.unsent_originals.retain(|serial, _| other_unit(serial));
        }
        if let Some(member) = self.excluded.record(key, reason) {
            self.tool_cards.observe_member(member);
        }
    }

    pub(in crate::services::tui_o) fn settled_exclusion(&self, key: &UnitKey, index: u32) -> bool {
        self.excluded(key).is_some() && self.unsent_original(key, index).is_none()
    }

    pub(in crate::services::tui_o) fn card_snapshot(&self) -> Arc<CardSnapshot> {
        Arc::new(self.excluded.card_calls.clone())
    }

    pub(in crate::services::tui_o) fn card_call_counts(
        &self,
    ) -> impl Iterator<Item = (Prefix, usize)> {
        self.excluded
            .card_calls
            .iter()
            .map(|(&scope, calls)| (scope, calls.len()))
    }

    pub fn card_tool_keys(&self) -> BTreeSet<UnitKey> {
        self.card_tools()
            .map(|(scope, call)| call.unit(scope))
            .collect()
    }

    pub(in crate::services::tui_o) fn card_tools(
        &self,
    ) -> impl Iterator<Item = (Prefix, &Arc<CardKey>)> {
        self.excluded
            .card_exclusions()
            .filter(|(_, key)| key.is_tool_name())
    }

    pub fn non_card_tool_keys(&self) -> BTreeSet<UnitKey> {
        let excluded = self
            .excluded
            .text_entries()
            .filter(|(_, reason)| *reason != TOOL_CALL_CARD)
            .map(|(key, _)| key);
        excluded
            .chain(
                self.latest_pieces()
                    .map(|piece| UnitKeyRef::from(&piece.unit_key)),
            )
            .filter(|key| key.kind == UnitKind::Tool && !key.native_key.contains('#'))
            .map(UnitKeyRef::into_owned)
            .collect()
    }

    pub(crate) fn started_bodies(&self, wanted: impl Fn(&str) -> bool) -> HashSet<UnitKey> {
        self.latest_pieces()
            .filter(|piece| {
                piece.piece_index == 0
                    && piece.unit_key.kind == UnitKind::Body
                    && (wanted(&piece.unit_key.native_key) || piece.has_thinking_label())
            })
            .map(|piece| piece.unit_key.clone())
            .collect()
    }

    pub fn summary_turn_marks(&self) -> BTreeSet<String> {
        self.excluded
            .text_entries()
            .filter(|(_, reason)| *reason == "turn_summary_open")
            .filter(|(key, _)| !self.excluded.cleared_turn(*key))
            .map(|(key, _)| key.native_key.to_owned())
            .chain(
                self.excluded
                    .result_keys(|reason| reason == "turn_summary_open")
                    .filter(|key| !self.excluded.cleared_turn(key.into()))
                    .map(|key| key.native_key),
            )
            .collect()
    }

    pub(in crate::services::tui_o) fn summary_text_and_piece_hashes(
        &self,
    ) -> impl Iterator<Item = u64> {
        self.excluded
            .text_entries()
            .map(|(key, _)| key)
            .filter(|key| {
                !(key.kind == UnitKind::Tool
                    && key.native_key.ends_with(TURN_SUMMARY_SUFFIX)
                    && self.excluded.native_reason(*key) == Some(TURN_SUMMARY_REPLACED))
            })
            .chain(
                self.latest_pieces()
                    .map(|piece| UnitKeyRef::from(&piece.unit_key)),
            )
            .filter(|key| matches!(key.kind, UnitKind::Body | UnitKind::Tool))
            .map(UnitKeyRef::unit_hash)
    }

    pub fn summary_disposed_unit_hashes(&self) -> BTreeSet<u64> {
        self.summary_text_and_piece_hashes()
            .chain(
                self.excluded
                    .card_exclusions()
                    .map(|(scope, key)| UnitKeyRef::from(&key.unit(scope)).unit_hash()),
            )
            .collect()
    }
}
