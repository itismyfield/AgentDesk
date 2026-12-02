#[path = "tool_card_provenance_tests.rs"]
mod tool_card_provenance;

use super::super::test_support::{Gate, turn};
use super::*;
use crate::services::provider::CancelToken;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::owed::deliver_owed;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission::issue_for_tests;
use adk_test_support::test_support::wait::{WAIT_CAP, join_within, recv_within};
use std::sync::Mutex;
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

    fn queued(&self) -> Vec<&str> {
        self.collector.log.work.iter().map(payload).collect()
    }
}

/// P2-A: a cancellation before the exact check leaves no `Prepared`, POST or serial, and neither
/// that retry nor an independent next episode halts the writer.
#[tokio::test(start_paused = true)]
async fn a_cancel_before_the_exact_check_leaves_no_prepared_post_or_serial_and_never_halts() {
    let mut verified = Verified::new(584_611, true);
    let token = verified.turn(1, &["one"], true).unwrap();
    verified.read();
    let serial = verified.writer.store().ledger().next_serial();
    token.publish_cancel("user stop");
    for _ in 0..2 {
        verified.deliver().await;
        let ledger = verified.writer.store().ledger();
        assert_eq!(ledger.next_serial(), serial, "a Prepared was appended");
        assert!(ledger.unresolved().is_none() && ledger.violation().is_none());
        assert!(verified.port.posts().is_empty());
        assert!(!verified.writer.is_stopped());
        assert_eq!(verified.queued(), ["one"], "withheld work stays owed");
    }
    verified.turn(2, &["two"], true);
    verified.read();
    verified.deliver().await;
    assert_eq!(verified.port.posts(), ["two"]);
    assert!(!verified.writer.is_stopped());
    assert_eq!(verified.queued(), ["one"]);
}

/// P2-A: a cancellation published during the first poll waits for the record lock, so the POST
/// started under the permit settles as Posted.
#[tokio::test(start_paused = true)]
async fn a_cancel_during_the_first_poll_waits_and_the_piece_settles_as_posted() {
    let mut verified = Verified::new(584_612, true);
    let token = verified.turn(1, &["one"], true).unwrap();
    verified.read();
    let canceller = Arc::new(Mutex::new(None));
    let raced = Arc::new(Mutex::new(None));
    let (hook_token, hook_canceller, hook_raced) = (
        Arc::clone(&token),
        Arc::clone(&canceller),
        Arc::clone(&raced),
    );
    *verified.port.on_post.lock().unwrap() = Some(Box::new(move || {
        let (trying, tried) = std::sync::mpsc::channel();
        let token = Arc::clone(&hook_token);
        let cancel = std::thread::spawn(move || {
            trying.send(()).unwrap();
            token.publish_cancel("user stop");
        });
        recv_within(&tried, WAIT_CAP);
        std::thread::sleep(std::time::Duration::from_millis(50));
        *hook_raced.lock().unwrap() = Some(hook_token.cancelled.load(Ordering::Acquire));
        *hook_canceller.lock().unwrap() = Some(cancel);
    }));
    verified.deliver().await;
    let cancel = canceller.lock().unwrap().take().unwrap();
    join_within(cancel, WAIT_CAP);
    assert_eq!(
        *raced.lock().unwrap(),
        Some(false),
        "the cancel landed inside the first poll"
    );
    assert_eq!(verified.port.posts(), ["one"]);
    let ledger = verified.writer.store().ledger();
    assert!(matches!(
        ledger.piece(0).unwrap().outcome,
        Some(PieceOutcome::Posted(_))
    ));
    assert!(verified.queued().is_empty() && token.cancelled.load(Ordering::Acquire));
}

#[path = "tool_card_codex_tests.rs"]
mod tool_cards;
#[path = "turn_summary_codex_verified_tests.rs"]
mod turn_summaries;
