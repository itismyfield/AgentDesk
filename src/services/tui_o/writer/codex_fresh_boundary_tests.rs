//! A Codex source an Unknown bind held is owed from 0 only when its own fresh execution proves it.

use crate::services::session_host;
use std::time::SystemTime;

use super::*;
use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};
use crate::services::tui_o::writer::rotation::{Owe, Sources};
use crate::services::tui_o::writer::suspension::Suspension;
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, PreparedIncarnation, stable_host_identity,
};

const PROMPT: &str = "  e2e codex prompt\n첫 입력  ";
const ANSWERS: [&str; 4] = [
    "e2e answer one",
    "e2e answer two",
    "e2e answer three",
    "e2e answer four",
];
const OPERATOR: &str = "\"operator\":\"codex_fresh_launch\"";

type FreshWriter = ChannelWriter<FakePort, Arc<FakeLease>, Arc<AlarmRouter>>;

struct Env {
    _env: (tempfile::TempDir, [crate::config::TestEnvVarGuard; 2]),
    _host: crate::config::TestEnvVarGuard,
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn env() -> Env {
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let env =
        crate::services::tui_prompt_dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        std::ffi::OsStr::new("codex-fresh-boundary-host"),
    );
    Env {
        _env: env,
        _host: host,
        _lock: lock,
    }
}

fn digest(text: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(text.as_bytes()))
}

fn json_line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn meta(session: &str, created: chrono::DateTime<Utc>) -> Vec<u8> {
    let at = created.to_rfc3339();
    json_line(serde_json::json!({"type": "session_meta", "timestamp": at,
        "payload": {"id": session, "timestamp": at, "cwd": "/", "source": "cli",
            "originator": "codex_cli_rs"}}))
}

fn message(role: &str, id: &str, text: &str) -> Vec<u8> {
    let kind = if role == "user" {
        "input_text"
    } else {
        "output_text"
    };
    json_line(
        serde_json::json!({"type": "response_item", "timestamp": Utc::now().to_rfc3339(),
        "payload": {"type": "message", "role": role, "id": id,
            "content": [{"type": kind, "text": text}]}}),
    )
}

/// Four turns, the first opened by the launch prompt, each answered once.
fn turns() -> Vec<u8> {
    let mut body = Vec::new();
    for (index, answer) in ANSWERS.iter().enumerate() {
        let prompt = if index == 0 {
            PROMPT.to_string()
        } else {
            format!("turn {index}")
        };
        body.extend(message("user", &format!("user-{index}"), &prompt));
        body.extend(message("assistant", &format!("answer-{index}"), answer));
    }
    body
}

fn rollout(root: &Path, label: &str, session: &str, bytes: &[u8]) -> (PathBuf, SourceId) {
    let path = root.join(format!("rollout-{label}-{session}.jsonl"));
    std::fs::write(&path, bytes).unwrap();
    let source = source_id_for(session, &path).unwrap();
    (path, source)
}

fn session() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string()
}

fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn launched(root: &Path, nonce: &str, change: impl FnOnce(&mut BindingContext)) -> PathBuf {
    let mut context = BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: Utc::now() - chrono::TimeDelta::seconds(5),
        execution_nonce: nonce.into(),
        tmux_session: "tmux".into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: stable_host_identity(),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(root.to_path_buf()),
        first_prompt_digest: Some(digest(PROMPT)),
        source_policy: Some("shadow".into()),
        resume_start: None,
    };
    change(&mut context);
    PreparedIncarnation::create(context).unwrap().path
}

fn codex_bind(
    seq: u64,
    old: Option<&SourceId>,
    new: &SourceId,
    cause: BindingCause,
    nonce: &str,
) -> BindingEvent {
    let mut event = hop_at(seq, "tmux", old, new, cause, "");
    event.provider = ShadowProvider::Codex;
    event.execution_nonce = nonce.into();
    event
}

