use crate::services::discord::krx_tui_o_test_host::admission::bind;
use crate::services::tui_input::human_frame::history;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{
    LedgerEntry,
    input_notices::{MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEntry},
};
use crate::services::tui_o::store::{InitSource, Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::actor::*;
use crate::services::tui_o::writer::binding::BindingEvents;
use crate::services::tui_o::writer::deliver::ChannelWriter;
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use crate::services::tui_o::writer::{
    PostOutcome, SeenMessage, binding::ChannelBindingLog, input_notices::Projection,
    pieces::PieceWork,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::{future::Future, io::Write, sync::Mutex};
use tokio::sync::watch;
const CHANNEL: u64 = 7332099;
type Holder = (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>);
#[derive(Default)]
struct Port {
    unreadable: std::sync::atomic::AtomicBool,
    messages: Mutex<Vec<SeenMessage>>,
    posts: Mutex<Vec<String>>,
    /// While the POST with this payload is in flight, another thread takes this session's authority.
    contend: Mutex<Option<(String, String)>>,
    holder: Arc<Mutex<Option<Holder>>>,
}
impl DiscordPort for Port {
    fn bot_id(&self) -> u64 {
        42
    }
    fn post(&self, _: u64, content: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        self.posts.lock().unwrap().push(content.clone());
        let mut h = self.messages.lock().unwrap();
        let m = SeenMessage {
            id: 1000 + h.len() as u64,
            author_id: 42,
            content,
        };
        h.push(m.clone());
        let uncertain = self.unreadable.load(std::sync::atomic::Ordering::SeqCst);
        let contend = (self.contend.lock().unwrap())
            .take_if(|(payload, _)| *payload == m.content)
            .map(|(_, logical)| logical);
        let holder = self.holder.clone();
        async move {
            if let Some(logical) = contend {
                tokio::task::yield_now().await;
                let (held, taken) = std::sync::mpsc::channel();
                let (release, released) = std::sync::mpsc::channel::<()>();
                let thread = std::thread::spawn(move || {
                    crate::services::tmux_common::with_tmux_source_authority(&logical, |_| {
                        held.send(()).unwrap();
                        let _ = released.recv();
                    })
                });
                taken.recv().unwrap();
                *holder.lock().unwrap() = Some((release, thread));
            }
            if uncertain {
                PostOutcome::Uncertain("response lost".into())
            } else {
                PostOutcome::Created(m)
            }
        }
    }
    async fn history_after(&self, _: u64, after: u64) -> Result<Vec<SeenMessage>, String> {
        if self.unreadable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("HTTP 403".into());
        }
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.id > after)
            .cloned()
            .collect())
    }
    async fn message(&self, _: u64, id: u64) -> Result<Option<SeenMessage>, String> {
        if self.unreadable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("HTTP 403".into());
        }
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.id == id)
            .cloned())
    }
}
thread_local! {
    static VISITS: std::cell::Cell<(usize, Option<usize>)> = const { std::cell::Cell::new((0, None)) };
}
struct VisitReset;
impl Drop for VisitReset {
    fn drop(&mut self) {
        VISITS.with(|visits| visits.set((0, None)));
    }
}
struct Lease;
impl DeliveryLease for Lease {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        VISITS.with(|visits| {
            let (count, limit) = visits.get();
            visits.set((count + 1, limit));
            assert!(
                limit.is_none_or(|max| count < max),
                "the pass revisited held notice work beyond its initial length"
            );
        });
        Some(())
    }
}
#[derive(Clone, Default)]
struct Alarms(
    Arc<Mutex<Vec<WriterAlarm>>>,
    Option<Arc<crate::services::tui_o::alarm::AlarmRouter>>,
);
impl AlarmSink for Alarms {
    fn raise(&self, channel: u64, a: WriterAlarm) {
        if let Some(router) = &self.1 {
            router.raise(channel, a.clone());
        }
        self.0.lock().unwrap().push(a)
    }
    fn waiting_cleared(&self, channel: u64) {
        if let Some(router) = &self.1 {
            router.waiting_cleared(channel);
        }
    }
}
type Host = Actor<Port, Lease, Alarms, ChannelBindingLog>;
fn row(id: &str, prompt: &str) -> Vec<u8> {
    let mut b = serde_json::to_vec(
        &serde_json::json!({"type":"user","uuid":id,"message":{"role":"user","content":prompt}}),
    )
    .unwrap();
    b.push(b'\n');
    b
}
fn body(id: &str, text: &str) -> Vec<u8> {
    let mut b=serde_json::to_vec(&serde_json::json!({"type":"assistant","uuid":id,"apiBlockIndex":0,"message":{"id":id,"content":[{"type":"text","text":text}]}})).unwrap();
    b.push(b'\n');
    b
}
fn append(path: &std::path::Path, b: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b)
        .unwrap();
}
fn host(o: &OStore, port: Arc<Port>, alarms: Alarms, cap: u64) -> Host {
    let mut store = o
        .open_channel(&o.read_era().unwrap().unwrap(), CHANNEL)
        .unwrap()
        .unwrap();
    store.set_limits_for_test(1, cap);
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let writer = ChannelWriter::new(store, gate, port, Lease, alarms);
    let bindings = Arc::new(ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude));
    Actor::new_for_test(
        writer,
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
            .with_input_notices_for_test(Projection::for_tests()),
        Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone()),
        bindings,
    )
}
fn resume(actor: &mut Host) {
    futures::FutureExt::now_or_never(actor.refresh_for_test(ShadowProvider::Claude))
        .expect("empty restart history refreshes synchronously")
        .unwrap();
    actor.resume_sources_for_test().unwrap();
    actor.persist_notice_evidence_for_test();
}

