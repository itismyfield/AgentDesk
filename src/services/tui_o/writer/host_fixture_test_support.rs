//! Scripted host gateway, binding logs and Claude pane the hosted writer tests share.

use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::runner::{RepostHook, Turned};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::ledger::PieceRecord;
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::adoption::LegacyView;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::{
    Custody, HostIo, HostParts, Readiness, RepostTurn, start,
};
use crate::services::tui_o::writer::test_support::{CHANNEL, FakeLease, FakePort, Harness};
use crate::services::tui_o::writer::{AlarmSink, DeliveryLease, WriterAlarm};
use crate::services::tui_prompt_dedupe::binding_events as p5;
use chrono::{DateTime, TimeDelta, Utc};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct Raised(
    pub(super) Arc<Mutex<Vec<(u64, WriterAlarm)>>>,
    pub(super) Resumes,
    pub(super) Option<Arc<crate::services::tui_o::alarm::AlarmRouter>>,
);

/// The host's resume reports, in order: `pending`, `settled` (no longer pending) and `cleared`.
pub(super) type Resumes = Arc<Mutex<Vec<(u64, &'static str)>>>;

impl AlarmSink for Raised {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        if let Some(router) = &self.2 {
            router.raise(channel, alarm.clone());
        }
        self.0.lock().unwrap().push((channel, alarm));
    }

    fn resume_pending(&self, channel: u64, pending: bool) {
        if let Some(router) = &self.2 {
            router.resume_pending(channel, pending);
        }
        let report = if pending { "pending" } else { "settled" };
        self.1.lock().unwrap().push((channel, report));
    }

    fn halt_cleared(&self, channel: u64) {
        if let Some(router) = &self.2 {
            router.halt_cleared(channel);
        }
        self.1.lock().unwrap().push((channel, "cleared"));
    }
}

impl Raised {
    pub fn halted(&self) -> Vec<(u64, String)> {
        let raised = self.0.lock().unwrap();
        let halted = raised.iter().filter_map(|(channel, alarm)| match alarm {
            WriterAlarm::Halted { detail } | WriterAlarm::HaltedMissingSource { detail, .. } => {
                Some((*channel, detail.clone()))
            }
            _ => None,
        });
        halted.collect()
    }

    pub fn released(&self) -> Vec<(u64, String)> {
        let raised = self.0.lock().unwrap();
        let released = raised.iter().filter_map(|(channel, alarm)| match alarm {
            WriterAlarm::Released { detail } => Some((*channel, detail.clone())),
            _ => None,
        });
        released.collect()
    }

    pub fn has(&self, channel: u64, wanted: &WriterAlarm) -> bool {
        let raised = self.0.lock().unwrap();
        raised
            .iter()
            .any(|(c, alarm)| *c == channel && alarm == wanted)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ProducerObservation {
    Present,
    Unknown,
}

/// The gateway side as the host sees it; records which channel asked for what.
pub struct TestIo {
    pub(super) port: Arc<FakePort>,
    pub(super) lease: Arc<FakeLease>,
    pub(super) alarms: Raised,
    pub(super) calls: Mutex<Vec<(&'static str, u64)>>,
    pub(super) facts: Mutex<Result<ActivationFacts, String>>,
    pub(super) producer: Mutex<Option<ProducerObservation>>,
    pub custody: Mutex<Result<Custody, String>>,
    pub(super) queued_bodies: std::sync::atomic::AtomicI64,
    pub(super) intake_pool: Mutex<Option<sqlx::PgPool>>,
    pub(super) fence_error: Mutex<Option<String>>,
    /// Runs once while the next facts are read.
    pub(super) on_facts: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The gateway never comes up.
    pub(super) port_down: std::sync::atomic::AtomicBool,
    pub(super) legacy: Mutex<Option<Arc<dyn LegacyView>>>,
    pub(super) busy: std::sync::atomic::AtomicBool,
    pub(super) relaying: std::sync::atomic::AtomicBool,
    pub(super) relay_shared: Mutex<Option<Arc<crate::services::discord::SharedData>>>,
    pub(super) late_enabled: std::sync::atomic::AtomicBool,
    /// Each lease handed to a new writer: when, how many writers still held one, and how many
    /// piece leases were back by then.
    pub(super) leases: Mutex<Vec<(tokio::time::Instant, usize, usize)>>,
    /// Turns the hosted actors ran of the host's re-post hook.
    pub(super) repost_turns: Arc<AtomicUsize>,
}

/// A re-post hook that only counts its turns; every original still goes.
pub(super) struct CountedTurn(pub(super) Arc<AtomicUsize>);

impl<W> RepostHook<W> for CountedTurn {
    fn turn<'a>(&'a mut self, _: &'a mut W) -> Turned<'a, ()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::ready(()))
    }

    fn original(&mut self, _: u64, _: PieceRecord) -> Turned<'_, OriginalGate> {
        Box::pin(std::future::ready(OriginalGate::SendLocal))
    }

