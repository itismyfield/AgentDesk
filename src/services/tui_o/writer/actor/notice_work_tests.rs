use crate::services::discord::krx_tui_o_test_host::admission::bind;
use crate::services::tui_input::human_frame::history;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey};
use crate::services::tui_o::store::ledger::{
    LedgerEntry,
    input_notices::{MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEntry},
};
use crate::services::tui_o::store::{InitSource, Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::actor::*;
use crate::services::tui_o::writer::deliver::ChannelWriter;
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use crate::services::tui_o::writer::{
    PostOutcome, SeenMessage, binding::ChannelBindingLog, input_notices::Projection,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::{future::Future, io::Write, sync::Mutex};
use tokio::sync::watch;
const CHANNEL: u64 = 7332099;
#[derive(Default)]
struct Port {
    unreadable: std::sync::atomic::AtomicBool,
    messages: Mutex<Vec<SeenMessage>>,
    posts: Mutex<Vec<String>>,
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
        async move {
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
#[derive(Default)]
struct Alarms(Arc<Mutex<Vec<WriterAlarm>>>);

impl AlarmSink for Alarms {
    fn raise(&self, _: u64, alarm: WriterAlarm) {
        self.0.lock().unwrap().push(alarm);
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

#[tokio::test(start_paused = true)]
async fn a_withheld_notice_keeps_debt_without_stalling_or_falsely_draining_body() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let _visits = VisitReset;
    let runtime = tempfile::tempdir().unwrap();
    let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
        .unwrap()
        .unwrap();
    o.begin_fixture_era(&[CHANNEL], chrono::Utc::now(), |channel| {
        Ok(Initialized {
            policy_parent: None,
            channel,
            sources: Vec::new(),
            initial_anchor: 10,
            build_digest: "fixture".into(),
            at: chrono::Utc::now(),
        })
    })
    .unwrap();
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    let key = |id: &str, kind| UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: id.into(),
        kind,
    };
    actor.owed_mut_for_test().push_back(Derived::Piece(
        crate::services::tui_o::writer::pieces::PieceWork {
            output_origin: None,
            unit_key: key(
                "held",
                crate::services::tui_o::shadow::UnitKind::InputNotice,
            ),
            index: 0,
            payload: "-# ⌨️ held".into(),
            notice_origin: None,
            reply: None,
        },
    ));
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    for pass in 0..2 {
        actor.owed_mut_for_test().push_back(Derived::Piece(
            crate::services::tui_o::writer::pieces::PieceWork {
                output_origin: None,
                unit_key: key(
                    &format!("body-{pass}"),
                    crate::services::tui_o::shadow::UnitKind::Body,
                ),
                index: 0,
                payload: format!("answer-{pass}"),
                notice_origin: None,
                reply: None,
            },
        ));
        VISITS.with(|visits| visits.set((0, Some(2))));
        actor.deliver_owed_for_test(&progress).await;
        assert_eq!(
            VISITS.with(|visits| visits.get().0),
            2,
            "each of the two initial items is visited once"
        );
        assert_eq!(
            actor.owed_for_test().len(),
            1,
            "the held input stays owed while the Body finishes"
        );
        assert_eq!(
            actor.writer_for_test().boot_done_for_test(),
            pass + 1,
            "Withheld is never a notice completion"
        );
        assert_eq!(actor.progress_for_test().debt, 1);
        assert_eq!(
            actor.writer_mut_for_test().store().ledger().next_serial(),
            pass + 1
        );
    }
    assert_eq!(*port.posts.lock().unwrap(), ["answer-0", "answer-1"]);
    assert!(
        !actor.notice_raw_independent_for_test(),
        "missing materialization must still protect raw"
    );
}

#[tokio::test(start_paused = true)]
async fn queued_unresolved_notice_releases_its_raw_and_survives_recreation_beside_later_output() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let original = row("held", &"held request".repeat(100));
    std::fs::write(&path, &original).unwrap();
    let source =
        crate::services::tui_o::shadow::binding_reader::source_id_for("native", &path).unwrap();
    let _binding = bind(
        runtime.path(),
        CHANNEL,
        &source,
        "queued-notice-cap",
        "73320000000000000000000000000098",
    );
    let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
        .unwrap()
        .unwrap();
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
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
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
    resume(&mut actor);
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    port.unreadable
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
    assert_eq!(actor.owed_for_test().len(), 1);
    assert_eq!(actor.writer_for_test().boot_done_for_test(), 0);
    assert!(matches!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .piece(0)
            .unwrap()
            .outcome,
        Some(crate::services::tui_o::store::ledger::PieceOutcome::Unresolved(_))
    ));
    let cap = actor.writer_mut_for_test().store().spool_bytes();
    actor
        .writer_mut_for_test()
        .store()
        .set_limits_for_test(1, cap);
    port.unreadable
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let next = [
        row("later", &"new input".repeat(60)),
        body("later-body", &"new answer".repeat(50)),
    ]
    .concat();
    assert!((next.len() as u64) < cap);
    append(&path, &next);
    actor.read_sources_for_test();
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .cursor(&source)
            .unwrap()
            .captured_through,
        original.len() as u64
    );
    assert!(actor.notice_raw_independent_for_test());
    actor.collect_settled_for_test();
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .retained_segments(&source),
        0,
        "an unacked but materialized notice must permit actual raw collection"
    );
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    actor.deliver_owed_for_test(&progress).await;
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .cursor(&source)
            .unwrap()
            .captured_through,
        std::fs::metadata(&path).unwrap().len()
    );
    assert_eq!(actor.owed_for_test().len(), 1);
    assert_eq!(actor.progress_for_test().debt, 1);
    assert_eq!(actor.writer_for_test().boot_done_for_test(), 2);
    assert_eq!(port.posts.lock().unwrap().len(), 3);
    drop(actor);
    actor = host(&o, port.clone(), Alarms::default(), cap);
    resume(&mut actor);
    actor.prepare_notices_for_test(&[]).await;
    actor.deliver_owed_for_test(&progress).await;
    assert_eq!(actor.progress_for_test().debt, 1);
    assert_eq!(actor.obligations_for_test().unwrap().owed, 1);
    assert_eq!(
        port.posts.lock().unwrap().len(),
        3,
        "reopening never republishes the uncertain input or old Body"
    );
    assert_eq!(
        actor.writer_mut_for_test().store().ledger().next_serial(),
        3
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
#[path = "notice_activation_tests.rs"]
mod activation;

#[path = "notice_owner_tests.rs"]
mod owner;