fn ledger_text(harness: &Harness) -> String {
    let path = (harness._runtime.path().join("o_store"))
        .join(CHANNEL.to_string())
        .join("ledger.jsonl");
    std::fs::read_to_string(path).unwrap()
}

fn resolutions(harness: &Harness) -> usize {
    ledger_text(harness)
        .matches("\"boundary_resolved\"")
        .count()
}

fn boundary(harness: &Harness, source: &SourceId) -> Boundary {
    harness
        .channel()
        .rotation()
        .unwrap()
        .link(source)
        .unwrap()
        .boundary
        .clone()
}

fn held() -> Boundary {
    Boundary::Pending {
        candidates: vec![0],
    }
}

/// An adopted source I bound at seq 1, then O bound by a Startup of another execution at seq 2,
/// so O holds a link of its own as the incident's predecessor did.
fn adopted_then_startup() -> (Harness, Arc<FakeBindings>, SourceId, SourceId) {
    let mut init = None;
    let harness = Harness::build_channel(CHANNEL, |root| {
        let root = root.canonicalize().unwrap();
        let body = [
            meta(&session(), Utc::now()),
            message("assistant", "before", "before"),
        ];
        let (path, source) = rollout(&root, "init", &session(), &body.concat());
        let bytes = std::fs::read(&path).unwrap();
        init = Some(source.clone());
        vec![InitSource {
            source_id: source,
            delivery_start: bytes.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&bytes)),
        }]
    });
    let init = init.unwrap();
    let id = session();
    let root = init.path.parent().unwrap().to_path_buf();
    let (_, old) = rollout(&root, "old", &id, &meta(&id, Utc::now()));
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(codex_bind(1, None, &init, BindingCause::Startup, &nonce()));
    bindings.commit(codex_bind(
        2,
        Some(&init),
        &old,
        BindingCause::Startup,
        &nonce(),
    ));
    (harness, bindings, init, old)
}

/// A writer reporting to its own health, with the Sources, deriver and collector of one process.
struct Engine {
    health: Arc<AlarmHealth>,
    writer: FreshWriter,
    sources: Sources<FakeBindings>,
    deriver: UnitDeriver,
    owed: VecDeque<Derived>,
}

impl Engine {
    fn start(harness: &Harness, bindings: &Arc<FakeBindings>, provider: ShadowProvider) -> Self {
        Self::start_with(harness, bindings, provider, Suspension::default())
    }

    fn start_with(
        harness: &Harness,
        bindings: &Arc<FakeBindings>,
        provider: ShadowProvider,
        suspension: Suspension,
    ) -> Self {
        let health = Arc::new(AlarmHealth::default());
        let router = Arc::new(AlarmRouter::new(None, None, Arc::clone(&health)));
        let writer = ChannelWriter::new(
            harness.channel(),
            Arc::clone(&harness.gate),
            Arc::clone(&harness.port),
            Arc::clone(&harness.lease),
            router,
        );
        let sources =
            Sources::new(CHANNEL, provider, Arc::clone(bindings)).with_suspension(suspension);
        let deriver = UnitDeriver::new(CHANNEL, provider);
        Self {
            health,
            writer,
            sources,
            deriver,
            owed: VecDeque::new(),
        }
    }

    fn resume(&mut self) -> Result<(), WriterAlarm> {
        let (writer, deriver, owed) = (&mut self.writer, &mut self.deriver, &mut self.owed);
        self.sources
            .resume_at(writer, deriver, owed, SystemTime::now())?;
        self.sources.follow(writer)
    }

    fn capture(&mut self) {
        let (writer, deriver, owed) = (&mut self.writer, &mut self.deriver, &mut self.owed);
        self.sources.follow(writer).unwrap();
        self.sources.capture(writer, deriver, owed).unwrap();
    }