    fn receipts(
        &mut self,
    ) -> Turned<'_, crate::services::tui_o::repost::projection::ReceiptOverlay> {
        Box::pin(std::future::ready(
            crate::services::tui_o::repost::projection::ReceiptOverlay::Disabled,
        ))
    }
}

impl TestIo {
    pub fn for_late_adoption(harness: &Harness) -> Arc<Self> {
        let io = Self::over(harness);
        io.late_enabled.store(true, Ordering::SeqCst);
        io
    }

    pub(super) fn over(harness: &Harness) -> Arc<Self> {
        Arc::new(Self {
            port: Arc::clone(&harness.port),
            lease: Arc::clone(&harness.lease),
            alarms: Raised::default(),
            calls: Mutex::default(),
            facts: Mutex::new(Ok(ActivationFacts::default())),
            producer: Mutex::default(),
            custody: Mutex::new(Ok(Custody::Free)),
            queued_bodies: Default::default(),
            intake_pool: Mutex::default(),
            fence_error: Mutex::default(),
            on_facts: Mutex::default(),
            port_down: Default::default(),
            legacy: Mutex::default(),
            busy: Default::default(),
            relaying: Default::default(),
            relay_shared: Mutex::default(),
            late_enabled: Default::default(),
            leases: Mutex::default(),
            repost_turns: Arc::default(),
        })
    }

    pub fn calls(&self) -> Vec<(&'static str, u64)> {
        self.calls.lock().unwrap().clone()
    }
}

impl HostIo for TestIo {
    type Port = FakePort;
    type Lease = Arc<FakeLease>;
    type Alarms = Raised;
    type Bindings = ChannelBindingLog;

    fn port(&self) -> impl Future<Output = Arc<FakePort>> + Send {
        self.calls.lock().unwrap().push(("port", 0));
        let port = Arc::clone(&self.port);
        let down = self.port_down.load(Ordering::SeqCst);
        async move {
            if down {
                std::future::pending::<()>().await;
            }
            port
        }
    }

    fn writer_unavailable(&self, channel: u64) {
        self.lease.writer_unavailable(channel);
    }

    fn lease(&self) -> Arc<FakeLease> {
        self.calls.lock().unwrap().push(("lease", 0));
        // This handle and the harness's own are the two that outlive every writer.
        let writers = Arc::strong_count(&self.lease) - 2;
        let (at, back) = (
            tokio::time::Instant::now(),
            self.lease.released.load(Ordering::SeqCst),
        );
        self.leases.lock().unwrap().push((at, writers, back));
        Arc::clone(&self.lease)
    }

