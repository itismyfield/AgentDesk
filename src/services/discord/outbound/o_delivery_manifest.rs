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
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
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

/// Cover the entire retained slice using the single layout selected from its spool.
pub(in crate::services::discord) fn build_replay(
    query: Query<'_>,
    cursor: spool::Cursor,
    version: u32,
    deadline: Instant,
) -> Option<Manifest> {
    build_for_source(query, cursor, version, deadline, true)
}

/// Frame and fixed guards are read afresh; receipt readback proves the delivered body.
pub(super) fn build_terminal(root: &Path, query: Query<'_>, deadline: Instant) -> Option<Manifest> {
    build_live_terminal(root, query, deadline, false)
}

pub(super) fn build_closed_episode(
    root: &Path,
    query: Query<'_>,
    deadline: Instant,
) -> Option<Manifest> {
    if query.provider != &ProviderKind::Claude {
        return None;
    }
    build_live_terminal(root, query, deadline, true)
}

fn build_live_terminal(
    root: &Path,
    query: Query<'_>,
    deadline: Instant,
    allow_merged_prompts_and_empty: bool,
) -> Option<Manifest> {
    const GUARD: u64 = 4096;
    let (start, end) = query.range;
    if start >= end || Instant::now() >= deadline {
        return None;
    }
    let (cursor, version) = delivery_evidence::source_for_turn(
        root,
        query.channel,
        query.path,
        query.file,
        query.range,
        Some(shadow::IDENTITY_VERSION),
        deadline,
    )?;
    let path = query.path;
    let file_identity = query.file;
    let mut file = File::open(path).ok()?;
    let matches = |meta: std::fs::Metadata| {
        shadow::capture::file_identity(&meta) == file_identity && meta.len() >= end
    };
    if !matches(file.metadata().ok()?) {
        return None;
    }
    let window_start = start.saturating_sub(GUARD);
    let mut digest = Sha256::new();
    digest.update(b"terminal-frame-v1");
    let mut preceding = None;
    for (index, (from, through)) in [(0, start.min(GUARD)), (window_start, end)]
        .into_iter()
        .enumerate()
    {
        digest.update(from.to_le_bytes());
        digest.update(through.to_le_bytes());
        file.seek(SeekFrom::Start(from)).ok()?;
        let mut position = from;
        let guard_end = if index == 1 { start } else { through };
        let mut chunk = [0; 8192];
        while position < guard_end {
            if Instant::now() >= deadline {
                return None;
            }
            let remaining = (guard_end - position).min(chunk.len() as u64);
            let read = file.read(&mut chunk[..remaining as usize]).ok()?;
            if read == 0 {
                return None;
            }
            digest.update(&chunk[..read]);
            if index == 1 {
                preceding = chunk.get(read - 1).copied();
            }
            position += read as u64;
        }
    }
    if start > 0 && preceding != Some(b'\n') {
        return None;
    }
    // Tool output can make a short answer span a large frame; bound each record and the
    // derived body instead of rejecting the whole frame before consulting its receipts.
    let mut reader = BufReader::new((&mut file).take(end - start));
    let mut consumed = 0;
    let lines = std::iter::from_fn(|| {
        if consumed == end - start {
            return None;
        }
        if Instant::now() >= deadline {
            return Some(None);
        }
        let mut line = Vec::new();
        let read = reader
            .by_ref()
            .take(SOURCE_CAP as u64 + 1)
            .read_until(b'\n', &mut line)
            .ok()?;
        if read == 0 || read > SOURCE_CAP || line.last() != Some(&b'\n') {
            return Some(None);
        }
        consumed += read as u64;
        digest.update(&line);
        Some(Some(line))
    });
    let mut plan = derive_lines(
        query,
        cursor.source,
        version,
        String::new(),
        lines,
        deadline,
        (true, allow_merged_prompts_and_empty),
    )?;
    if consumed != end - start
        || !matches(file.metadata().ok()?)
        || !matches(std::fs::metadata(path).ok()?)
        || Instant::now() >= deadline
    {
        return None;
    }
    plan.prefix = format!("terminal-frame-v1:{}", hex::encode(digest.finalize()));
    Some(plan)
}

/// Which producer composed a body, so a re-read joins its records by that producer's rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum BodyProducer {
    /// The watcher joins transcript body units across semantic chunk boundaries.
    Watcher,
    /// The headless bridge joins its producer's `Text` messages around `ToolUse` separators.
    Bridge,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Runs after each record `body_written` reads, so a test can change the file mid-read.
    pub(super) static AFTER_BODY_RECORD: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// One range's body as its producer composed it. The bridge's tool separator form depends on its
/// stream ownership at each `ToolUse`, so both uniform forms are kept and either may match.
struct BodyComposer {
    producer: BodyProducer,
    kind: ShadowProvider,
    stream: crate::services::session_backend::StreamLineState,
    messages: (
        std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
        std::sync::mpsc::Receiver<crate::services::agent_protocol::StreamMessage>,
    ),
    bodies: [String; 2],
}

