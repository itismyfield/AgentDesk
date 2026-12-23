use super::*;

#[path = "notice_absorbed_tests.rs"]
mod absorbed;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_o::writer::WriterConfig;
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, NoticeOwner, Snapshot, spawn_native,
};
use crate::services::tui_o::writer::input_facts::native::Observation;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_prompt_dedupe::binding_events as p5;
use chrono::TimeDelta;

type Run = tokio::task::JoinHandle<Option<crate::services::tui_o::writer::deliver::StopCause>>;

/// Production derives notices only on a confirmed channel, and these tests share `CHANNEL`.
static TURNS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn source_of(path: &std::path::Path) -> crate::services::tui_o::shadow::SourceId {
    crate::services::tui_o::shadow::binding_reader::source_id_for("native", path).unwrap()
}

fn begin(runtime: &std::path::Path, path: &std::path::Path, logical: &str) -> (OStore, impl Sized) {
    let source = source_of(path);
    let binding = bind(
        runtime,
        CHANNEL,
        &source,
        logical,
        "73320000000000000000000000000095",
    );
    let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime)
        .unwrap()
        .unwrap();
    era(&o, &source);
    (o, binding)
}

/// The previous build captured and delivered without any notice projection.
async fn old_build(o: &OStore, port: &Arc<Port>) {
    let mut actor = host(o, port.clone(), Alarms::default(), u64::MAX);
    *actor.deriver_mut_for_test() = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    resume(&mut actor);
    actor.read_sources_for_test();
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
}

/// A notice the legacy hook posted for `prompt`.
fn legacy(port: &Port, prompt: &str) -> u64 {
    let mut messages = port.messages.lock().unwrap();
    let id = 1000 + messages.len() as u64;
    messages.push(SeenMessage {
        id,
        author_id: 42,
        content: crate::services::discord::input_notice_content(prompt).unwrap(),
    });
    id
}

fn notice(prompt: &str) -> String {
    crate::services::discord::input_notice_content(prompt).unwrap()
}

/// Runs the production actor loop with the production deriver until `stop` is sent.
fn spawn(o: &OStore, port: Arc<Port>) -> (watch::Sender<bool>, Run) {
    let store = o
        .open_channel(&o.read_era().unwrap().unwrap(), CHANNEL)
        .unwrap()
        .unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let writer = ChannelWriter::new(store, gate, port, Lease, Alarms::default());
    let bindings = Arc::new(ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude));
    let (stop, stopped) = watch::channel(false);
    let run = tokio::spawn(crate::services::tui_o::writer::actor::run_channel_at(
        writer,
        ShadowProvider::Claude,
        bindings,
        stopped,
        chrono::Utc::now(),
    ));
    (stop, run)
}

async fn settle(port: &Port, posts: usize) {
    for _ in 0..3000 {
        if port.posts.lock().unwrap().len() >= posts {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Further polls must not add anything once the expected POSTs landed.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
}

async fn finish((stop, run): (watch::Sender<bool>, Run)) {
    stop.send_replace(true);
    run.await.unwrap();
}

fn notices(o: &OStore) -> crate::services::tui_o::store::ledger::input_notices::NoticeState {
    let store = o
        .open_channel(&o.read_era().unwrap().unwrap(), CHANNEL)
        .unwrap()
        .unwrap();
    store.ledger().input_notices().clone()
}

fn debt_candidates(
    state: &crate::services::tui_o::store::ledger::input_notices::NoticeState,
    id: &str,
) -> Option<Vec<u64>> {
    let key = input_key(id);
    let (record, _) = (state.evidence.iter()).find(|(_, e)| e.unit_key.as_ref() == Some(&key))?;
    Some(state.unresolved.get(record)?.candidates.clone())
}

fn append_value(path: &std::path::Path, value: serde_json::Value) {
    append(path, format!("{value}\n").as_bytes());
}

fn queued_command(
    physical_uuid: &str,
    source_uuid: &str,
    prompt: &str,
    mode: &str,
    origin: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "attachment",
        "uuid": physical_uuid,
        "sessionId": "native",
        "renderedRole": "system",
        "isSidechain": false,
        "attachment": {
            "type": "queued_command",
            "commandMode": mode,
            "origin": {"kind": origin},
            "humanTurn": true,
            "source_uuid": source_uuid,
            "delivery_id": format!("delivery-{physical_uuid}"),
            "prompt": prompt
        }
    })
}

