//! Verified owed delivery through the real writer and actor: exact permits, FIFO holds, kept
//! debt and per-source GC protection, with the readiness gate opened only by the test.
#[path = "tool_card_provenance_tests.rs"]
mod tool_card_provenance;
use super::super::test_support::{Gate, episode_span, len, turn};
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
        deliver_owed(
            &mut self.writer,
            &mut self.collector.log,
            |_| None,
            |_, _| (),
        )
        .await;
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

#[tokio::test]
async fn tool_image_post_open_image_does_not_defer_posted_body_replay() {
    let mut verified = Verified::new(584_627, true);
    verified.turn(1, &["already posted"], false);
    verified.read();
    let Derived::Piece(body) = &verified.collector.log.work[0].derived else {
        panic!("expected a body piece");
    };
    let mut store = opened(&verified.store);
    let image_key = crate::services::tui_o::shadow::UnitKey {
        kind: crate::services::tui_o::shadow::UnitKind::ToolImage,
        native_key: "image:open".into(),
        ..body.unit_key.clone()
    };
    for (serial, unit_key, anchor_id) in [(0, body.unit_key.clone(), 100), (1, image_key, 1000)] {
        store
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                serial,
                unit_key,
                piece_index: 0,
                reply_to: Some(None),
                nonce: None,
                local_retry: None,
                notice_origin: None,
                anchor_id,
                epoch: 1,
                payload: "posted".into(),
            })
            .unwrap();
        if serial == 0 {
            store
                .append_ledger(LedgerEntry::Posted {
                    serial,
                    msg_id: 1000,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
    }
    let summary = verified.collector.log.finish_replay(store.ledger());
    assert!(!summary.deferred);
    assert_eq!(summary.posted, 1);
    assert!(
        verified.collector.log.work.is_empty(),
        "there is no permit for the body on restart"
    );
}

/// A restart log that starts with a backlog-sized queue, as a large replay leaves it.
fn restarted(verified: &mut Verified, channel: u64) -> Collector {
    let bindings = Bindings::on(channel);
    bindings.bind(None, &verified.a, BindingCause::Startup);
    let mut collector = Collector {
        sources: Sources::new(channel, ShadowProvider::Codex, bindings),
        deriver: UnitDeriver::new(channel, ShadowProvider::Codex),
        log: OwedLog::new(channel, ShadowProvider::Codex),
    };
    collector.log.work.reserve(4096);
    let (deriver, log) = (&mut collector.deriver, &mut collector.log);
    kept(
        collector.sources.resume(&mut verified.writer, deriver, log),
        "resume",
    );
    collector
}

#[tokio::test(start_paused = true)]
async fn verified_replay_releases_drained_work_capacity() {
    let channel = 584_691;
    let mut verified = Verified::new(channel, true);
    let _old = verified.turn(1, &["old"], true).unwrap();
    verified.read();
    verified.deliver().await;
    let _fresh = verified.turn(2, &["fresh"], true).unwrap();
    verified.read();
    verified.collector = restarted(&mut verified, channel);
    assert_eq!(verified.queued(), ["fresh"], "posted work was replayed");
    verified.deliver().await;
    assert_eq!(verified.port.posts(), ["old", "fresh"]);
    let work = &verified.collector.log.work;
    assert!(work.is_empty() && work.capacity() <= KEEP_WORK_CAPACITY);
    verified.collector = restarted(&mut verified, channel);
    let work = &verified.collector.log.work;
    assert!(work.is_empty(), "acked work was replayed");
    assert!(work.capacity() <= KEEP_WORK_CAPACITY, "{}", work.capacity());
    verified.deliver().await;
    assert_eq!(verified.port.posts(), ["old", "fresh"]);
}

#[tokio::test(start_paused = true)]
async fn undecided_verified_work_waits_without_holding_a_later_turn() {
    let mut verified = Verified::new(584_692, true);
    let _old = verified.turn(1, &["old"], true).unwrap();
    let _new = verified.turn(2, &["new"], true).unwrap();
    verified.read();
    let Derived::Piece(old) = &verified.collector.log.work[0].derived else {
        panic!("expected a body piece");
    };
    verified.writer.undecided = HashSet::from([old.unit_key.clone()]);
    verified.deliver().await;
    assert_eq!(verified.port.posts(), ["new"]);
    assert_eq!(verified.queued(), ["old"]);
    verified.writer.undecided.clear();
    verified.deliver().await;
    assert_eq!(verified.port.posts(), ["new", "old"]);
    assert!(verified.queued().is_empty());
}
