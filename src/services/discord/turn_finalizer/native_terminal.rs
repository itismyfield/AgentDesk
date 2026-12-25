//! The domain half of a raw EOF proof: exact custody and lineage, one bounded tail read, and the
//! execution's own end. It only reads; nothing here closes, retires or deletes.
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
use crate::services::discord::SharedData;
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
use crate::services::discord::recovery_engine::host_reconcile::claude_row;
use crate::services::tui_input::human_frame::history::v2::Source;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::{Fingerprint, MAX_PARTIAL_BYTES};
use crate::services::tui_o::writer::input_facts::native::Observation;
use crate::services::tui_o::writer::input_facts::native::terminal::{RawWitness, Tail, raw_closer};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Take};

/// The opened file's stamp, only while the source path still names that same file.
pub(in crate::services::discord::turn_finalizer) fn stamp(
    source: &Source,
    file: &std::fs::File,
) -> Result<Fingerprint, String> {
    let id = SourceId {
        session_id: source.session_id.clone(),
        path: source.transcript.clone(),
        dev: source.file[0],
        ino: source.file[1],
    };
    let path = Fingerprint::path(&id).map_err(|(_, detail)| detail)?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let open = Fingerprint::of(&meta).map_err(|e| e.to_string())?;
    if (path.dev, path.ino) != (open.dev, open.ino) {
        return Err("native tail path names another file".into());
    }
    Ok(open)
}

pub(in crate::services::discord::turn_finalizer) fn still_holds(
    source: &Source,
    file: &File,
    before: &Fingerprint,
) -> Result<bool, String> {
    #[cfg(any(test, feature = "test-support"))]
    read_probe::after_read(&[]).map_err(|e| e.to_string())?;
    let now = stamp(source, file)?;
    Ok(now == *before || now.len > before.len)
}

/// Reads exactly `through..EOF` once; a stamp or byte that differs from the capture discards it.
fn read_tail(source: &Source, tail: &Tail) -> Result<(Vec<u8>, std::fs::File), String> {
    read_tail_with(source, tail, |reader, bytes| {
        let count = reader.read_to_end(bytes)?;
        #[cfg(any(test, feature = "test-support"))]
        read_probe::after_read(bytes)?;
        Ok(count)
    })
}

#[cfg(any(test, feature = "test-support"))]
#[path = "native_read_hook_test_support.rs"]
pub mod read_probe;

pub(in crate::services::discord::turn_finalizer) fn read_tail_with(
    source: &Source,
    tail: &Tail,
    read: impl FnOnce(&mut Take<&File>, &mut Vec<u8>) -> io::Result<usize>,
) -> Result<(Vec<u8>, File), String> {
    let mut file = File::open(&source.transcript).map_err(|e| e.to_string())?;
    let before = stamp(source, &file)?;
    let want = before.len.saturating_sub(tail.through);
    if before != tail.fingerprint || want == 0 || want > MAX_PARTIAL_BYTES as u64 {
        return Err("native tail differs from the capture".into());
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(tail.through))
        .map_err(|e| e.to_string())?;
    read(&mut (&file).take(want + 1), &mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 != want
        || blake3::hash(&bytes).to_hex().as_str() != tail.digest
        || stamp(source, &file)? != before
    {
        return Err("native tail changed during its read".into());
    }
    Ok((bytes, file))
}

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
    let at = record.location.as_ref().ok_or_else(unconfirmed)?;
    if target["execution_nonce"] != record.execution_nonce
        || target["owner"] != record.owner.logical_key
        || target["root"] != at.socket_addr
        || at.host != "herdr"
        || record.owner.provider != "claude"
    {
        return Err("native terminal execution superseded".into());
    }
    let host = crate::services::session_host::herdr_endpoints()
        .target(&record)
        .ok_or_else(unconfirmed)?;
    match execution_end(host, *record).await {
        ExecutionEnd::Ended => Ok(()),
        _ => Err(unconfirmed()),
    }
}

pub(in crate::services::discord::turn_finalizer) async fn exact_tail(
    shared: &SharedData,
    observed: &Observation,
    source: &Source,
    tail: Tail,
    execution_nonce: String,
) -> Result<RawWitness, String> {
    let (bytes, file) = read_tail(source, &tail)?;
    let aborted = raw_closer(&observed.binding, &bytes)?;
    ended(shared, observed.binding.channel_id, &source.target).await?;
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
