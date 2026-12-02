#[path = "tool_card_provenance_tests.rs"]
mod tool_card_provenance;

use super::super::test_support::{Gate, turn};
use super::*;
use crate::services::provider::CancelToken;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::writer::owed::deliver_owed;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission::issue_for_tests;
use std::sync::atomic::Ordering;

/// A switched-over Codex channel with an empty sidecar and its sources resumed.
struct Verified {
    _gate: Gate,
    _runtime: tempfile::TempDir,
    a: SourceId,
    writer: Writer,
    port: Arc<Port>,
    collector: Collector,
}

impl Verified {
    fn new(channel: u64, ready: bool) -> Self {
        let gate = Gate::open(channel, ready);
        let (runtime, store, a) = switched_on(channel);
        let (mut writer, port) = owed_writer(opened(&store));
        writer.store().init_codex_provenance().unwrap();
        let bindings = Bindings::on(channel);
        bindings.bind(None, &a, BindingCause::Startup);
        let collector = kept(Collector::resumed(&mut writer, &bindings), "resume");
        Self {
            _gate: gate,
            _runtime: runtime,
            a,
            writer,
            port,
            collector,
        }
    }

    fn turn(&mut self, message: u64, bodies: &[&str], permit: bool) -> Option<Arc<CancelToken>> {
        turn(
            self.writer.store(),
            &self.a.clone(),
            message,
            bodies,
            permit,
        )
        .1
    }

    fn read(&mut self) {
        kept(self.collector.read(&mut self.writer), "capture");
    }

    async fn deliver(&mut self) {
        deliver_owed(&mut self.writer, &mut self.collector.log, |_, _| ()).await;
    }
}