async fn capture_and_deliver(actor: &mut Host) {
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
    assert!(!actor.writer_for_test().is_stopped());
}

#[tokio::test(start_paused = true)]
async fn absorbed_human_command_posts_one_writer_notice_across_restart() {
    let _turns = TURNS.lock().await;
    // The hand-off check reads the migration record under the process runtime root.
    let guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = guard.path();
    let path = runtime.join("native.jsonl");
    std::fs::write(&path, b"").unwrap();
    let (o, _binding) = begin(runtime, &path, "absorbed-notice-pane");
    let port = Arc::new(Port::default());
    let _confirmed = TestConfirmation::new(CHANNEL);
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    start_migration(&mut actor);
    resume(&mut actor);
    assert!(crate::services::tui_o::writer::input_notices::writer_posts(
        CHANNEL,
        ShadowProvider::Claude
    ));

    let prompt = "질문 하나 더";
    let command = queued_command("attachment-id", "input-id", prompt, "prompt", "human");
    assert!(!command.to_string().contains("\"user\""));
    append_value(
        &path,
        serde_json::json!({
            "type": "queue-operation", "operation": "enqueue", "content": prompt
        }),
    );
    capture_and_deliver(&mut actor).await;
    assert!(port.posts.lock().unwrap().is_empty());

    append_value(&path, command);
    capture_and_deliver(&mut actor).await;
    assert_eq!(*port.posts.lock().unwrap(), [notice(prompt)]);
    assert_eq!(notice_evidence(&mut actor, &input_key("input-id")), 1);

    drop(actor);
    let mut restarted = host(&o, port.clone(), Alarms::default(), u64::MAX);
    resume(&mut restarted);
    capture_and_deliver(&mut restarted).await;
    assert_eq!(*port.posts.lock().unwrap(), [notice(prompt)]);
    let key = input_key("input-id");
    let ledger = restarted.writer_mut_for_test().store().ledger();
    let (_, saved) = ledger.latest_piece(&key, 0).expect("notice was prepared");
    assert!(matches!(
        saved.outcome,
        Some(crate::services::tui_o::store::ledger::PieceOutcome::Posted(
            _
        ))
    ));
    assert!(ledger.violation().is_none());
}

