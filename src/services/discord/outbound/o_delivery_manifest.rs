//! Immutable source-to-body manifests. A query never borrows the current inflight row.

use crate::services::tui_o::shadow::identity::UnitContent::{Payload, Progress, Thinking};
use crate::services::tui_o::writer::reply_anchor::ReplyRef;
use crate::services::{
    provider::ProviderKind,
    tui_o::{
        shadow::identity::{self, RecordFact},
        shadow::{self, CapturedRecord, ShadowProvider, SourceId, UnitKey, UnitKind},
        shadow::{THINKING_LABEL, capture::FileMatch},
        store::{delivery_evidence, spool},
        writer::pieces::{Derived, UnitDeriver},
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};
use tokio::time::Instant;

pub(super) const BODY_CAP: usize = 1024 * 1024;
const NATIVE_PIECE_CAP: usize = 256;
const SOURCE_CAP: usize = 2 * 1024 * 1024;
pub(super) const PREFIX_CAP: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    pub key: UnitKey,
    pub index: u32,
    pub payload: String,
    pub body_end: usize,
    #[serde(default)]
    pub thinking_label: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub source: SourceId,
    pub range: (u64, u64),
    pub prefix: String,
    pub body: String,
    pub pieces: Vec<Piece>,
    /// Older v10 manifests could store pieces from several versions.
    #[serde(default)]
    pub(super) single_layout: bool,
    pub completed: bool,
    pub input: Option<String>,
}

pub(in crate::services::discord) struct Query<'a> {
    pub provider: &'a ProviderKind,
    pub channel: u64,
    pub path: &'a Path,
    pub file: (u64, u64),
    pub range: (u64, u64),
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn provider(kind: &ProviderKind) -> Option<ShadowProvider> {
    match kind {
        ProviderKind::Claude => Some(ShadowProvider::Claude),
        ProviderKind::Codex => Some(ShadowProvider::Codex),
        _ => None,
    }
}

pub(super) fn build(root: &Path, query: Query<'_>, deadline: Instant) -> Option<Manifest> {
    build_with_fallback(root, query, Some(shadow::IDENTITY_VERSION), deadline)
}

pub(super) fn build_from_spool(
    root: &Path,
    query: Query<'_>,
    deadline: Instant,
) -> Option<Manifest> {
    build_with_fallback(root, query, None, deadline)
}

fn build_with_fallback(
    root: &Path,
    query: Query<'_>,
    unspooled_version: Option<u32>,
    deadline: Instant,
) -> Option<Manifest> {
    let (cursor, version) = delivery_evidence::source_for_turn(
        root,
        query.channel,
        query.path,
        query.file,
        query.range,
        unspooled_version,
        deadline,
    )?;
    build_for_source(query, cursor, version, deadline)
}

fn build_for_source(
    query: Query<'_>,
    cursor: spool::Cursor,
    version: u32,
    deadline: Instant,
) -> Option<Manifest> {
    let prefix_limit = PREFIX_CAP as u64;
    let (start, end) = query.range;
    if start >= end || end - start > SOURCE_CAP as u64 {
        return None;
    }
    let mut file = File::open(query.path).ok()?;
    // A reboot may renumber the volume's dev; the stored source's path and inode still name the
    // file, and the cursor's prefix hash below proves its bytes.
    let opened = shadow::capture::file_identity(&shadow::capture::stat::file(&file).ok()?);
    if shadow::capture::file_match(&cursor.source, opened) == FileMatch::Other {
        return None;
    }
    let selection_start = start.saturating_sub(1);
    let mut bytes = Vec::new();
    let mut digest = Sha256::new();
    let mut chunk = [0; 8192];
    let mut position = 0_u64;
    while position < cursor.captured_through {
        if Instant::now() >= deadline || position >= prefix_limit {
            return None;
        }
        let remaining = (cursor.captured_through - position)
            .min(chunk.len() as u64)
            .min(prefix_limit - position);
        let read = file.read(&mut chunk[..remaining as usize]).ok()?;
        if read == 0 {
            return None;
        }
        digest.update(&chunk[..read]);
        let from = selection_start.max(position);
        let through = end.min(position + read as u64);
        if from < through {
            bytes.extend_from_slice(
                &chunk[(from - position) as usize..(through - position) as usize],
            );
        }
        position += read as u64;
    }
    if hex::encode(digest.finalize()) != cursor.prefix_hash || Instant::now() >= deadline {
        return None;
    }
    position = position.max(selection_start);
    file.seek(SeekFrom::Start(position)).ok()?;
    while position < end {
        if Instant::now() >= deadline {
            return None;
        }
        let remaining = (end - position).min(chunk.len() as u64);
        let read = file.read(&mut chunk[..remaining as usize]).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
        position += read as u64;
    }
    if shadow::capture::file_identity(&shadow::capture::stat::file(&file).ok()?) != opened
        || Instant::now() >= deadline
    {
        return None;
    }
    let selected = if start > 0 {
        if bytes.first() != Some(&b'\n') {
            return None;
        }
        bytes.get(1..)?
    } else {
        bytes.as_slice()
    };
    if selected.last() != Some(&b'\n') {
        return None;
    }
    derive_lines(
        query,
        cursor.source,
        version,
        cursor.prefix_hash,
        selected,
        deadline,
    )
}

