//! The verified collector through the real `Sources` resume, follow and capture paths.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use tokio::sync::watch;

use super::test_support::{
    Bindings, CHANNEL, Port, Writer, append, body, event, header, opened, owed_writer, payload,
    span, switched_on,
};
use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::codex_provenance::{CODEX_PROVENANCE_FILE, CodexProvenance};
use crate::services::tui_o::store::rotation::{BOUNDARY_FILE, Boundary};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::store::{OStore, STORE_DIR_NAME};
use crate::services::tui_o::writer::WriterAlarm;
use crate::services::tui_o::writer::actor::{POLL_INTERVAL, run_channel};
use crate::services::tui_o::writer::binding::BindingCause;
use crate::services::tui_o::writer::pieces::UnitDeriver;
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::{
    CodexEpisodeDeny, CodexEpisodeSpan,
};

/// One actor's Codex sources and deriver, owing into the verified collector.
pub(crate) struct Collector {
    sources: Sources<Bindings>,
    deriver: UnitDeriver,
    pub log: OwedLog,
}

impl Collector {
    pub(crate) fn resumed(
        writer: &mut Writer,
        bindings: &Arc<Bindings>,
    ) -> Result<Self, WriterAlarm> {
        let (channel, codex) = (writer.channel(), ShadowProvider::Codex);
        let mut collector = Self {
            sources: Sources::new(channel, codex, Arc::clone(bindings)),
            deriver: UnitDeriver::new(channel, codex),
            log: OwedLog::new(channel, codex),
        };
        let (deriver, log) = (&mut collector.deriver, &mut collector.log);
        collector.sources.resume(writer, deriver, log)?;
        Ok(collector)
    }

    /// One actor read pass: binds past the checkpoint, then capture.
    fn read(&mut self, writer: &mut Writer) -> Result<(), WriterAlarm> {
        self.sources.follow(writer)?;
        (self.sources).capture(writer, &mut self.deriver, &mut self.log)
    }
}

/// A step the contract requires to complete without a writer halt.
pub(crate) fn kept<T>(result: Result<T, WriterAlarm>, step: &str) -> T {
    result.unwrap_or_else(|alarm| panic!("{step} halted the writer: {alarm:?}"))
}

fn transcript(beside: &Path, name: &str, session: &str, lines: &[String]) -> SourceId {
    let path = beside.with_file_name(name);
    std::fs::write(
        &path,
        [header(session)]
            .iter()
            .chain(lines)
            .cloned()
            .collect::<String>(),
    )
    .unwrap();
    source_id_for(session, &path).unwrap()
}

/// A Codex channel switched over `a.jsonl` after its session header, and no sidecar.
fn switched() -> (tempfile::TempDir, OStore, SourceId) {
    switched_on(CHANNEL)
}

fn channel_file_on(runtime: &tempfile::TempDir, channel: u64, file: &str) -> PathBuf {
    let dir = runtime.path().join(STORE_DIR_NAME);
    dir.join(channel.to_string()).join(file)
}

fn present(store: &ChannelStore) -> CodexProvenance {
    match store.codex_provenance() {
        Sidecar::Present(read) => read.raw().clone(),
        other => panic!("sidecar not present: {other:?}"),
    }
}

/// A unit read again from a second source derives nothing there, yet both sources stay
/// associated with its key.
#[test]
fn a_repeated_unit_keeps_every_source_it_was_owed_from() {
    let (_runtime, store, a) = switched();
    let lines = [body("shared", "same reply")];
    append(&a.path, &lines);
    let b = transcript(&a.path, "b.jsonl", "s2", &lines);
    let mut channel = opened(&store);
    channel.attach_source(&b).unwrap();
    for source in [&a, &b] {
        let through = channel.cursor(source).unwrap().captured_through;
        let mut capture = crate::services::tui_o::shadow::capture::SourceCapture::reopen(
            source.clone(),
            through,
            &channel.cursor(source).unwrap().prefix_hash,
        )
        .unwrap();
        let crate::services::tui_o::shadow::CaptureOutcome::Batch(batch) =
            crate::services::tui_o::shadow::CaptureSource::poll(&mut capture, 1 << 20)
        else {
            panic!("capture failed")
        };
        channel
            .append_spool(&batch, &capture.prefix_hash())
            .unwrap();
    }
    let (mut writer, _) = owed_writer(channel);
    let collector = kept(Collector::resumed(&mut writer, &Bindings::new()), "resume");
    assert_eq!(
        collector.log.work.len(),
        1,
        "the repeat derives no second piece"
    );
    let [(key, sources)] = collector.log.associations.iter().collect::<Vec<_>>()[..] else {
        panic!("one unit key expected")
    };
    assert_eq!(key.native_key, "shared");
    let mut named: Vec<_> = sources
        .iter()
        .map(|(source, _)| source_key(source))
        .collect();
    named.sort();
    let mut expected = vec![source_key(&a), source_key(&b)];
    expected.sort();
    assert_eq!(named, expected, "a derive-0 repeat lost its source");
}

#[path = "verified_delivery_tests.rs"]
pub(crate) mod verified;
