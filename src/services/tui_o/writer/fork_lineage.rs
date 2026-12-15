//! Native row identities a forked source shares with the bytes its parent's cursor has consumed.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{LINEAGE_SCAN_CAP_BYTES, Seen, record_keys};
use crate::services::tui_o::shadow::capture::{
    FileMatch, PrefixConsumer, SourceCapture, file_identity, file_match,
};
use crate::services::tui_o::shadow::identity::row_key;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, UnitKind};
use crate::services::tui_o::store::{ChannelStore, spool::SpoolFrame};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Id {
    Row(String),
    Unit(String, UnitKind, Seen),
}

/// A row's uuid and the unit keys it seals or announces; `units` is `None` for a blocked row.
pub(super) struct RowIds {
    row: Option<String>,
    units: Option<Vec<(String, UnitKind, Seen)>>,
}

impl RowIds {
    /// `None` when the line is not a JSON record.
    pub(super) fn of(provider: ShadowProvider, line: &[u8]) -> Option<Self> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Some(Self {
                row: None,
                units: Some(Vec::new()),
            });
        }
        let value: Value = serde_json::from_slice(line).ok()?;
        Some(Self::from_value(provider, &value))
    }

    fn from_value(provider: ShadowProvider, value: &Value) -> Self {
        let units = record_keys(provider, value);
        let row = row_key(value);
        Self { row, units }
    }

    /// Carries no identity at all, so it neither extends nor ends an inherited prefix.
    pub(super) fn is_empty(&self) -> bool {
        self.row.is_none() && self.units.as_ref().is_some_and(Vec::is_empty)
    }

    fn all(&self) -> impl Iterator<Item = Id> + '_ {
        let row = self.row.iter().map(|uuid| Id::Row(uuid.clone()));
        let units = self.units.iter().flatten();
        row.chain(units.map(|(key, kind, seen)| Id::Unit(key.clone(), *kind, *seen)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    /// Every identity is in the parent's consumed set.
    Inherited,
    /// None is.
    New,
    /// Some are, or a blocked row whose uuid the parent never consumed.
    Unidentified,
}

/// Identities of the complete lines in the parent's bytes `0..through`.
#[derive(Default)]
pub(super) struct Lineage {
    through: u64,
    spool_proof: Option<(String, Vec<u64>)>,
    ids: HashMap<Id, (u64, [u8; 32])>,
    /// Bytes after the last newline before `through`, joined to the next read.
    tail: Vec<u8>,
}

impl Lineage {
    /// Automatic boundaries require all identities and native content, including excluded bodies.
    pub(super) fn native_class(&self, provider: ShadowProvider, line: &[u8], from: u64) -> Class {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return Class::Unidentified;
        };
        let row = RowIds::from_value(provider, &value);
        if row.is_empty() || row.units.is_none() {
            return Class::Unidentified;
        }
        match self.class_from(&row, from) {
            Class::Inherited => {
                let digest = native_digest(&value);
                if row.all().all(|id| {
                    self.ids
                        .get(&id)
                        .is_some_and(|(_, held)| Some(*held) == digest)
                }) {
                    Class::Inherited
                } else {
                    Class::Unidentified
                }
            }
            Class::New if self.class(&row) == Class::New => Class::New,
            _ => Class::Unidentified,
        }
    }

    pub(super) fn class(&self, row: &RowIds) -> Class {
        self.class_from(row, 0)
    }

    pub(super) fn class_from(&self, row: &RowIds, from: u64) -> Class {
        let in_range = |id: &Id| self.ids.get(id).is_some_and(|(start, _)| *start >= from);
        let held = |id: &Id| match id {
            Id::Unit(key, kind, Seen::Announced) => {
                in_range(id) || in_range(&Id::Unit(key.clone(), *kind, Seen::Sealed))
            }
            id => in_range(id),
        };
        if row.units.is_none() {
            let inherited = row
                .row
                .as_ref()
                .is_some_and(|uuid| held(&Id::Row(uuid.clone())));
            return if inherited {
                Class::Inherited
            } else {
                Class::Unidentified
            };
        }
        let (count, kept) = row
            .all()
            .fold((0, 0), |(n, k), id| (n + 1, k + usize::from(held(&id))));
        match kept {
            0 => Class::New,
            kept if kept == count => Class::Inherited,
            _ => Class::Unidentified,
        }
    }

    fn finish_row(&mut self, provider: ShadowProvider, start: u64) {
        if let Ok(value) = serde_json::from_slice::<Value>(&self.tail) {
            let row = RowIds::from_value(provider, &value);
            let mut ids = row.all().peekable();
            if ids.peek().is_some()
                && let Some(digest) = native_digest(&value)
            {
                for id in ids {
                    self.ids.insert(id, (start, digest));
                }
            }
        }
        self.tail.clear();
    }

    fn read_to(&mut self, provider: ShadowProvider, mut reader: impl BufRead) -> Option<()> {
        loop {
            let start = self.through - self.tail.len() as u64;
            let read = reader.read_until(b'\n', &mut self.tail).ok()?;
            self.through += read as u64;
            if read == 0 || self.tail.last() != Some(&b'\n') {
                self.tail.shrink_to_fit();
                return Some(());
            }
            self.finish_row(provider, start);
        }
    }
}

struct Prefix<'a>(ShadowProvider, Lineage, &'a [u64]);

