//! Verified owed delivery through the real writer and actor: exact permits, FIFO holds, kept
//! debt and per-source GC protection, with the readiness gate opened only by the test.
#[path = "tool_card_provenance_tests.rs"]
mod tool_card_provenance;
#[path = "tool_card_codex_tests.rs"]
mod tool_cards;
#[path = "turn_summary_codex_verified_tests.rs"]
mod turn_summaries;
use super::super::test_support::{Gate, episode_span, len, turn};
use super::*;
use crate::services::provider::CancelToken;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::owed::{PROBES, Reevaluation, deliver_owed};
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission::{
    self, issue_for_tests, set_ready_for_tests,
};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

/// A switched-over Codex channel with an empty sidecar and its sources resumed.
struct Verified {
    _gate: Gate,
    _runtime: tempfile::TempDir,
    store: OStore,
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
            store,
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

    fn queued(&self) -> Vec<&str> {
        self.collector.log.work.iter().map(payload).collect()
    }
}

/// Counts the actor's re-post turns; a fresh original may always go.
struct CountTurns(Arc<std::sync::atomic::AtomicUsize>);

impl<W> crate::services::tui_o::repost::runner::RepostHook<W> for CountTurns {
    fn turn<'a>(
        &'a mut self,
        _: &'a mut W,
    ) -> crate::services::tui_o::repost::runner::Turned<'a, ()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn original(
        &mut self,
        _: u64,
        _: crate::services::tui_o::store::ledger::PieceRecord,
    ) -> crate::services::tui_o::repost::runner::Turned<
        '_,
        crate::services::tui_o::repost::admission::OriginalGate,
    > {
        Box::pin(async { crate::services::tui_o::repost::admission::OriginalGate::SendLocal })
    }

    fn receipts(
        &mut self,
    ) -> crate::services::tui_o::repost::runner::Turned<
        '_,
        crate::services::tui_o::repost::projection::ReceiptOverlay,
    > {
        Box::pin(async { crate::services::tui_o::repost::projection::ReceiptOverlay::Disabled })
    }
}

/// Re-post holds no exact permit, so a verified channel's actor never runs its turn; the same
/// actor runs it once the readiness gate is off.
#[tokio::test(start_paused = true)]
async fn a_verified_channel_never_runs_the_permitless_repost_turn() {
    for (channel, ready) in [(584_619, true), (584_620, false)] {
        let _gate = Gate::open(channel, ready);
        let (_runtime, store, a) = switched_on(channel);
        let (writer, _) = owed_writer(opened(&store));
        let turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writer = writer.with_repost(Some(Box::new(CountTurns(Arc::clone(&turns)))));
        let bindings = Bindings::on(channel);
        bindings.bind(None, &a, BindingCause::Startup);
        let (stop, stopped) = watch::channel(false);
        let resumed = watch::channel(false).0;
        let codex = ShadowProvider::Codex;
        let task = tokio::spawn(run_channel(writer, codex, bindings, stopped, resumed));
        tokio::time::sleep(POLL_INTERVAL * 3).await;
        stop.send(true).unwrap();
        task.await.unwrap();
        let ran = turns.load(Ordering::SeqCst);
        assert_eq!(ran == 0, ready, "ready {ready}: {ran} re-post turns");
    }
}
