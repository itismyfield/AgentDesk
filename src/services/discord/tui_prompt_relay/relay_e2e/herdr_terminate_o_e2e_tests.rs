use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use sha2::{Digest, Sha256};

use super::{CHANNEL_ID, wait_until};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::ledger::{PieceOutcome, prepared_payloads_for_test};
use crate::services::tui_o::store::{InitSource, Initialized, OStore, STORE_DIR_NAME, StoreConfig};
use crate::services::tui_o::writer::WriterAlarm;
use crate::services::tui_o::writer::actor::Undelivered;
use crate::services::tui_o::writer::host::test_io::BindingLogHost;
use crate::services::tui_o::writer::host::{self, HostParts, OwedView, Readiness};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding, binding_events};

const WAIT: Duration = Duration::from_secs(30);
const POLLS: usize = 30;
const TAIL: &str = "the sealed tail written just before the termination";
const RESTART_OUTPUT: &str = "the restarted writer's own new output";

#[path = "herdr_terminate_o_real_tests.rs"]
mod real;

struct OHost {
    gateway: Arc<BindingLogHost>,
    gate: Arc<OwnershipGate>,
    readiness: Arc<Readiness>,
    running: Vec<host::ManagedWriterHandle>,
}

impl OHost {
    fn new() -> Self {
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        Self {
            gateway: Arc::default(),
            gate,
            readiness: Arc::default(),
            running: Vec::new(),
        }
    }

    fn start(&mut self) {
        assert!(self.running.is_empty());
        self.readiness = Arc::default();
        let root = crate::config::runtime_root().expect("the harness root");
        let (gateway, gate) = (Arc::clone(&self.gateway), Arc::clone(&self.gate));
        let readiness = Arc::clone(&self.readiness);
        let parts = || HostParts {
            io: gateway,
            runtime_root: Some(root),
            gate,
            readiness,
        };
        let owned = crate::services::tui_o::cutover::boot_ownership();
        self.running = host::start_managed(ShadowProvider::Claude, true, owned, parts);
        assert_eq!(self.running.len(), 1, "the writer hosts the channel");
    }

    async fn stop(&mut self) {
        for handle in self.running.drain(..) {
            handle
                .stop_and_join()
                .await
                .expect("the writer stopped cleanly");
        }
    }

    fn posts(&self) -> Vec<String> {
        self.gateway.posts.to(CHANNEL_ID)
    }

    async fn view(&self) -> OwedView {
        let readiness = Arc::clone(&self.readiness);
        let started = wait_until(WAIT, || {
            let started = readiness.undelivered(CHANNEL_ID).is_some();
            Box::pin(async move { started })
        })
        .await;
        assert!(started, "hang guard: the host started no actor");
        self.readiness
            .undelivered(CHANNEL_ID)
            .expect("a running actor")
    }

    async fn until(&self, done: impl Fn(&[String]) -> bool) -> bool {
        let view = self.view().await;
        polls_until(&view, || done(&self.posts())).await
    }

    async fn posted(&self, expected: &[&str]) {
        let reached = self.until(|posts| posts.len() >= expected.len()).await;
        assert!(reached, "{:?} {:?}", self.posts(), self.halts());
        assert_eq!(self.posts(), expected, "{:?}", self.halts());
    }

    fn halts(&self) -> Vec<WriterAlarm> {
        let raised = self.gateway.alarms.0.lock().unwrap();
        let halted = raised.iter().filter(|(_, alarm)| {
            matches!(
                alarm,
                WriterAlarm::Halted { .. } | WriterAlarm::LedgerViolation { .. }
            )
        });
        halted.map(|(_, alarm)| alarm.clone()).collect()
    }
}

async fn polled(view: &OwedView, n: usize) -> Option<Option<Undelivered>> {
    let mut published = view.published.clone();
    let wanting = view.demand.want();
    published.borrow_and_update();
    let mut last = None;
    let mut seen = 0;
    while seen < n {
        let changed = tokio::time::timeout(WAIT, published.changed()).await;
        changed
            .expect("hang guard: the actor published no poll")
            .ok()?;
        let poll = published.borrow_and_update().clone();
        if poll
            .as_ref()
            .is_none_or(|poll| poll.asked >= wanting.asked())
        {
            (last, seen) = (Some(poll), seen + 1);
        }
    }
    last
}

async fn polls_until(view: &OwedView, done: impl Fn() -> bool) -> bool {
    for _ in 0..POLLS {
        if done() || polled(view, 1).await.is_none() {
            break;
        }
    }
    done()
}

fn root() -> PathBuf {
    crate::config::runtime_root().expect("the harness root")
}

fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(tree(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            files.insert(path, bytes);
        }
    }
    files
}

fn o_state(events: &Path) -> (BTreeMap<PathBuf, Vec<u8>>, BTreeMap<PathBuf, Vec<u8>>) {
    let store = tree(&root().join(STORE_DIR_NAME));
    assert!(!store.is_empty(), "the writer created its store");
    (
        store,
        tree(&events.join(binding_events::BINDING_EVENTS_DIR)),
    )
}

fn append(path: &Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
}

fn line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn assistant(id: &str, text: &str) -> Vec<u8> {
    line(serde_json::json!({
        "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
        "message": {"id": id, "content": [{"type": "text", "text": text}]},
    }))
}

fn bind_source(logical: &str, session: &str, transcript: &Path) {
    dedupe::register_tmux_channel(logical, CHANNEL_ID);
    let binding = TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        output_path: transcript.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session.to_owned()),
        last_offset: 0,
        relay_last_offset: None,
    };
    dedupe::register_tmux_runtime_binding(logical, binding);
    let logged = binding_events::binding_events_since(CHANNEL_ID, 0).unwrap();
    assert!(!logged.is_empty(), "the source bind is logged");
}

fn posted_in_ledger(payload: &str) -> usize {
    let store = OStore::existing(&root()).expect("the store");
    let era = store.read_era().unwrap().expect("the era");
    let channel = store.open_channel(&era, CHANNEL_ID).unwrap().unwrap();
    let ledger = channel.ledger();
    let path = format!("{STORE_DIR_NAME}/{CHANNEL_ID}/ledger.jsonl");
    prepared_payloads_for_test(&root().join(path))
        .into_iter()
        .filter(|(serial, body)| {
            let outcome = ledger
                .piece(*serial)
                .and_then(|piece| piece.outcome.as_ref());
            body.as_str() == payload && matches!(outcome, Some(PieceOutcome::Posted(_)))
        })
        .count()
}

fn begin_era(source: &SourceId, build: &str) -> (OStore, crate::services::tui_o::store::OEra) {
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root())
        .unwrap()
        .unwrap();
    let source = InitSource {
        source_id: source.clone(),
        delivery_start: 0,
        prefix_hash: hex::encode(Sha256::digest(b"")),
    };
    let init = |channel| {
        Ok(Initialized {
            initial_binding_seq: None,
            policy_parent: None,
            channel,
            sources: vec![source.clone()],
            initial_anchor: 100,
            build_digest: build.into(),
            at: Utc::now(),
        })
    };
    let era = store
        .begin_fixture_era(&[CHANNEL_ID], Utc::now(), init)
        .unwrap();
    (store, era)
}

fn cursor_of(source: &SourceId) -> Option<u64> {
    let store = OStore::existing(&root())?;
    let era = store.read_era().ok()??;
    let channel = store.open_channel(&era, CHANNEL_ID).ok()??;
    channel.cursor(source).map(|cursor| cursor.captured_through)
}