#[tokio::test(start_paused = true)]
async fn first_activation_freezes_the_gap_before_resume_and_notices_each_new_input_once() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let old = [row("old", "old input"), body("old-body", "old answer")].concat();
    std::fs::write(&path, &old).unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "activation-pane");
    let port = Arc::new(Port::default());
    legacy(&port, "old input");
    // The old hook announced a queued input while the previous turn ran, before its answer.
    let announced = legacy(&port, "announced gap input");
    old_build(&o, &port).await;
    assert_eq!(*port.posts.lock().unwrap(), ["old answer"]);
    // The queued input's row lands after the old writer stopped; the next one had no hook at all.
    append(&path, &row("gap", "announced gap input"));
    append(&path, &row("silent", "silent gap input"));
    append(&path, &body("gap-body", "gap answer"));
    let frozen_upper = std::fs::metadata(&path).unwrap().len();

    let _confirmed = TestConfirmation::new(CHANNEL);
    let first = spawn(&o, port.clone());
    settle(&port, 3).await;
    append(&path, &row("after", "input after activation"));
    settle(&port, 4).await;
    finish(first).await;
    let posted = port.posts.lock().unwrap().clone();
    assert_eq!(posted.len(), 4, "{posted:?}");
    assert_eq!(posted[0], "old answer");
    for (expected, count) in [
        (notice("silent gap input"), 1),
        ("gap answer".into(), 1),
        (notice("input after activation"), 1),
        (notice("announced gap input"), 0),
    ] {
        assert_eq!(posted.iter().filter(|p| **p == expected).count(), count);
    }
    let state = notices(&o);
    let snapshot = state.migration.clone().unwrap();
    assert_eq!(
        snapshot.sources,
        [MigrationSource {
            source: source_of(&path),
            lower: old.len() as u64,
            upper: frozen_upper,
            prefix_hash: hex::encode(Sha256::digest(&old)),
        }]
    );
    assert_eq!(
        debt_candidates(&state, "gap"),
        Some(vec![announced]),
        "an announced gap input stays migration debt, never reposted nor settled"
    );
    assert_eq!(state.unresolved.len(), 1);
    assert!(state.imported.is_empty());

    let again = spawn(&o, port.clone());
    settle(&port, 5).await;
    finish(again).await;
    assert_eq!(
        port.posts.lock().unwrap().len(),
        4,
        "a restart re-posts no notice or Body"
    );
    assert_eq!(
        notices(&o).migration.as_ref(),
        Some(&snapshot),
        "a later boot keeps the first frozen cohort"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_binding_log_holds_the_first_freeze_and_resume_without_halting() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    std::fs::write(
        &path,
        [row("old", "old input"), body("old-body", "old answer")].concat(),
    )
    .unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "unreadable-log-pane");
    let port = Arc::new(Port::default());
    legacy(&port, "old input");
    old_build(&o, &port).await;
    append(&path, &row("gap", "gap input"));
    append(&path, &body("gap-body", "gap answer"));
    let log = (runtime.path())
        .join(crate::services::tui_prompt_dedupe::binding_events::BINDING_EVENTS_DIR)
        .join(format!("{CHANNEL}.log"));
    let intact = std::fs::read(&log).unwrap();
    append(&log, b"{unreadable\n");

    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, 2).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        ["old answer"],
        "nothing past the old cursor is captured before the cohort is frozen"
    );
    std::fs::write(&log, &intact).unwrap();
    settle(&port, 3).await;
    finish(run).await;
    let posted = port.posts.lock().unwrap().clone();
    assert_eq!(posted.len(), 3, "{posted:?}");
    assert!(posted.contains(&notice("gap input")) && posted.contains(&"gap answer".into()));
    assert!(notices(&o).migration.is_some());
}

/// A native input row written at `at`, as Claude stamps each transcript row.
fn stamped(id: &str, prompt: &str, at: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    let mut b = serde_json::to_vec(&serde_json::json!({
        "type":"user","uuid":id,"timestamp":at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "message":{"role":"user","content":prompt}
    }))
    .unwrap();
    b.push(b'\n');
    b
}

fn past() -> chrono::DateTime<chrono::Utc> {
    "2026-10-19T06:57:08.000Z".parse().unwrap()
}

/// After the deploy, past the instant the writer froze its cohort.
fn later() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::TimeDelta::seconds(1)
}

/// Records what the hook proposes for `path` in `logical`: a Pending until its file exists.
fn propose(path: &std::path::Path, logical: &str, cause: p5::BindingCause) {
    let proposal = p5::Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: logical,
        session_id: Some("native"),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(cause),
        hook: None,
    };
    assert_eq!(
        p5::record_source(&proposal).unwrap(),
        p5::Committed::Appended
    );
}

fn freeze(actor: &mut Host, source: &SourceId) {
    freeze_at(actor, source, 2);
}

fn freeze_at(actor: &mut Host, source: &SourceId, binding_checkpoint: u64) {
    let snapshot = MigrationSnapshot {
        sources: vec![MigrationSource {
            source: source.clone(),
            lower: 0,
            upper: 0,
            prefix_hash: hex::encode(Sha256::digest(b"")),
        }],
        binding_checkpoint,
        history: MigrationHistory::Fixed {
            lower: 10,
            upper: 10,
        },
    };
    let entry = Box::new(NoticeEntry::MigrationStarted { snapshot });
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice { entry })
        .unwrap();
}