    async fn deliver(&mut self) {
        while let Some(item) = self.owed.pop_front() {
            assert_eq!(self.writer.deliver(&item).await, Step::Done, "{item:?}");
        }
    }

    fn pending_health(&self) -> bool {
        let reason = format!("tui_o:boundary_pending:{CHANNEL}");
        self.health
            .current_at(std::time::Instant::now())
            .contains(&reason)
    }
}

/// The incident disk: old source O, then F held by an Unknown bind while its context was
/// unreadable, its four answers spooled, retired after a proven hop to N.
struct Ops {
    harness: Harness,
    bindings: Arc<FakeBindings>,
    root: PathBuf,
    fresh_path: PathBuf,
    fresh: SourceId,
    fresh_nonce: String,
    context: PathBuf,
}

impl Ops {
    fn new(
        change: impl FnOnce(&mut BindingContext),
        fresh_meta: Option<chrono::DateTime<Utc>>,
    ) -> Self {
        let (harness, bindings, _, old) = adopted_then_startup();
        let root = old.path.parent().unwrap().to_path_buf();
        let fresh_nonce = nonce();
        let context = launched(&root, &fresh_nonce, change);
        let id = session();
        let created = fresh_meta.unwrap_or_else(Utc::now);
        let (fresh_path, fresh) =
            rollout(&root, "fresh", &id, &[meta(&id, created), turns()].concat());
        let next_id = session();
        let (_, next) = rollout(&root, "next", &next_id, &meta(&next_id, Utc::now()));
        bindings.commit(codex_bind(
            3,
            Some(&old),
            &fresh,
            BindingCause::Unknown,
            &fresh_nonce,
        ));
        harness.gate.acquired();
        let ops = Self {
            harness,
            bindings,
            root,
            fresh_path,
            fresh,
            fresh_nonce,
            context,
        };
        ops.hidden(|| {
            let mut engine = Engine::start(&ops.harness, &ops.bindings, ShadowProvider::Codex);
            engine.resume().unwrap();
            engine.capture();
            ops.bindings.commit(codex_bind(
                4,
                Some(&ops.fresh),
                &next,
                BindingCause::Startup,
                &nonce(),
            ));
            engine.capture();
        });
        let mut store = ops.harness.channel();
        let mut rotation = store.rotation().unwrap();
        let hop = rotation
            .successors
            .get_mut(&source_key(&ops.fresh))
            .unwrap();
        assert_eq!(hop.drain_to, Some(len(&ops.fresh_path)));
        hop.proof = Some(4);
        store.write_rotation(&rotation).unwrap();
        store.set_retired(&ops.fresh, true).unwrap();
        let link = rotation.link(&old).unwrap();
        assert_eq!((link.seq, &link.boundary), (2, &Boundary::Owed { from: 0 }));
        let hop = &rotation.successors[&source_key(&old)];
        assert_eq!(hop.proof, None);
        assert_eq!(hop.drain_to, Some(len(&old.path)));
        assert_eq!(store.cursor(&old).unwrap().captured_through, len(&old.path));
        assert_eq!(boundary(&ops.harness, &ops.fresh), held());
        assert_eq!(resolutions(&ops.harness), 0);
        ops
    }