    fn alarms(&self) -> Raised {
        self.alarms.clone()
    }

    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        self.calls.lock().unwrap().push(("bindings", channel));
        Arc::new(ChannelBindingLog::new(channel, provider))
    }

    fn producer_observation(
        &self,
        channel: u64,
        _: ShadowProvider,
    ) -> impl Future<Output = Option<crate::services::tui_o::writer::ProducerObservation>> + Send
    {
        use crate::services::tui_o::writer::{ProducerObservation as Reading, ProducerPresence};
        let observation = *self.producer.lock().unwrap();
        let presence = match observation {
            Some(ProducerObservation::Present) => ProducerPresence::Present,
            _ => ProducerPresence::Unknown,
        };
        if let Some(observation) = observation {
            let name = match observation {
                ProducerObservation::Present => "producer-present",
                ProducerObservation::Unknown => "producer-unknown",
            };
            self.calls.lock().unwrap().push((name, channel));
        }
        std::future::ready(Some(Reading {
            presence,
            incarnation: None,
        }))
    }

    fn late_adopt_enabled(&self) -> bool {
        self.late_enabled.load(Ordering::SeqCst)
    }

    fn activation_facts(
        &self,
        channel: u64,
        _provider: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        self.calls.lock().unwrap().push(("facts", channel));
        if let Some(hook) = self.on_facts.lock().unwrap().take() {
            hook();
        }
        let facts = self.facts.lock().unwrap().clone();
        async move { facts }
    }

    fn intake_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<crate::services::tui_o::writer::host::FencedFacts, String>> + Send
    {
        self.calls.lock().unwrap().push(("fence", channel));
        let error = self.fence_error.lock().unwrap().clone();
        let queued_bodies = self.queued_bodies.load(Ordering::SeqCst);
        let pool = self.intake_pool.lock().unwrap().clone();
        async move {
            if let Some(error) = error {
                return Err(error);
            }
            let facts = self.activation_facts(channel, provider).await?;
            let hold = match pool {
                Some(pool) => {
                    crate::db::o_channel_activation::fenced_activation_rows(
                        &pool,
                        &channel.to_string(),
                        "first-fixture",
                    )
                    .await
                    .map_err(|error| error.to_string())?
                    .0
                }
                None => crate::db::o_channel_activation::IntakeFence::empty_for_test(),
            };
            Ok(crate::services::tui_o::writer::host::FencedFacts {
                hold,
                facts,
                queued_bodies,
            })
        }
    }

    fn local_custody(&self, _: u64, _: ShadowProvider) -> Result<Custody, String> {
        self.custody.lock().unwrap().clone()
    }

    fn legacy(&self) -> Arc<dyn LegacyView> {
        let legacy = self.legacy.lock().unwrap().clone();
        legacy.unwrap_or_else(|| Arc::new(crate::services::tui_o::writer::adoption::NoLegacy))
    }

    fn legacy_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
        self.calls.lock().unwrap().push(("busy", channel));
        std::future::ready(self.busy.load(Ordering::SeqCst))
    }

    fn relaying(&self, channel: u64) -> bool {
        self.relaying.load(Ordering::SeqCst)
            || self
                .relay_shared
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|shared| {
                    shared
                        .relay_emission_in_flight(poise::serenity_prelude::ChannelId::new(channel))
                })
    }

    fn adopted(&self, channel: u64, _: ShadowProvider) {
        self.calls.lock().unwrap().push(("adopted", channel));
    }

    fn repost(&self, _: u64, _: &Arc<FakePort>) -> Option<RepostTurn<Self>> {
        Some(Box::new(CountedTurn(Arc::clone(&self.repost_turns))))
    }
}

/// This thread's adoption of a selected channel.
pub fn adoption(channel: u64) -> Adoption {
    let candidate = |boot: Option<&BootChannels>| boot.unwrap().candidate(channel).unwrap().peek();
    test_override::with_channels(candidate)
}

pub fn root(harness: &Harness) -> PathBuf {
    harness._runtime.path().to_path_buf()
}

pub type Hosts = Vec<tokio::task::JoinHandle<()>>;

pub fn hosted(harness: &Harness, io: &Arc<TestIo>, pg: bool, ready: &Arc<Readiness>) -> Hosts {
    hosted_as(ShadowProvider::Claude, harness, io, (pg, ready))
}

pub fn hosted_as(
    provider: ShadowProvider,
    harness: &Harness,
    io: &Arc<TestIo>,
    (pg, ready): (bool, &Arc<Readiness>),
) -> Hosts {
    p5::set_test_root(Some(harness._runtime.path()));
    let parts = || HostParts {
        io: Arc::clone(io),
        runtime_root: Some(root(harness)),
        gate: Arc::clone(&harness.gate),
        readiness: Arc::clone(ready),
    };
    start(provider, pg, parts)
}

