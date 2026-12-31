use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
use crate::domain::human_input::native_source::Ticket;
use crate::services::chat::SharedData;
use crate::services::chat::recovery::host_reconcile::claude_row;
use crate::services::chat::session_termination::{ExecutionEnd, execution_end};
use crate::services::tui_input::human_frame::history::v2::Source;
use crate::services::tui_o::shadow::capture::{Fingerprint, MAX_PARTIAL_BYTES, SourceCapture};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId, SourceRange};
use crate::services::tui_o::writer::input_facts::native::terminal::{RawWitness, Tail, raw_closer};
use crate::services::tui_o::writer::input_facts::native::{Observation, Projection};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub(crate) fn source_id(source: &Source) -> SourceId {
    SourceId {
        session_id: source.session_id.clone(),
        path: source.transcript.clone(),
        dev: source.file[0],
        ino: source.file[1],
    }
}

pub(crate) fn ended_rows(
    ticket: &Ticket,
    binding_seq: u64,
    generation: u64,
) -> Option<(Projection, Observation, NoticeOrigin)> {
    let source = ticket.source.as_ref()?;
    let binding = SourceBinding {
        channel_id: ticket.channel_id,
        provider: ShadowProvider::parse(&source.provider)?,
        source: source_id(source),
    };
    let end = std::fs::metadata(&source.transcript).ok()?.len();
    let prefix = SourceCapture::open(source_id(source), end).ok()?;
    let (_, read) = Projection::reopen(binding.clone(), end, &prefix.prefix_hash()).ok()?;
    let origin = NoticeOrigin {
        record: SourceRange {
            source: source_id(source),
            start: 0,
            end,
        },
        logical_session: ticket.key.owner()?.into(),
        binding_seq,
        execution_nonce: ticket.key.execution_nonce()?.into(),
    };
    let seen = Observation {
        binding,
        generation,
        binding_seq,
        revision: 0,
        through: end,
        registrations_fingerprint: String::new(),
        devices: Vec::new(),
        terminal: None,
        evidence: Vec::new(),
        running: Vec::new(),
        receipts: Vec::new(),
    };
    Some((read.ok()?, seen, origin))
}

pub(crate) fn input_seen(source: Option<Source>, hash: &str, answered: bool) -> Option<bool> {
    use crate::services::tui_input::human_frame::history;
    use crate::services::tui_o::shadow::{
        CaptureOutcome, CaptureSource, MAX_READ_BYTES,
        UnitKind::{Body, Tool},
        identity::{RecordFact::*, classify},
    };
    use crate::services::tui_o::writer::input_facts::native::{self, QueueRecord};
    let source = source?;
    let mut capture = SourceCapture::open(source_id(&source), source.offset).ok()?;
    let end = capture.file_len().ok()?;
    let provider = ShadowProvider::parse(&source.provider)?;
    let (mut found, mut output) = (false, false);
    let mut codex_started = false;
    while capture.read_through() < end {
        let before = capture.read_through();
        let records = match capture.poll(MAX_READ_BYTES) {
            CaptureOutcome::Batch(b) if capture.read_through() > before => b.records,
            _ => return None,
        };
        for row in records {
            let value: serde_json::Value = serde_json::from_slice(&row.line).ok()?;
            if provider == ShadowProvider::Claude
                && value
                    .get("sessionId")
                    .is_some_and(|s| s != source.session_id.as_str())
            {
                return None;
            }
            if !answered && provider == ShadowProvider::Codex && !found && !codex_started {
                codex_started = classify(provider, &value)
                    .iter()
                    .any(|fact| matches!(fact, TurnStart(_)));
            }
            let input = match native::classify(&value) {
                Some(QueueRecord::Absorbed(body) | QueueRecord::Prompt(body)) => Some(body),
                Some(QueueRecord::Delivered(body)) if !answered => Some(body),
                Some(QueueRecord::Enqueue(_)) if answered => None,
                Some(QueueRecord::Withdraw(_)) => None,
                _ => native::receipt_input(&value),
            };
            found |= input.is_some_and(|body| {
                let frame = history::transcript_frame(&source.provider, &body);
                history::receipt_hashes(&frame, str::trim)
                    .iter()
                    .any(|h| h == hash)
            });
            let model = |fact| {
                matches!(
                    fact,
                    Assistant | Announced(..) | Blocked(_) | Unit(_, Body | Tool, _)
                )
            };
            let reasoning = matches!(
                value["payload"]["type"].as_str(),
                Some("reasoning" | "agent_reasoning" | "agent_message")
            );
            output |= found && (reasoning || classify(provider, &value).into_iter().any(model));
        }
    }
    capture.verify_eof(end, &capture.prefix_hash()).ok()?;
    if !found && codex_started {
        return None;
    }
    Some(if answered { output } else { found })
}