const OLD_NOTICE_PAYLOAD: &str = "-# ⌨️ first\n-# \n-# https://example\\.com/a\\_b";

fn rerender_fixture(
    runtime: &std::path::Path,
) -> (
    OStore,
    crate::services::tui_o::store::ledger::input_notices::NoticeEvidence,
    impl Sized,
) {
    let path = runtime.join("native.jsonl");
    let bytes = row("rerender", "first\n\nhttps://example.com/a_b");
    std::fs::write(&path, &bytes).unwrap();
    let source =
        crate::services::tui_o::shadow::binding_reader::source_id_for("native", &path).unwrap();
    let binding = bind(
        runtime,
        CHANNEL,
        &source,
        "rerender-notice-pane",
        "73320000000000000000000000000096",
    );
    let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime)
        .unwrap()
        .unwrap();
    era(&o, &source);
    let mut actor = host(&o, Arc::new(Port::default()), Alarms::default(), u64::MAX);
    let record = crate::services::tui_o::shadow::CapturedRecord {
        start: 0,
        end: bytes.len() as u64,
        line: bytes[..bytes.len() - 1].to_vec(),
    };
    let origin = actor.notice_origin_for_test(&source, &record).unwrap();
    actor.derive_scoped_for_test(
        &record,
        &source,
        crate::services::tui_o::shadow::IDENTITY_VERSION,
        Ok(origin),
        || None,
    );
    let mut pending = actor.take_notice_evidence_for_test();
    assert_eq!(pending.len(), 1);
    let evidence = pending.pop().unwrap();
    assert_ne!(evidence.payload.as_deref(), Some(OLD_NOTICE_PAYLOAD));
    (o, evidence, binding)
}

fn notice_ledger(runtime: &std::path::Path) -> std::path::PathBuf {
    runtime
        .join("o_store")
        .join(CHANNEL.to_string())
        .join("ledger.jsonl")
}

#[test]
fn undelivered_reports_notice_debt_once_across_queue_and_evidence() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let (o, evidence, _binding) = rerender_fixture(runtime.path());
    let mut actor = host(&o, Arc::new(Port::default()), Alarms::default(), u64::MAX);
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::Materialized {
                evidence: Box::new(evidence.clone()),
            }),
        })
        .unwrap();
    let snapshot = actor.undelivered_for_test(1).unwrap();
    assert_eq!((snapshot.owed, snapshot.notice_owed), (1, 1));

    let mut piece = PieceWork {
        output_origin: None,
        unit_key: evidence.unit_key.unwrap(),
        index: 0,
        payload: evidence.payload.unwrap(),
        notice_origin: evidence.origin,
        reply: None,
    };
    actor
        .owed_mut_for_test()
        .push_back(Derived::Piece(piece.clone()));
    let snapshot = actor.undelivered_for_test(2).unwrap();
    assert_eq!(
        (snapshot.owed, snapshot.notice_owed),
        (1, 1),
        "queued evidence must not be counted again as extra notice debt"
    );

    piece.unit_key.native_key = "queued-only-notice".into();
    piece.notice_origin = None;
    actor
        .owed_mut_for_test()
        .push_back(Derived::Piece(piece.clone()));
    let snapshot = actor.undelivered_for_test(3).unwrap();
    assert_eq!((snapshot.owed, snapshot.notice_owed), (2, 2));

    piece.unit_key.kind = crate::services::tui_o::shadow::UnitKind::Body;
    piece.unit_key.native_key = "pending-answer".into();
    actor.owed_mut_for_test().push_back(Derived::Piece(piece));
    let snapshot = actor.undelivered_for_test(4).unwrap();
    assert_eq!(
        (snapshot.owed, snapshot.notice_owed),
        (3, 2),
        "unfinished output remains separate from notice debt"
    );
}


fn era(o: &OStore, source: &crate::services::tui_o::shadow::SourceId) {
    o.begin_fixture_era(&[CHANNEL], chrono::Utc::now(), |channel| {
        Ok(Initialized {
            policy_parent: None,
            channel,
            sources: vec![InitSource {
                source_id: source.clone(),
                delivery_start: 0,
                prefix_hash: hex::encode(Sha256::digest(b"")),
            }],
            initial_anchor: 10,
            build_digest: "fixture".into(),
            at: chrono::Utc::now(),
        })
    })
    .unwrap();
}
fn start_migration(actor: &mut Host) {
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted {
                // Frozen before the binding log named the source, so all of it is new.
                snapshot: MigrationSnapshot {
                    sources: Vec::new(),
                    binding_checkpoint: 0,
                    history: MigrationHistory::Fixed {
                        lower: 10,
                        upper: 10,
                    },
                },
            }),
        })
        .unwrap();
}
fn input_key(id: &str) -> UnitKey {
    UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: id.into(),
        kind: crate::services::tui_o::shadow::UnitKind::InputNotice,
    }
}
fn notice_evidence(actor: &mut Host, key: &UnitKey) -> usize {
    let ledger = actor.writer_mut_for_test().store().ledger();
    let evidence = ledger.input_notices().evidence.values();
    evidence
        .filter(|e| e.unit_key.as_ref() == Some(key))
        .count()
}

#[path = "notice_activation_tests.rs"]
mod activation;

#[path = "notice_owner_tests.rs"]
mod owner;

use owner::{abandon_rival, ambiguous_receipt, ambiguous_registration, ambiguous_withdraw};

#[path = "notice_missing_tests.rs"]
mod missing;
