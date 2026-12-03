//! Late binding, transient refusal, rotation and live OFF use the actual managed host.

use super::*;
use crate::config::Config;
use crate::services::tui_o::channel_policy;
use crate::services::tui_o::cutover::{BodyClaim, BodySend, claim_then_send, intake_route};
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

pub(super) const GATEWAY: &str = "late-adopt-gateway";
pub(super) const WORKER: &str = "late-adopt-worker";

pub(super) fn config(foreign: bool) -> Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {
            "enabled": true,
            "instance_id": if foreign { WORKER } else { GATEWAY },
            "gateway_preferred_instance_id": GATEWAY
        },
        "tui_o": {"writer": {"channels": [CHANNEL], "late_adopt": true}},
        "agents": [{"id": "late", "name": "Late", "channels": {
            "claude": {"id": CHANNEL.to_string(), "runtime": "tui"}
        }}]
    }))
    .unwrap()
}

/// Never installs a state by hand: seed the actual temporary store through production code.
pub(super) fn seed(harness: &Harness, foreign: bool) -> test_override::ChannelsGuard {
    let config = config(foreign);
    let snapshot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |channels, _| {
            Ok(channel_policy::stored(
                Some(harness._runtime.path()),
                channels,
            ))
        })
        .unwrap();
    crate::config_live_reload::install(config);
    test_override::force_boot(snapshot)
}

pub(super) struct Legacy {
    pub(super) path: PathBuf,
    pub(super) frontier: AtomicU64,
}

impl LegacyView for Legacy {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, _: &str) -> LegacyCursor {
        LegacyCursor::Bound {
            path: self.path.clone(),
            offset: std::fs::metadata(&self.path).unwrap().len(),
        }
    }

    fn late_cursor(&self, tmux: &str) -> Result<LegacyCursor, String> {
        Ok(self.cursor(tmux))
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        Some(self.frontier.load(Ordering::SeqCst))
    }

    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

pub(super) fn closed() -> Vec<u8> {
    let row = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    format!("{row}\n").into_bytes()
}

struct Late {
    harness: Harness,
    path: PathBuf,
    io: Arc<TestIo>,
    legacy: Arc<Legacy>,
    ready: Arc<Readiness>,
    _boot: test_override::ChannelsGuard,
}

#[tokio::test(start_paused = true)]
async fn late_adopt_preflight_does_not_act_on_facts_from_a_lost_generation() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_preflight_does_not_act_on_facts_from_a_lost_generation"
    )) {
        return;
    }
    let f = Late::new();
    f.io.facts.lock().unwrap().as_mut().unwrap().runner_sessions = 1;
    let gate = f.harness.gate.clone();
    *f.io.on_facts.lock().unwrap() = Some(Box::new(move || gate.lost()));
    let handle = f.start();
    polls(3).await;
    assert!(f.io.calls().contains(&("facts", CHANNEL)));
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    assert!(!init_path(&f.harness, CHANNEL).exists());
    *f.io.facts.lock().unwrap() = Ok(ActivationFacts::default());
    f.harness.gate.acquired();
    let end = f.bind_delivered();
    f.assert_new_once(end).await;
    handle.stop_and_join().await.unwrap();
}

impl Late {
    fn new() -> Self {
        let (harness, path) = fresh(|_| Vec::new());
        harness.gate.acquired();
        let boot = seed(&harness, false);
        let io = TestIo::over(&harness);
        io.late_enabled.store(true, Ordering::SeqCst);
        let legacy = Arc::new(Legacy {
            path: path.clone(),
            frontier: AtomicU64::new(0),
        });
        *io.legacy.lock().unwrap() = Some(legacy.clone());
        Self {
            harness,
            path,
            io,
            legacy,
            ready: Arc::default(),
            _boot: boot,
        }
    }

    fn start(&self) -> ManagedWriterHandle {
        p5::set_test_root(Some(self.harness._runtime.path()));
        let mut handles = start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || HostParts {
                io: self.io.clone(),
                runtime_root: Some(root(&self.harness)),
                gate: self.harness.gate.clone(),
                readiness: self.ready.clone(),
            },
        );
        assert_eq!(handles.len(), 1);
        handles.pop().unwrap()
    }

    fn bind_delivered(&self) -> u64 {
        append(&self.path, &row("late-old", "old delivered payload"));
        append(&self.path, &closed());
        let end = std::fs::metadata(&self.path).unwrap().len();
        self.legacy.frontier.store(end, Ordering::SeqCst);
        let source = source_id_for("s1", &self.path).unwrap();
        p5_log(self.harness._runtime.path(), CHANNEL, &startup(source));
        end
    }

    async fn adopted(&self) {
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
            if self.ready.accepts(CHANNEL) {
                return;
            }
        }
        panic!(
            "same host did not become ready: {:?}, {:?}",
            adoption(CHANNEL),
            self.io.alarms.0.lock().unwrap()
        );
    }

    async fn assert_new_once(&self, end: u64) {
        self.adopted().await;
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        let init = self.harness.store.read_init(CHANNEL).unwrap().unwrap();
        assert_eq!(init.sources[0].delivery_start, end);
        assert!(
            self.harness.port.posts().is_empty(),
            "delivered history was reposted"
        );
        append(&self.path, &row("late-new", "unique new payload"));
        polls(3).await;
        assert_eq!(self.harness.port.posts(), ["unique new payload"]);
    }
}

/// Startup binds of `sources` in order, each `old` naming the one before, as restarts log them.
fn startup_binds(f: &Late, sources: &[SourceId]) {
    let mut log = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let event = p5::BindingEvent {
            seq: index as u64 + 1,
            channel_id: CHANNEL,
            provider: "claude".into(),
            tmux_session: "tmux".into(),
            execution_nonce: None,
            old: index.checked_sub(1).map(|before| sources[before].clone()),
            new: p5::BindingTarget::Source(source.clone()),
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        log.extend(serde_json::to_vec(&event).unwrap());
        log.push(b'\n');
    }
    p5_log(f.harness._runtime.path(), CHANNEL, &log);
}

/// A delivered transcript of its own, as one restart left it.
fn delivered_elsewhere(f: &Late, name: &str, session: &str) -> SourceId {
    let path = f.harness._runtime.path().join(format!("{name}.jsonl"));
    std::fs::write(
        &path,
        [row(name, "delivered before a restart"), closed()].concat(),
    )
    .unwrap();
    source_id_for(session, &path).unwrap()
}

/// A log of `rows` restarts logged before this process: one new transcript each, the second with
/// an empty session id, the current one last with Legacy's frontier at its end.
fn restarted(f: &Late, rows: usize) -> (Vec<SourceId>, u64) {
    let mut sources: Vec<SourceId> = (1..rows)
        .map(|index| {
            let session = if index == 2 {
                String::new()
            } else {
                format!("s{index}")
            };
            delivered_elsewhere(f, &format!("restart-{index}"), &session)
        })
        .collect();
    append(&f.path, &row("late-old", "old delivered payload"));
    append(&f.path, &closed());
    let end = std::fs::metadata(&f.path).unwrap().len();
    f.legacy.frontier.store(end, Ordering::SeqCst);
    sources.push(source_id_for(&format!("s{rows}"), &f.path).unwrap());
    startup_binds(f, &sources);
    (sources, end)
}