#[derive(Clone, Copy, PartialEq)]
enum Return {
    Regrow,
    Resume,
}

/// The old build follows a new transcript and retires the drained one, keeping its spool; with
/// `released`, the released build already froze a cohort that left the retired source out.
async fn retired_before_the_deploy(released: bool, back: Return) {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let old = [
        stamped(
            "old",
            "[User: ann (ID: 1111111111111111101)] old discord input",
            past(),
        ),
        body("old-body", "old answer"),
    ];
    let first_row: serde_json::Value = serde_json::from_slice(&old[0]).unwrap();
    assert!(
        first_row["message"]["content"].as_str()
            == Some("[User: ann (ID: 1111111111111111101)] old discord input"),
        "the retired transcript must start with the synthetic Discord input"
    );
    std::fs::write(&path, old.concat()).unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "retired-pane");
    let port = Arc::new(Port::default());
    old_build(&o, &port).await;
    let next = runtime.path().join("next.jsonl");
    std::fs::write(&next, b"").unwrap();
    let _next_binding = bind(
        runtime.path(),
        CHANNEL,
        &source_of(&next),
        "retired-pane-next",
        "73320000000000000000000000000097",
    );
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    *actor.deriver_mut_for_test() = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    resume(&mut actor);
    actor.read_sources_for_test();
    (actor.writer_mut_for_test().store())
        .set_retired(&source_of(&path), true)
        .unwrap();
    if released {
        freeze(&mut actor, &source_of(&next));
    }
    drop(actor);

    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, 1).await;
    append(
        &next,
        &stamped("after", "terminal input after the deploy", later()),
    );
    settle(&port, 2).await;
    if back == Return::Resume {
        propose(&path, "retired-pane-next", p5::BindingCause::Resume);
    }
    append(
        &path,
        &stamped("back", "input on the transcript taken up again", later()),
    );
    settle(&port, 3).await;
    finish(run).await;
    let expected = [
        "old answer".to_string(),
        notice("terminal input after the deploy"),
        notice("input on the transcript taken up again"),
    ];
    assert_eq!(
        *port.posts.lock().unwrap(),
        expected,
        "a retired source's retained input is not announced again"
    );

    let again = spawn(&o, port.clone());
    settle(&port, expected.len() + 1).await;
    finish(again).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        expected,
        "a restart posts nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn a_source_the_old_build_retired_never_backfills_its_retained_inputs_as_notices() {
    retired_before_the_deploy(false, Return::Regrow).await;
}

#[tokio::test(start_paused = true)]
async fn a_source_the_released_build_left_out_announces_new_input_after_a_resume() {
    retired_before_the_deploy(true, Return::Resume).await;
}

const PANE: &str = "expiry-notice-pane";
const EXPIRED: &str = "output_expired";
const SENT: &str = "input_notice_source";
const RUNNING: &str = "733200000000000000000000000000b3";

type Reply<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

struct Sent {
    binding_seq: u64,
    row: &'static str,
}

impl EvidencePort for Sent {
    fn notice_owner(
        &self,
        origin: &NoticeOrigin,
        _: &str,
        input_uuid: &str,
        _: Option<&str>,
    ) -> Result<NoticeOwner, String> {
        let bound = (origin.binding_seq, origin.execution_nonce.as_str());
        let sent = bound == (self.binding_seq, RUNNING) && input_uuid == self.row;
        Ok(if sent {
            NoticeOwner::Injected
        } else {
            NoticeOwner::Unowned
        })
    }

    fn snapshot(&self, _: NoticeOrigin) -> Reply<'_, Result<Snapshot, String>> {
        Box::pin(async {
            Ok(Snapshot {
                generation: 1,
                registrations: Default::default(),
                registry_revisions: vec![1],
                has_open_barrier: false,
            })
        })
    }

    fn offer(
        &self,
        _: Observation,
        _: Observation,
        _: usize,
        _: NoticeOrigin,
    ) -> Reply<'_, Result<bool, String>> {
        Box::pin(async { Err("nothing is registered".into()) })
    }

    fn retry(&self) -> Reply<'_, ()> {
        Box::pin(async {})
    }
}