    /// Runs `run` while F's execution context cannot be read.
    fn hidden(&self, run: impl FnOnce()) {
        let aside = self.context.with_extension("aside");
        std::fs::rename(&self.context, &aside).unwrap();
        run();
        std::fs::rename(&aside, &self.context).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn the_incident_store_is_owed_from_zero_on_deploy_and_posts_each_answer_once() {
    let _env = env();
    let ops = Ops::new(|_| {}, None);
    let mut engine = Engine::start(&ops.harness, &ops.bindings, ShadowProvider::Codex);
    engine.resume().unwrap();
    assert_eq!(
        boundary(&ops.harness, &ops.fresh),
        Boundary::Owed { from: 0 }
    );
    assert_eq!(resolutions(&ops.harness), 1);
    assert!(ledger_text(&ops.harness).contains(OPERATOR));
    assert!(!engine.pending_health());
    engine.deliver().await;
    assert_eq!(ops.harness.port.posts(), ANSWERS);

    // A new process replays the spool against the ledger and owes nothing again.
    drop(engine);
    let mut engine = Engine::start(&ops.harness, &ops.bindings, ShadowProvider::Codex);
    engine.resume().unwrap();
    assert!(engine.owed.is_empty(), "delivered work is not owed again");
    engine.deliver().await;
    assert_eq!(ops.harness.port.posts(), ANSWERS);
    assert_eq!(resolutions(&ops.harness), 1);
    assert!(!engine.pending_health());
}

#[tokio::test(start_paused = true)]
async fn a_resolution_logged_before_a_crash_is_applied_without_a_second_entry() {
    let _env = env();
    let ops = Ops::new(|_| {}, None);
    ops.harness
        .store
        .seed_boundary_resolved(CHANNEL, &ops.fresh, 0)
        .unwrap();
    let mut engine = Engine::start(&ops.harness, &ops.bindings, ShadowProvider::Codex);
    engine.resume().unwrap();
    assert_eq!(
        boundary(&ops.harness, &ops.fresh),
        Boundary::Owed { from: 0 }
    );
    assert_eq!(resolutions(&ops.harness), 1);
    assert!(!ledger_text(&ops.harness).contains(OPERATOR));
    engine.deliver().await;
    assert_eq!(ops.harness.port.posts(), ANSWERS);
}

/// I adopted and O bound, then `prior` events and F's bind by `cause` in F's own execution,
/// replacing whichever source was bound last.
struct Rebound {
    harness: Harness,
    bindings: Arc<FakeBindings>,
    init: SourceId,
    old: SourceId,
    fresh: SourceId,
}

type Prior = fn(&Path, &SourceId, &SourceId, &str) -> Vec<BindingEvent>;

fn rebound(prior: Prior, cause: BindingCause, change: fn(&mut BindingContext)) -> Rebound {
    let (harness, bindings, init, old) = adopted_then_startup();
    let root = old.path.parent().unwrap().to_path_buf();
    let fresh_nonce = nonce();
    launched(&root, &fresh_nonce, change);
    let id = session();
    let (_, fresh) = rollout(
        &root,
        "fresh",
        &id,
        &[meta(&id, Utc::now()), turns()].concat(),
    );
    let (mut seq, mut last) = (3, old.clone());
    for mut event in prior(&root, &init, &old, &fresh_nonce) {
        if let BindingRecord::Bound {
            new: BindingTarget::Source(new),
            ..
        } = &event.record
        {
            last = new.clone();
        }
        event.seq = seq;
        bindings.commit(event);
        seq += 1;
    }
    bindings.commit(codex_bind(seq, Some(&last), &fresh, cause, &fresh_nonce));
    harness.gate.acquired();
    Rebound {
        harness,
        bindings,
        init,
        old,
        fresh,
    }
}

fn first(_: &Path, _: &SourceId, _: &SourceId, _: &str) -> Vec<BindingEvent> {
    Vec::new()
}

/// Records each owed record's source and range, so a re-derivation shows up even when its unit
/// is sealed.
#[derive(Default)]
struct Ranges {
    ranges: Vec<(PathBuf, u64, u64)>,
    derived: VecDeque<Derived>,
}

impl Owe for Ranges {
    fn owe(&mut self, source: &SourceId, record: &CapturedRecord, derived: Vec<Derived>) {
        self.ranges
            .push((source.path.clone(), record.start, record.end));
        self.derived.extend(derived);
    }

    fn finish_replay(
        &mut self,
        ledger: &crate::services::tui_o::store::ledger::LedgerState,
    ) -> crate::services::tui_o::writer::ReplaySummary {
        self.derived.finish_replay(ledger)
    }
}
