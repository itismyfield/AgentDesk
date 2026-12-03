#![cfg(unix)]

use super::*;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, SourceRange, UnitKind};
use crate::services::tui_o::store::ledger::input_notices::{
    MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEvidence,
};
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig, fault};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_o::writer::{PostOutcome, SeenMessage};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Port {
    messages: Mutex<Vec<SeenMessage>>,
    unreadable: AtomicBool,
    endless: AtomicBool,
    fail_after: AtomicUsize,
    reads: AtomicUsize,
    posts: AtomicUsize,
}

impl DiscordPort for Port {
    fn bot_id(&self) -> u64 {
        42
    }

    fn post(&self, _: u64, _: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        self.posts.fetch_add(1, Ordering::SeqCst);
        async { PostOutcome::Refused(403) }
    }

    async fn history_after(&self, _: u64, after: u64) -> Result<Vec<SeenMessage>, String> {
        let read = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_after = self.fail_after.load(Ordering::SeqCst);
        if self.unreadable.load(Ordering::SeqCst) || (fail_after > 0 && read > fail_after) {
            return Err("HTTP 403".into());
        }
        if self.endless.load(Ordering::SeqCst) {
            return Ok((1..=confirm::HISTORY_PAGE)
                .map(|offset| SeenMessage {
                    id: after + offset as u64,
                    author_id: 1,
                    content: "unrelated".into(),
                })
                .collect());
        }
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .filter(|message| message.id > after)
            .take(confirm::HISTORY_PAGE)
            .cloned()
            .collect())
    }

    async fn message(&self, _: u64, id: u64) -> Result<Option<SeenMessage>, String> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err("HTTP 403".into());
        }
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|message| message.id == id)
            .cloned())
    }
}

struct Lease;

impl DeliveryLease for Lease {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}

struct Alarms;

impl AlarmSink for Alarms {
    fn raise(&self, _: u64, _: WriterAlarm) {}
}

struct Fixture {
    runtime: tempfile::TempDir,
    store: OStore,
    port: Arc<Port>,
}

impl Fixture {
    fn new() -> Self {
        let runtime = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
            .unwrap()
            .unwrap();
        store
            .begin_fixture_era(&[7], Utc::now(), |channel| {
                Ok(Initialized {
                    policy_parent: None,
                    channel,
                    sources: Vec::new(),
                    initial_anchor: 10,
                    build_digest: "fixture".into(),
                    at: Utc::now(),
                })
            })
            .unwrap();
        Self {
            runtime,
            store,
            port: Arc::default(),
        }
    }

    fn writer(&self) -> ChannelWriter<Port, Lease, Alarms> {
        let era = self.store.read_era().unwrap().unwrap();
        ChannelWriter::new(
            self.store.open_channel(&era, 7).unwrap().unwrap(),
            Arc::new(OwnershipGate::default()),
            Arc::clone(&self.port),
            Lease,
            Alarms,
        )
    }

    fn message(&self, id: u64, content: &str) {
        self.port.messages.lock().unwrap().push(SeenMessage {
            id,
            author_id: 42,
            content: content.into(),
        });
    }
}

fn evidence(uuid: &str, prompt: &str, start: u64) -> NoticeEvidence {
    let raw_record = serde_json::to_vec(&serde_json::json!({
        "type":"user", "uuid":uuid, "message":{"role":"user","content":prompt}
    }))
    .unwrap();
    let record = SourceRange {
        source: SourceId {
            session_id: "native".into(),
            path: "/fixture/transcript.jsonl".into(),
            dev: 1,
            ino: 2,
        },
        start,
        end: start + raw_record.len() as u64 + 1,
    };
    NoticeEvidence {
        record: record.clone(),
        raw_record,
        prompt: Some(prompt.into()),
        prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
        unit_key: Some(UnitKey {
            channel_id: 7,
            provider: ShadowProvider::Claude,
            native_key: uuid.into(),
            kind: UnitKind::InputNotice,
        }),
        payload: Some(format!("-# ⌨️ {prompt}")),
        origin: Some(Box::new(NoticeOrigin {
            record,
            logical_session: "pane".into(),
            binding_seq: 3,
            execution_nonce: "original".into(),
        })),
    }
}

fn seed(
    writer: &mut ChannelWriter<Port, Lease, Alarms>,
    inputs: &[NoticeEvidence],
    history: MigrationHistory,
) {
    writer
        .record(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted {
                snapshot: MigrationSnapshot {
                    sources: vec![MigrationSource {
                        source: inputs[0].record.source.clone(),
                        lower: 0,
                        upper: 10_000,
                        prefix_hash: "0".repeat(64),
                    }],
                    binding_checkpoint: 3,
                    history,
                },
            }),
        })
        .unwrap();
    for input in inputs {
        writer
            .record(LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::Materialized {
                    evidence: Box::new(input.clone()),
                }),
            })
            .unwrap();
    }
}

fn fixed() -> MigrationHistory {
    MigrationHistory::Fixed {
        lower: 10,
        upper: 90,
    }
}

#[tokio::test]
async fn empty_frozen_range_is_ready_and_never_searches_new_owner_inputs() {
    let fixture = Fixture::new();
    let input = evidence("p", "unique", 0);
    let key = input.unit_key.clone().unwrap();
    let mut writer = fixture.writer();
    seed(
        &mut writer,
        &[input],
        MigrationHistory::Fixed {
            lower: 10,
            upper: 10,
        },
    );
    assert_eq!(
        writer
            .reconcile_notice_migration(true, &[], std::slice::from_ref(&key), &[])
            .await
            .unwrap(),
        vec![key]
    );
    assert_eq!(fixture.port.reads.load(Ordering::SeqCst), 0);
    assert!(
        writer
            .store()
            .ledger()
            .input_notices()
            .unresolved
            .is_empty()
    );
}

fn scheduled_notice(prompt: &str) -> String {
    format!("-# ⏰ scheduled prompt\n```\n{prompt}\n```")
}

/// A scheduled fire's own row, as the writer keeps it.
fn scheduled(uuid: &str, prompt: &str, start: u64) -> NoticeEvidence {
    let mut input = evidence(uuid, prompt, start);
    input.raw_record = serde_json::to_vec(&serde_json::json!({
        "type":"user", "isMeta":true, "scheduledTaskId":"abbf09df", "uuid":uuid,
        "message":{"role":"user","content":prompt}
    }))
    .unwrap();
    input.record.end = start + input.raw_record.len() as u64 + 1;
    input.origin.as_mut().unwrap().record = input.record.clone();
    input.payload = Some(scheduled_notice(prompt));
    input
}