fn opened(o: &OStore) -> crate::services::tui_o::store::ChannelStore {
    let era = o.read_era().unwrap().unwrap();
    o.open_channel(&era, CHANNEL).unwrap().unwrap()
}

fn closed_as(o: &OStore, id: &str) -> Option<String> {
    let store = opened(o);
    store.ledger().excluded(&input_key(id)).map(str::to_owned)
}

type Launch = (&'static str, TimeDelta, p5::BindingTarget);

fn launched(source: &SourceId, executions: Vec<Launch>) {
    let log = p5::log_path(CHANNEL).unwrap().unwrap();
    let mut event: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&log).unwrap()).unwrap();
    let now = chrono::Utc::now();
    let mut lines = String::new();
    for (seq, (nonce, ago, target)) in (1_u64..).zip(executions) {
        event["seq"] = seq.into();
        event["execution_nonce"] = nonce.into();
        event["committed_at"] = (now - ago).to_rfc3339().into();
        event["new"] = serde_json::json!(target);
        lines.push_str(&format!("{event}\n"));
        event["old"] = serde_json::json!(source);
        event["cause"] = "resume".into();
    }
    std::fs::write(&log, lines).unwrap();
    p5::forget_channel_for_tests(CHANNEL);
}

fn on_herdr() -> impl Sized {
    crate::config::session_hosts::force_for_test(Some("node"), &[(CHANNEL, "node")])
}

fn age_spool(runtime: &std::path::Path, source: &SourceId, days: u64) {
    use crate::services::tui_o::store::{SPOOL_DIR, STORE_DIR_NAME, spool::source_key};

    let store = runtime.join(STORE_DIR_NAME).join(CHANNEL.to_string());
    let written = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86400);
    let mut aged = 0;
    for entry in std::fs::read_dir(store.join(SPOOL_DIR)).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with(&source_key(source)) && name.ends_with(".seg") {
            let segment = std::fs::File::open(&path).unwrap();
            segment.set_modified(written).unwrap();
            aged += 1;
        }
    }
    assert!(aged > 0, "[setup] the source has a spool");
}

fn running(nonce: &str) {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};

    let owner = test_support::owner(&CHANNEL.to_string());
    let mut stored = test_support::record(&owner, nonce, HostedState::Bound);
    let location = stored.location.as_mut().unwrap();
    location.execution_node = "node".into();
    location.endpoint_config_key = "node-endpoint".into();
    location.socket_addr = "/adk/herdr/agentdesk.sock".into();
    assert!(session_host::restore_execution_fence(&stored));
}

async fn left_behind(days: u64, expected: usize) -> (Vec<String>, Option<String>, [usize; 2]) {
    left_behind_with(row("old-input", "old input"), days, expected).await
}

async fn left_behind_with(
    old: Vec<u8>,
    days: u64,
    expected: usize,
) -> (Vec<String>, Option<String>, [usize; 2]) {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = guard.path();
    let (path, next) = (runtime.join("native.jsonl"), runtime.join("next.jsonl"));
    std::fs::write(&path, b"").unwrap();
    let (o, _binding) = begin(runtime, &path, PANE);
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    freeze_at(&mut actor, &source_of(&path), 0);
    resume(&mut actor);
    append(&path, &old);
    actor.read_sources_for_test();
    let owed = actor.undelivered_for_test(0).unwrap().notice_owed;
    assert_eq!(owed, 1, "[setup] unposted");
    drop(actor);
    std::fs::write(&next, row("new-input", "new input")).unwrap();
    let _next_binding = bind(
        runtime,
        CHANNEL,
        &source_of(&next),
        "expiry-notice-pane-next",
        "73320000000000000000000000000097",
    );
    let sources = [source_of(&path), source_of(&next)];
    age_spool(runtime, &sources[0], days);
    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, expected).await;
    finish(run).await;
    assert_eq!(closed_as(&o, "new-input"), None);
    let store = opened(&o);
    let posts = port.posts.lock().unwrap().clone();
    let retained = sources.each_ref().map(|s| store.retained_segments(s));
    (posts, closed_as(&o, "old-input"), retained)
}