impl PrefixConsumer for Prefix<'_> {
    fn prefix_bytes(&mut self, mut bytes: &[u8]) {
        let Self(provider, lineage, cuts) = self;
        while !bytes.is_empty() {
            let limit = cuts.first().map_or(bytes.len(), |cut| {
                (*cut - lineage.through).min(bytes.len() as u64) as usize
            });
            for part in bytes[..limit].split_inclusive(|b| *b == b'\n') {
                lineage.tail.extend_from_slice(part);
                lineage.through += part.len() as u64;
                let cut = cuts.first() == Some(&lineage.through);
                if cut || part.last() == Some(&b'\n') {
                    let start = lineage.through - lineage.tail.len() as u64;
                    lineage.finish_row(*provider, start);
                }
                if cut {
                    *cuts = &cuts[1..];
                }
            }
            bytes = &bytes[limit..];
        }
    }
}

pub(super) fn verified(
    provider: ShadowProvider,
    parent: &SourceId,
    through: u64,
    hash: &str,
    cuts: &[u64],
) -> Option<Lineage> {
    if through > LINEAGE_SCAN_CAP_BYTES {
        return None;
    }
    let prefix = Prefix(provider, Lineage::default(), cuts);
    SourceCapture::reopen_with_prefix(parent.clone(), through, hash, prefix)
        .ok()
        .map(|(_, prefix)| prefix.1)
}

pub(super) fn verified_spool(
    store: &mut ChannelStore,
    provider: ShadowProvider,
    parent: &SourceId,
    through: u64,
    hash: &str,
    cuts: &[u64],
) -> Option<Lineage> {
    if through > LINEAGE_SCAN_CAP_BYTES
        || cuts.iter().any(|cut| *cut == 0 || *cut > through)
        || !cuts.windows(2).all(|pair| pair[0] < pair[1])
        || store
            .ledger()
            .gc_through(parent)
            .is_some_and(|from| from != 0)
        || store
            .init()
            .sources
            .iter()
            .any(|init| init.source_id == *parent && init.delivery_start > 0)
    {
        return None;
    }
    let mut prefix = Prefix(provider, Lineage::default(), cuts);
    let mut digest = Sha256::new();
    let mut valid = true;
    store
        .for_each_frame(parent, |frame, _| {
            if frame.start() >= through || !valid {
                return;
            }
            let SpoolFrame::Record(record) = frame else {
                valid = false;
                return;
            };
            let physical = record.physical();
            if record.start != prefix.1.through
                || record.end > through
                || record.end.checked_sub(record.start)
                    != Some(record.line.len() as u64 + u64::from(!physical))
            {
                valid = false;
                return;
            }
            digest.update(&record.line);
            prefix.prefix_bytes(&record.line);
            if !physical {
                digest.update(b"\n");
                prefix.prefix_bytes(b"\n");
            }
        })
        .ok()?;
    if !valid || prefix.1.through != through || hex::encode(digest.finalize()) != hash {
        return None;
    }
    prefix.1.spool_proof = Some((hash.into(), cuts.to_vec()));
    Some(prefix.1)
}

impl Lineage {
    pub(super) fn matches_spool(&self, through: u64, hash: &str, cuts: &[u64]) -> bool {
        self.through == through
            && self
                .spool_proof
                .as_ref()
                .is_some_and(|(held, saved)| held == hash && saved.as_slice() == cuts)
    }
}

/// Brings `cached` to the parent's consumed bytes `0..through`, checking the parent path's
/// identity and length on every call, so a cached set is never used for a file that is gone.
pub(super) fn sync(
    cached: Option<Lineage>,
    provider: ShadowProvider,
    parent: &SourceId,
    through: u64,
) -> Option<Lineage> {
    let readable = |file: &File| {
        let meta = file.metadata().ok()?;
        // A renumbered parent was proven by its own reopen.
        let ok = file_match(parent, file_identity(&meta)) != FileMatch::Other
            && meta.len() >= through
            && through <= LINEAGE_SCAN_CAP_BYTES;
        ok.then_some(())
    };
    let mut file = File::open(&parent.path).ok()?;
    readable(&file)?;
    let mut lineage = match cached.filter(|lineage| lineage.spool_proof.is_none()) {
        Some(lineage) if lineage.through <= through => lineage,
        _ => Lineage::default(),
    };
    let want = through - lineage.through;
    if want > 0 {
        file.seek(SeekFrom::Start(lineage.through)).ok()?;
        lineage.read_to(provider, BufReader::new(file.take(want)))?;
        if lineage.through != through {
            return None;
        }
    }
    Some(lineage)
}

/// Compare interpretation and raw native content; transport/session metadata is not body identity.
fn native_digest(value: &Value) -> Option<[u8; 32]> {
    let mut native = if value["type"] == "system" && value["subtype"] == "away_summary" {
        serde_json::json!([value["type"], value["subtype"], value["content"]])
    } else {
        let message = &value["message"];
        serde_json::json!([
            value["type"],
            value["subtype"],
            value["isMeta"],
            value["isApiErrorMessage"],
            value["apiBlockIndex"],
            message["role"],
            message["content"],
            message["model"].as_str() == Some("<synthetic>")
        ])
    };
    native.sort_all_objects();
    // JSON value equality treats the two signed float zeros as equal.
    normalize_zero(&mut native, &serde_json::Number::from_f64(0.0)?);
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, &native).ok()?;
    Some(hasher.finalize().into())
}

fn normalize_zero(value: &mut Value, zero: &serde_json::Number) {
    match value {
        Value::Number(number) if number == zero => *number = zero.clone(),
        Value::Array(items) => items.iter_mut().for_each(|item| normalize_zero(item, zero)),
        Value::Object(items) => items
            .values_mut()
            .for_each(|item| normalize_zero(item, zero)),
        _ => {}
    }
}

#[cfg(all(test, unix))]
#[path = "fork_lineage_tests.rs"]
mod tests;