impl BodyComposer {
    /// Whether the record wrote body text; None when the bridge's reader could not take it.
    fn record(&mut self, line: &[u8], value: &serde_json::Value) -> Option<bool> {
        use crate::services::agent_protocol::StreamMessage;
        use crate::services::discord::turn_bridge::chunk_compose;
        let mut wrote = false;
        if self.producer == BodyProducer::Watcher {
            for fact in identity::classify(self.kind, value) {
                let RecordFact::Unit(
                    _,
                    UnitKind::Body,
                    Payload(text) | Progress(text) | Thinking(text),
                ) = fact
                else {
                    continue;
                };
                let composed = &mut self.bodies[0];
                if !composed.is_empty()
                    && super::super::semantic_boundaries::semantic_chunk_separator_needed(
                        composed, &text,
                    )
                {
                    composed.push_str("\n\n");
                }
                composed.push_str(&text);
                wrote = true;
            }
            return Some(wrote);
        }
        let line = std::str::from_utf8(line).ok()?.trim_end_matches('\n');
        // Bridge reader `read_claude_tui_output_file_until_result_with_harvest` uses this parser.
        crate::services::session_backend::process_claude_transcript_line(
            line,
            &self.messages.0,
            &mut self.stream,
        );
        for message in self.messages.1.try_iter() {
            match message {
                StreamMessage::Text { content } if !content.is_empty() => {
                    for body in &mut self.bodies {
                        chunk_compose::compose_streamed_text_chunk(body, &content);
                    }
                    wrote = true;
                }
                StreamMessage::ToolUse { .. } => {
                    for (body, preserve) in self.bodies.iter_mut().zip([true, false]) {
                        chunk_compose::compose_tool_boundary_separator(body, preserve);
                    }
                }
                _ => {}
            }
        }
        Some(wrote)
    }

    fn composes(&self, body: &str) -> bool {
        match self.producer {
            BodyProducer::Watcher => self.bodies[0] == body,
            BodyProducer::Bridge => self.bodies.iter().any(|composed| composed == body),
        }
    }
}

/// When a range's body was last written, and the file offset where its last body record ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BodyWritten {
    pub(super) at_ms: i64,
    pub(super) records_end: u64,
}

/// When the range's last body record was written and where it ends, only if the whole range,
/// still that file at that path, composes `body` the way `producer` did.
pub(super) fn body_written(
    query: Query<'_>,
    body: &str,
    producer: BodyProducer,
    deadline: Instant,
) -> Option<BodyWritten> {
    let (start, end) = query.range;
    let kind = provider(query.provider)?;
    if start >= end || Instant::now() >= deadline {
        return None;
    }
    let matches = |meta: std::fs::Metadata| {
        shadow::capture::file_identity(&meta) == query.file && meta.len() >= end
    };
    let mut file = File::open(query.path).ok()?;
    if !matches(file.metadata().ok()?) {
        return None;
    }
    if start > 0 {
        let mut preceding = [0];
        file.seek(SeekFrom::Start(start - 1)).ok()?;
        file.read_exact(&mut preceding).ok()?;
        if preceding != [b'\n'] {
            return None;
        }
    }
    let mut composer = BodyComposer {
        producer,
        kind,
        stream: Default::default(),
        messages: std::sync::mpsc::channel(),
        bodies: Default::default(),
    };
    let mut reader = BufReader::new((&mut file).take(end - start));
    let mut line = Vec::new();
    let mut written = None;
    let mut records_end = start;
    let mut consumed = 0;
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        line.clear();
        let read = reader
            .by_ref()
            .take(SOURCE_CAP as u64 + 1)
            .read_until(b'\n', &mut line)
            .ok()?;
        if read == 0 {
            break;
        }
        if read > SOURCE_CAP || line.last() != Some(&b'\n') {
            return None;
        }
        consumed += read as u64;
        let value: serde_json::Value = serde_json::from_slice(&line).ok()?;
        if composer.record(&line, &value)? {
            let at = chrono::DateTime::parse_from_rfc3339(value["timestamp"].as_str()?).ok()?;
            written = written.max(Some(at.timestamp_millis()));
            records_end = start + consumed;
        }
        #[cfg(any(test, feature = "test-support"))]
        AFTER_BODY_RECORD.with(|hook| hook.borrow_mut().as_mut().map(|hook| hook()));
    }
    drop(reader);
    if consumed != end - start
        || !matches(file.metadata().ok()?)
        || !matches(std::fs::metadata(query.path).ok()?)
    {
        return None;
    }
    written
        .filter(|_| composer.composes(body))
        .map(|at_ms| BodyWritten { at_ms, records_end })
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
    build_for_source(query, cursor, version, deadline, false)
}

fn build_for_source(
    query: Query<'_>,
    cursor: spool::Cursor,
    version: u32,
    deadline: Instant,
    through_frame_end: bool,
) -> Option<Manifest> {
    let prefix_limit = PREFIX_CAP as u64;
    let (start, end) = query.range;
    if start >= end || end - start > SOURCE_CAP as u64 {
        return None;
    }
    let mut file = File::open(query.path).ok()?;
    // A reboot may renumber the volume's dev; the stored source's path and inode still name the
    // file, and the cursor's prefix hash below proves its bytes.
    let opened = shadow::capture::file_identity(&file.metadata().ok()?);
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
    if shadow::capture::file_identity(&file.metadata().ok()?) != opened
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
        selected
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| Some(line.to_vec())),
        deadline,
        (through_frame_end, false),
    )
}

