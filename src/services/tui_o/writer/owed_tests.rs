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

fn channel_file(runtime: &tempfile::TempDir, file: &str) -> PathBuf {
    channel_file_on(runtime, CHANNEL, file)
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

#[path = "verified_delivery_tests.rs"]
pub(crate) mod verified;
