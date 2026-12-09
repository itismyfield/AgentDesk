//! Shared O writer host harness for the Herdr termination acceptance runner (X1 in
//! `scripts/test_p11_m2_activation.py`); the scenario itself lives in `real`.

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
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::test_io::{Alarms, AnyLease, Posts};
use crate::services::tui_o::writer::host::{self, Custody, HostIo, HostParts, OwedView, Readiness};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding, binding_events};

/// Hang guard only: a wait that runs out fails the test without deciding it.
const WAIT: Duration = Duration::from_secs(30);
/// How many actor polls a positive wait observes before its assertion decides.
const POLLS: usize = 30;
const TAIL: &str = "the sealed tail written just before the termination";
const RESTART_OUTPUT: &str = "the restarted writer's own new output";

// X1 runs this writer harness against real Herdr servers; ignored outside its runner.
#[path = "herdr_terminate_o_real_tests.rs"]
mod real;

/// The gateway side of an O writer host over the real binding log; posts outlive restarts.
struct Gateway {
    posts: Arc<Posts>,
    alarms: Alarms,
}

impl HostIo for Gateway {
    type Port = Posts;
    type Lease = AnyLease;
    type Alarms = Alarms;
    type Bindings = ChannelBindingLog;

    fn port(&self) -> impl std::future::Future<Output = Arc<Posts>> + Send {
        std::future::ready(Arc::clone(&self.posts))
    }

    fn lease(&self) -> AnyLease {
        AnyLease
    }

    fn alarms(&self) -> Alarms {
        self.alarms.clone()
    }

    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        Arc::new(ChannelBindingLog::new(channel, provider))
    }

    fn activation_facts(
        &self,
        _: u64,
        _: ShadowProvider,
    ) -> impl std::future::Future<
        Output = Result<crate::services::tui_o::writer::activation::ActivationFacts, String>,
    > + Send {
        std::future::ready(Ok(Default::default()))
    }

    fn local_custody(&self, _: u64, _: ShadowProvider) -> Result<Custody, String> {
        Ok(Custody::Free)
    }

    fn legacy(&self) -> Arc<dyn crate::services::tui_o::writer::adoption::LegacyView> {
        Arc::new(crate::services::tui_o::writer::adoption::NoLegacy)
    }

    fn legacy_busy(&self, _: u64) -> impl std::future::Future<Output = bool> + Send {
        std::future::ready(false)
    }

    fn relaying(&self, _: u64) -> bool {
        false
    }
}

/// The channel's O writer host as the gateway runs it, started and stopped whole.
struct OHost {
    gateway: Arc<Gateway>,
    gate: Arc<OwnershipGate>,
    readiness: Arc<Readiness>,
    running: Vec<host::ManagedWriterHandle>,
}

impl OHost {
    fn new() -> Self {
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let gateway = Arc::new(Gateway {
            posts: Arc::default(),
            alarms: Alarms::default(),
        });
        Self {
            gateway,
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

    /// Stops the host, its actor and any admitted POST, and waits until all ended.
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

    /// The running actor's poll view, once the host started it.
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

    /// Polls of the running actor until `done` holds of its posts, at most `POLLS` of them.
    async fn until(&self, done: impl Fn(&[String]) -> bool) -> bool {
        let view = self.view().await;
        polls_until(&view, || done(&self.posts())).await
    }

    /// Polls until `expected` many posts arrived; then they are exactly `expected`.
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

/// What the last of `n` polls published after this call asked, or `None` once the actor ended;
/// an unreadable store publishes `Some(None)`. The first poll may have begun before the ask.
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

/// Polls of the actor behind `view` until `done` holds or it ends, at most `POLLS` of them.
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

/// Every file under `dir` with its bytes; a missing dir is empty.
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

/// O's state as the writer recovers it: its store and the binding log it follows.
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

/// Registers `transcript` as `logical`'s source the way a launch handoff does; it is logged.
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
    dedupe::register_launched_tmux_runtime_binding(logical, binding);
    let logged = binding_events::binding_events_since(CHANNEL_ID, 0).unwrap();
    assert!(!logged.is_empty(), "the source bind is logged");
}

/// How many times a piece with `payload` was posted, as the channel's ledger records it.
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

/// The channel's store as the switch leaves it, with `source` bound from its empty start.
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