fn derive_lines(
    query: Query<'_>,
    source: SourceId,
    version: u32,
    prefix: String,
    lines: impl IntoIterator<Item = Option<Vec<u8>>>,
    deadline: Instant,
    (through_frame_end, allow_merged_prompts_and_empty): (bool, bool),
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
    let mut end_turn = false;
    let mut unit_spans = HashMap::new();
    let mut consumed = HashMap::new();
    for line in lines {
        let line = line?;
        if Instant::now() >= deadline {
            return None;
        }
        let value: serde_json::Value = serde_json::from_slice(&line).ok()?;
        if value["type"] == "event_msg" && value["payload"]["type"] == "turn_aborted" {
            return None;
        }
        let duration = value["type"] == "system" && value["subtype"] == "turn_duration";
        let closed_reply = value["type"] == "assistant"
            && value["message"]["stop_reason"] == "end_turn"
            && !value["message"]["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"));
        let mut facts = identity::classify_with_version(provider, &value, version);
        if allow_merged_prompts_and_empty {
            let tool_image = value["type"] == "user"
                && value["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "tool_result")
                    .flat_map(|block| block["content"].as_array().into_iter().flatten())
                    .any(|part| part["type"] == "image");
            if tool_image
                || manifest.completed && duration
                || value["isApiErrorMessage"] == true
                || value["preventedContinuation"] == true
                || (!duration
                    && value["type"] == "user"
                    && facts.iter().any(|f| matches!(f, RecordFact::Idle(_))))
            {
                return None;
            }
            if closed_reply
                && value["message"]["content"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
            {
                facts = vec![RecordFact::Assistant];
            }
        }
        if manifest.completed {
            // A terminal frame may run past the turn end (turn_duration, attachments, session
            // metadata); it stays provable only while those records carry nothing to deliver.
            if interrupted(&value) || !facts.iter().all(|f| matches!(f, RecordFact::Idle(_))) {
                return None;
            }
            offset += line.len() as u64;
            continue;
        }
        for fact in &facts {
            match fact {
                RecordFact::TurnStart(_)
                    if allow_merged_prompts_and_empty || saw_body || manifest.input.is_some() =>
                {
                    return None;
                }
                RecordFact::Prompt(_, text) => {
                    if !allow_merged_prompts_and_empty && (saw_body || manifest.input.is_some()) {
                        return None;
                    }
                    if manifest.input.is_none() {
                        manifest.input = Some(text.clone());
                    }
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
                Derived::Blocked { .. }
                    if !allow_merged_prompts_and_empty
                        || !closed_reply
                        || !value["message"]["content"]
                            .as_array()
                            .is_some_and(Vec::is_empty) =>
                {
                    return None;
                }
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
                Derived::Piece(piece)
                    if allow_merged_prompts_and_empty
                        && piece.unit_key.kind != UnitKind::InputNotice =>
                {
                    manifest.pieces.push(Piece {
                        key: piece.unit_key,
                        index: piece.index,
                        payload: piece.payload,
                        body_end: manifest.body.len(),
                        thinking_label: false,
                    });
                }
                _ => {}
            }
        }
        if value["type"] == "assistant"
            || facts
                .iter()
                .any(|fact| matches!(fact, RecordFact::Prompt(_, _)))
        {
            end_turn = closed_reply;
        }
        let native_complete =
            value["type"] == "event_msg" && value["payload"]["type"] == "task_complete";
        // A Stop hook can precede late assistant text and injected notifications. Terminal
        // coverage follows the whole frame; input settlement still uses the first boundary.
        let soft_stop = through_frame_end
            && matches!(query.provider, ProviderKind::Claude)
            && value["type"] == "system"
            && matches!(
                value["subtype"].as_str(),
                Some("stop_hook_summary" | "turn_duration")
            );
        let completed = if allow_merged_prompts_and_empty {
            if duration && (!end_turn || value["durationMs"].as_u64().is_none()) {
                return None;
            }
            duration
        } else {
            native_complete
                || (!soft_stop
                    && crate::services::tui_turn_state::envelope_is_turn_end_terminator(
                        query.provider,
                        &value,
                    ))
        };
        if completed {
            manifest.completed =
                !interrupted(&value) && (saw_body || allow_merged_prompts_and_empty);
            if !manifest.completed {
                return None;
            }
        }
        if manifest.body.len() > BODY_CAP || manifest.pieces.len() > NATIVE_PIECE_CAP {
            return None;
        }
        offset = record.end;
        if manifest.completed && !through_frame_end {
            manifest.range.1 = offset;
            break;
        }
    }
    if allow_merged_prompts_and_empty {
        (manifest.completed && !deriver.has_unsealed()).then_some(manifest)
    } else {
        (!manifest.body.trim().is_empty() && !manifest.pieces.is_empty()).then_some(manifest)
    }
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