#[tokio::test(start_paused = true)]
async fn an_undelivered_notice_of_an_ended_source_closes_at_seven_days_without_a_post() {
    let _turns = TURNS.lock().await;
    let both = vec![notice("old input"), notice("new input")];
    assert_eq!(left_behind(6, 2).await, (both, None, [1, 1]));
    let closed = Some(EXPIRED.to_owned());
    let latest = vec![notice("new input")];
    assert_eq!(left_behind(8, 1).await, (latest, closed, [0, 1]));
}

#[tokio::test(start_paused = true)]
async fn a_withheld_notice_stops_pinning_its_ended_source_at_seven_days() {
    let _turns = TURNS.lock().await;
    let _hosts = on_herdr();
    assert_eq!(left_behind(6, 0).await, (Vec::new(), None, [1, 1]));
    let closed = Some(EXPIRED.to_owned());
    assert_eq!(left_behind(8, 0).await, (Vec::new(), closed, [0, 1]));
}

#[tokio::test(start_paused = true)]
async fn a_row_without_a_uuid_stops_pinning_its_ended_source_at_seven_days() {
    let _turns = TURNS.lock().await;
    let mut unkeyed: serde_json::Value =
        serde_json::from_slice(&row("old-input", "old input")).unwrap();
    unkeyed.as_object_mut().unwrap().remove("uuid");
    let old = format!("{unkeyed}\n").into_bytes();
    let latest = vec![notice("new input")];
    let younger = left_behind_with(old.clone(), 6, 1).await;
    assert_eq!(younger, (latest.clone(), None, [1, 1]));
    let ended = left_behind_with(old, 8, 1).await;
    assert_eq!(ended, (latest, None, [0, 1]));
}

#[tokio::test(start_paused = true)]
async fn an_old_row_of_a_younger_ended_source_closes_only_with_its_source() {
    let _turns = TURNS.lock().await;
    let last_week = chrono::Utc::now() - TimeDelta::days(8);
    let old = stamped("old-input", "old input", last_week);
    let latest = vec![notice("new input")];
    let younger = left_behind_with(old.clone(), 6, 1).await;
    assert_eq!(younger, (latest.clone(), None, [1, 1]));
    let ended = left_behind_with(old, 8, 1).await;
    assert_eq!(ended, (latest, Some(EXPIRED.to_owned()), [0, 1]));
}

async fn announced(
    rows: &[Vec<u8>],
    executions: impl FnOnce(&SourceId) -> Vec<Launch>,
    sent: Sent,
    ids: [&str; 4],
    expected: usize,
) -> (Vec<String>, [Option<String>; 4]) {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = guard.path();
    let path = runtime.join("native.jsonl");
    std::fs::write(&path, rows.concat()).unwrap();
    let (o, _binding) = begin(runtime, &path, PANE);
    let source = source_of(&path);
    launched(&source, executions(&source));
    let _hosts = on_herdr();
    running(RUNNING);
    let _confirmed = TestConfirmation::new(CHANNEL);
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    freeze(&mut actor, &source);
    drop(actor);

    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let writer = ChannelWriter::new(opened(&o), gate, port.clone(), Lease, Alarms::default());
    let (stop, stopped) = watch::channel(false);
    let run = spawn_native(
        &WriterConfig {
            enabled: true,
            producer_absent: false,
        },
        None,
        writer,
        ShadowProvider::Claude,
        Arc::new(ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude)),
        (
            stopped,
            watch::channel(false).0,
            watch::channel(None).0,
            Owing::default(),
        ),
        Some(NativePort {
            inner: Arc::new(sent),
        }),
    )
    .unwrap();
    settle(&port, expected).await;
    finish((stop, run)).await;
    let posts = port.posts.lock().unwrap().clone();
    (posts, ids.map(|id| closed_as(&o, id)))
}