pub(in crate::services::chat::finish) fn stamp(
    source: &Source,
    file: &std::fs::File,
) -> Result<Fingerprint, String> {
    let path = Fingerprint::path(&source_id(source)).map_err(|(_, detail)| detail)?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let open = Fingerprint::of(&meta).map_err(|e| e.to_string())?;
    if (path.dev, path.ino) != (open.dev, open.ino) {
        return Err("native tail path names another file".into());
    }
    Ok(open)
}

pub(in crate::services::chat::finish) fn still_holds(
    source: &Source,
    file: &File,
    before: &Fingerprint,
) -> Result<bool, String> {
    #[cfg(any(test, feature = "test-support"))]
    read_probe::after_read(&[]).map_err(|e| e.to_string())?;
    let now = stamp(source, file)?;
    Ok(now == *before || now.len > before.len)
}

fn read_tail(source: &Source, tail: &Tail) -> Result<(Vec<u8>, std::fs::File), String> {
    let mut file = File::open(&source.transcript).map_err(|e| e.to_string())?;
    let before = stamp(source, &file)?;
    let want = before.len.saturating_sub(tail.through);
    if before != tail.fingerprint || want == 0 || want > MAX_PARTIAL_BYTES as u64 {
        return Err("native tail differs from the capture".into());
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(tail.through))
        .map_err(|e| e.to_string())?;
    (&file)
        .take(want + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    #[cfg(any(test, feature = "test-support"))]
    read_probe::after_read(&bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 != want
        || blake3::hash(&bytes).to_hex().as_str() != tail.digest
        || stamp(source, &file)? != before
    {
        return Err("native tail changed during its read".into());
    }
    Ok((bytes, file))
}

#[cfg(any(test, feature = "test-support"))]
#[path = "native_read_hook_test_support.rs"]
pub mod read_probe;

async fn ended(
    shared: &SharedData,
    channel: u64,
    target: &serde_json::Value,
) -> Result<(), String> {
    let unconfirmed = || "native execution end unconfirmed".to_string();
    let pool = shared.pg_pool.as_ref().ok_or_else(unconfirmed)?;
    let lookup = claude_row(pool, &shared.token_hash, channel).await;
    let HostedLookup::Found(found) = lookup else {
        return Err(unconfirmed());
    };
    let HostedRecord::Known(record) = found.record else {
        return Err(unconfirmed());
    };
    record.location.as_ref().ok_or_else(unconfirmed)?;
    if !record.holds_target(target) || record.owner.provider != "claude" {
        return Err("native terminal execution superseded".into());
    }
    match execution_end(*record).await {
        ExecutionEnd::Ended => Ok(()),
        _ => Err(unconfirmed()),
    }
}

pub(in crate::services::chat::finish) async fn exact_tail(
    shared: &SharedData,
    observed: &Observation,
    source: &Source,
    tail: Tail,
    execution_nonce: String,
) -> Result<RawWitness, String> {
    let (bytes, file) = read_tail(source, &tail)?;
    let aborted = raw_closer(&observed.binding, &bytes)?;
    ended(shared, observed.binding.channel_id, &source.target.value()).await?;
    if stamp(source, &file)? != tail.fingerprint {
        return Err("native tail changed after its execution ended".into());
    }
    Ok(RawWitness {
        version: 1,
        tail,
        aborted,
        execution_nonce,
        registrations_fingerprint: observed.registrations_fingerprint.clone(),
    })
}