pub(super) fn p5_log(root: &Path, channel: u64, line: &[u8]) {
    let dir = root.join(p5::BINDING_EVENTS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{channel}.log")), line).unwrap();
}

pub(super) fn p5_event(channel: u64, provider: &str, new: p5::BindingTarget) -> Vec<u8> {
    let event = p5::BindingEvent {
        seq: 1,
        channel_id: channel,
        provider: provider.into(),
        tmux_session: "tmux".into(),
        execution_nonce: None,
        old: None,
        new,
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: None,
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    };
    let mut line = serde_json::to_vec(&event).unwrap();
    line.push(b'\n');
    line
}

/// A selected channel before its first activation: no era or init, and a binding log holding
/// `event` for an empty transcript.
pub(super) fn fresh(event: impl FnOnce(SourceId) -> Vec<u8>) -> (Harness, PathBuf) {
    let harness = Harness::new();
    let store_dir = harness._runtime.path().join("o_store");
    std::fs::remove_dir_all(store_dir.join(CHANNEL.to_string())).unwrap();
    std::fs::remove_file(store_dir.join("o_era")).unwrap();
    let path = harness._runtime.path().join("t.jsonl");
    std::fs::write(&path, b"").unwrap();
    let source = source_id_for("s1", &path).unwrap();
    p5_log(harness._runtime.path(), CHANNEL, &event(source));
    (harness, path)
}

pub(super) fn startup(source: SourceId) -> Vec<u8> {
    p5_event(CHANNEL, "claude", p5::BindingTarget::Source(source))
}

pub fn init_path(harness: &Harness, channel: u64) -> PathBuf {
    let dir = harness
        ._runtime
        .path()
        .join(crate::services::tui_o::store::STORE_DIR_NAME)
        .join(channel.to_string());
    dir.join("init")
}

pub fn start_host(harness: &Harness, io: &Arc<TestIo>, ready: &Arc<Readiness>) -> Hosts {
    hosted(harness, io, true, ready)
}

/// A Claude pane logging channel `CHANNEL` through the real hook judgment, launched on `a_path`.
#[cfg(unix)]
pub struct ProducerPane {
    pub tmux: &'static str,
    pub a: String,
    pub(super) base: DateTime<Utc>,
    pub _root: tempfile::TempDir,
    pub _env: (tempfile::TempDir, [crate::config::TestEnvVarGuard; 2]),
    _rotations: std::sync::MutexGuard<'static, ()>,
    _state: std::sync::MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

#[cfg(unix)]
impl ProducerPane {
    /// Sends hook `event` through the receiver's binding judgment, published `secs` after launch.
    pub fn http(
        &self,
        event: &str,
        source: Option<&str>,
        command: &str,
        session: &str,
        path: &Path,
        secs: i64,
    ) -> crate::services::claude_tui::hook_server::observation_ingress::IngressOutcome {
        use crate::services::claude_tui::hook_server::{
            observation_ingress::observe_binding_hook, relay_receipts::RELAY_PUBLISHED_AT_HEADER,
        };

        let payload = serde_json::json!({ "source": source, "transcript_path": path });
        let at = self.base + TimeDelta::seconds(secs);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(RELAY_PUBLISHED_AT_HEADER, at.to_rfc3339().parse().unwrap());
        crate::services::tui_prompt_dedupe::clear_claude_session_rotation(self.tmux);
        observe_binding_hook(
            "claude",
            event,
            Some(command),
            Some(session),
            &payload,
            &headers,
        )
    }

    pub fn launch(a: &str, a_path: &Path) -> Self {
        use crate::services::tui_prompt_dedupe as dedupe;
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let state = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        let rotations = dedupe::lock_claude_session_rotations_for_tests();
        dedupe::reset_state_for_tests();
        // An earlier pane's hooks may still wait in the adoption queue this pane shares by name.
        crate::services::claude_tui::hook_server::adoption_retry::reset_deferred_adoptions_for_tests();
        let root = tempfile::tempdir().unwrap();
        p5::set_test_root(Some(root.path()));
        let tmux = "o-superseded-pane";
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let marker = crate::services::tmux_common::session_temp_path(tmux, "spawn_nonce");
        std::fs::write(marker, nonce).unwrap();
        dedupe::register_tmux_channel(tmux, CHANNEL);
        dedupe::register_provider_session("claude", a, tmux);
        let binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: ClaudeTui,
            output_path: a_path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(a.to_owned()),
            last_offset: 0,
            relay_last_offset: None,
        };
        dedupe::register_launched_tmux_runtime_binding(tmux, binding);
        Self {
            tmux,
            a: a.to_owned(),
            base: Utc::now(),
            _root: root,
            _env: env,
            _rotations: rotations,
            _state: state,
            _env_lock: env_lock,
        }
    }

    /// Sends hook `event` naming `session`'s transcript, published `secs` after the launch.
    pub fn send(&self, event: &str, source: Option<&str>, session: &str, path: &Path, secs: i64) {
        use crate::services::claude_tui::hook_server::adoption_retry::adopt_from_hook;
        let payload = serde_json::json!({ "source": source, "transcript_path": path });
        let hook = p5::HookSignal {
            published_at: Some(self.base + TimeDelta::seconds(secs)),
            ..p5::HookSignal::from_payload_for_test(event, &payload)
        };
        // Delivery drains each rotation before the next hook, as a settled pane does.
        crate::services::tui_prompt_dedupe::clear_claude_session_rotation(self.tmux);
        adopt_from_hook(&self.a, session, &hook);
    }

    pub fn bound(&self) -> Option<String> {
        let binding =
            crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(self.tmux);
        binding.and_then(|binding| binding.session_id)
    }
}

#[cfg(unix)]
impl Drop for ProducerPane {
    fn drop(&mut self) {
        p5::set_test_root(None);
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
    }
}

#[cfg(unix)]
pub fn session_row(session: &str) -> Vec<u8> {
    let row = serde_json::json!({"type": "mode", "sessionId": session});
    let mut line = serde_json::to_vec(&row).unwrap();
    line.push(b'\n');
    line
}