fn derive_lines(
    query: Query<'_>,
    source: SourceId,
    version: u32,
    prefix: String,
    selected: &[u8],
    deadline: Instant,
) -> Option<Manifest> {
    let interrupted = |value: &serde_json::Value| {
        value["type"] == "user"
            || value["is_error"] == true
            || value["subtype"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("error"))
    };
    let provider = provider(query.provider)?;
    let mut deriver = UnitDeriver::new(query.channel, provider);
    let mut manifest = Manifest {
        version,
        source,
        range: query.range,
        prefix,
        body: String::new(),
        pieces: Vec::new(),
        single_layout: true,
        completed: false,
        input: None,
    };
    let mut offset = query.range.0;
    let mut saw_body = false;
    let mut unit_spans = HashMap::new();
    let mut consumed = HashMap::new();
    for line in selected.split_inclusive(|byte| *byte == b'\n') {
        if Instant::now() >= deadline {
            return None;
        }
        let value: serde_json::Value = serde_json::from_slice(line).ok()?;
        if value["type"] == "event_msg" && value["payload"]["type"] == "turn_aborted" {
            return None;
        }
        let facts = identity::classify_with_version(provider, &value, version);
        for fact in &facts {
            match fact {
                RecordFact::TurnStart(_) if saw_body || manifest.input.is_some() => return None,
                RecordFact::Prompt(_, text) => {
                    if saw_body || manifest.input.is_some() {
                        return None;
                    }
                    manifest.input = Some(text.clone());
                }
                RecordFact::Blocked(_) | RecordFact::UnplacedResumeChrome => return None,
                RecordFact::Unit(
                    native,
                    UnitKind::Body,
                    Payload(text) | Progress(text) | Thinking(text),
                ) => {
                    if !manifest.body.is_empty()
                        && super::super::semantic_boundaries::semantic_chunk_separator_needed(
                            &manifest.body,
                            text,
                        )
                    {
                        manifest.body.push_str("\n\n");
                    }
                    let start = manifest.body.len();
                    unit_spans.insert(
                        UnitKey {
                            channel_id: query.channel,
                            provider,
                            native_key: native.clone(),
                            kind: UnitKind::Body,
                        },
                        (start, text.clone()),
                    );
                    manifest.body.push_str(text);
                    saw_body = true;
                }
                _ => {}
            }
        }
        let record = CapturedRecord {
            start: offset,
            end: offset + line.len() as u64,
            line: line[..line.len() - 1].to_vec(),
        };
        for work in deriver.derive_with_version(&record, version) {
            match work {
                Derived::Blocked { .. } => return None,
                Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body => {
                    let (unit_start, text) = unit_spans.get(&piece.unit_key)?;
                    let through = consumed.entry(piece.unit_key.clone()).or_insert(0);
                    let thinking_label = matches!(piece.reply, Some(ReplyRef::Thinking(_, true)));
                    let label = thinking_label.then_some(THINKING_LABEL).unwrap_or("");
                    let payload = piece.payload.strip_prefix(label).unwrap_or(&piece.payload);
                    let end = piece_end(text.trim(), *through, payload)?;
                    *through = end;
                    manifest.pieces.push(Piece {
                        key: piece.unit_key,
                        index: piece.index,
                        payload: piece.payload,
                        body_end: unit_start + text.len() - text.trim_start().len() + end,
                        thinking_label,
                    });
                }
                _ => {}
            }
        }
        let native_complete =
            value["type"] == "event_msg" && value["payload"]["type"] == "task_complete";
        if native_complete
            || crate::services::tui_turn_state::envelope_is_turn_end_terminator(
                query.provider,
                &value,
            )
        {
            manifest.completed = !interrupted(&value) && saw_body;
            if !manifest.completed {
                return None;
            }
        }
        if manifest.body.len() > BODY_CAP || manifest.pieces.len() > NATIVE_PIECE_CAP {
            return None;
        }
        offset = record.end;
        if manifest.completed {
            manifest.range.1 = offset;
            break;
        }
    }
    (!manifest.body.trim().is_empty() && !manifest.pieces.is_empty()).then_some(manifest)
}

/// Recover raw coverage only when the canonical piece consists of that raw prefix and fence
/// wrappers. The split plan still owns payload generation; ambiguous shapes stay unknown.
fn piece_end(text: &str, start: usize, payload: &str) -> Option<usize> {
    let remaining = text.get(start..)?;
    let mut prefixes = vec![0];
    if payload.starts_with("```")
        && let Some(end) = payload.find('\n')
    {
        prefixes.push(end + 1);
    }
    let mut suffixes = vec![0];
    if payload.ends_with("\n```") {
        suffixes.push(4);
    }
    let mut lengths = Vec::new();
    for prefix in prefixes {
        for &suffix in &suffixes {
            if let Some(end) = payload.len().checked_sub(suffix)
                && let Some(raw) = payload.get(prefix..end)
                && !raw.is_empty()
                && remaining.starts_with(raw)
            {
                lengths.push(raw.len());
            }
        }
    }
    let length = lengths.into_iter().max()?;
    let end = start + length;
    Some(end + usize::from(text.get(end..)?.starts_with('\n')))
}