#[tokio::test(start_paused = true)]
async fn each_row_of_a_resumed_transcript_is_judged_by_the_execution_that_read_it() {
    let _turns = TURNS.lock().await;
    let now = chrono::Utc::now();
    let rows = [
        stamped("week-old", "typed last week", now - TimeDelta::days(8)),
        stamped("replaced", "typed before", now - TimeDelta::hours(3)),
        stamped("sent", "sent by a routine", now - TimeDelta::hours(1)),
        stamped("typed", "typed now", now - TimeDelta::minutes(30)),
    ];
    let launches = |source: &SourceId| {
        let bound = || p5::BindingTarget::Source(source.clone());
        let (first, second) = (TimeDelta::days(10), TimeDelta::days(9));
        vec![
            ("733200000000000000000000000000b1", first, bound()),
            ("733200000000000000000000000000b2", second, bound()),
            (RUNNING, TimeDelta::hours(2), bound()),
        ]
    };
    let sent = Sent {
        binding_seq: 3,
        row: "sent",
    };
    let ids = ["week-old", "replaced", "sent", "typed"];
    let (posts, reasons) = announced(&rows, launches, sent, ids, 1).await;
    assert_eq!(posts, [notice("typed now")]);
    assert_eq!(reasons, [None, None, Some(SENT.to_owned()), None]);
}

#[tokio::test(start_paused = true)]
async fn a_row_typed_before_its_resume_resolved_is_judged_by_the_resumed_execution() {
    let _turns = TURNS.lock().await;
    let now = chrono::Utc::now();
    let rows = [
        stamped("replaced", "typed before", now - TimeDelta::hours(3)),
        stamped(
            "between",
            "typed while starting",
            now - TimeDelta::minutes(90),
        ),
        stamped("sent", "sent by a routine", now - TimeDelta::minutes(45)),
        stamped("typed", "typed now", now - TimeDelta::minutes(30)),
    ];
    let launches = |source: &SourceId| {
        let pending = p5::BindingTarget::Pending {
            payload_session_id: source.session_id.clone(),
            payload_transcript_path: source.path.to_str().map(str::to_owned),
        };
        let resolved = p5::BindingTarget::Resolved {
            pending_seq: 2,
            source: source.clone(),
        };
        let first = p5::BindingTarget::Source(source.clone());
        vec![
            (
                "733200000000000000000000000000b1",
                TimeDelta::days(1),
                first,
            ),
            (RUNNING, TimeDelta::hours(2), pending),
            (RUNNING, TimeDelta::hours(1), resolved),
        ]
    };
    let sent = Sent {
        binding_seq: 2,
        row: "sent",
    };
    let ids = ["replaced", "between", "sent", "typed"];
    let (posts, reasons) = announced(&rows, launches, sent, ids, 2).await;
    let typed = ["typed while starting", "typed now"].map(notice);
    assert_eq!(posts, typed);
    assert_eq!(reasons, [None, None, Some(SENT.to_owned()), None]);
}

#[tokio::test(start_paused = true)]
async fn an_input_typed_over_seven_days_ago_never_posts_even_from_the_latest_source() {
    let _turns = TURNS.lock().await;
    let guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = guard.path();
    let path = runtime.join("native.jsonl");
    let now = chrono::Utc::now();
    let rows = [
        stamped("week-old", "typed last week", now - TimeDelta::days(8)),
        stamped("recent", "typed yesterday", now - TimeDelta::days(1)),
    ];
    std::fs::write(&path, rows.concat()).unwrap();
    let (o, _binding) = begin(runtime, &path, PANE);
    let _confirmed = TestConfirmation::new(CHANNEL);
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    freeze(&mut actor, &source_of(&path));
    drop(actor);

    let run = spawn(&o, port.clone());
    settle(&port, 1).await;
    finish(run).await;
    assert_eq!(*port.posts.lock().unwrap(), [notice("typed yesterday")]);
    assert_eq!(closed_as(&o, "week-old"), None);
    assert_eq!(closed_as(&o, "recent"), None);
}
