#![cfg(unix)]

use super::*;
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::{OStore, StoreConfig};
use crate::services::tui_o::writer::activation::{self, ActivationFacts};
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvidence};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

const TMUX: &str = "adoption-unit";

/// Legacy's state as each test sets it; every fact passes unless the test changes it.
struct Legacy {
    cursor: Mutex<Option<u64>>,
    path: PathBuf,
    frontier: Mutex<Option<u64>>,
    tail: AtomicBool,
}

impl LegacyView for Legacy {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, tmux: &str) -> LegacyCursor {
        assert_eq!(
            tmux, TMUX,
            "the cursor is read for the session the log binds"
        );
        let offset = self.cursor.lock().unwrap().expect("cursor set");
        let path = self.path.clone();
        LegacyCursor::Bound { path, offset }
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        *self.frontier.lock().unwrap()
    }

    fn tail_running(&self, _: &str) -> bool {
        self.tail.load(Ordering::Acquire)
    }
}

struct Log(Vec<BindingEvent>);

impl BindingEvents for Log {
    fn binding_events_since(&self, _: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        Ok(self.0.iter().filter(|e| e.seq > after).cloned().collect())
    }

    fn subscribe(&self, _: u64) -> watch::Receiver<u64> {
        watch::channel(self.0.len() as u64).1
    }
}

fn bound(seq: u64, channel: u64, old: Option<&SourceId>, new: &SourceId) -> BindingEvent {
    let received_at = chrono::Utc::now();
    let cause = match old {
        None => BindingCause::Startup,
        Some(_) => BindingCause::Clear,
    };
    BindingEvent {
        seq,
        channel_id: channel,
        provider: ShadowProvider::Claude,
        tmux_session: TMUX.into(),
        execution_nonce: "unit".into(),
        record: BindingRecord::Bound {
            old: old.cloned(),
            new: BindingTarget::Source(new.clone()),
            cause,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: "SessionStart".into(),
                received_at,
                reclaims: false,
            },
        },
        committed_at: received_at,
    }
}

struct Historical {
    ended: Result<bool, String>,
    owns_tail: bool,
}

impl LegacyView for Historical {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, _: &str) -> LegacyCursor {
        LegacyCursor::NoPane
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        None
    }

    fn tail_running(&self, _: &str) -> bool {
        self.owns_tail
    }

    fn session_ended(&self, _: &str) -> Result<bool, String> {
        self.ended.clone()
    }
}

#[test]
fn deleted_prelaunch_source_requires_ended_custody_and_stays_missing_through_init() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("projects");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("old.jsonl");
    std::fs::write(&path, turn("old")).unwrap();
    let source = source_id_for("source", &path).unwrap();
    let alias = SourceId {
        dev: source.dev ^ 1,
        ..source.clone()
    };
    let log = Log(vec![
        bound(1, 92_991, None, &source),
        bound(2, 92_991, Some(&source), &alias),
    ]);
    let named = super::super::renumbered::first_named(log.0.clone());
    assert_ne!(named[1], log.0[1]);
    let ended = Historical {
        ended: Ok(true),
        owns_tail: false,
    };
    std::fs::remove_file(&path).unwrap();
    let pin = || pin_for_prelaunch(&ended, &named, 92_991, At::Cleared, None);
    let missing = pin().unwrap();
    assert!(missing.recheck(&ended, &log, 92_991).unwrap().is_empty());
    for legacy in [
        Historical {
            ended: Ok(false),
            owns_tail: false,
        },
        Historical {
            ended: Err("unreadable host".into()),
            owns_tail: false,
        },
        Historical {
            ended: Ok(true),
            owns_tail: true,
        },
    ] {
        assert!(pin_for_prelaunch(&legacy, &log.0, 92_991, At::Cursor, None).is_err());
        assert!(missing.recheck(&legacy, &log, 92_991).is_err());
    }
    std::fs::write(&path, turn("stale")).unwrap();
    assert!(missing.recheck(&ended, &log, 92_991).is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    std::fs::write(&dir, b"not a transcript directory").unwrap();
    assert!(pin().is_err());
    assert!(missing.recheck(&ended, &log, 92_991).is_err());
}

#[test]
fn deleted_hosted_prelaunch_source_needs_the_exact_observed_nonce_and_local_context() {
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };

    let root = crate::config::TestRuntimeRootGuard::new();
    let path = root.path().join("old.jsonl");
    std::fs::write(&path, turn("retired")).unwrap();
    let source = source_id_for("old-native", &path).unwrap();
    let channel = 92_992;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut event = bound(1, channel, None, &source);
    event.tmux_session = format!("cold-herdr-{channel}");
    event.execution_nonce = nonce.clone();
    let BindingRecord::Bound { cause, .. } = &mut event.record else {
        panic!("expected a bound source");
    };
    *cause = BindingCause::Clear;
    std::fs::remove_file(&path).unwrap();
    let log = Log(vec![event]);
    let prior = &log.0[0];
    let legacy = Historical {
        ended: Ok(false),
        owns_tail: false,
    };
    let pin = |nonce| pin_for_prelaunch(&legacy, &log.0, channel, At::Cursor, nonce);
    assert!(pin(Some(nonce.clone())).is_err());
    let context = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: prior.tmux_session.clone(),
        channel_id: Some(channel),
        owner_runtime_root: crate::services::session_host::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: Some("before-clear".into()),
        launch_mode: "fresh".into(),
        provider_root: Some(root.path().to_owned()),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    assert!(pin(Some(uuid::Uuid::new_v4().simple().to_string())).is_err());
    let mut compact = prior.clone();
    let BindingRecord::Bound { cause, .. } = &mut compact.record else {
        panic!("expected a bound source");
    };
    *cause = BindingCause::Compact;
    assert!(
        pin_for_prelaunch(
            &legacy,
            &[compact],
            channel,
            At::Cursor,
            Some(nonce.clone())
        )
        .is_ok()
    );
    let settled = pin(Some(nonce)).unwrap();
    assert!(settled.recheck(&legacy, &log, channel).unwrap().is_empty());
    std::fs::remove_file(context.path).unwrap();
    assert!(settled.recheck(&legacy, &log, channel).is_err());
}

#[test]
fn cold_prelaunch_recovers_after_an_absent_execution_without_a_pending_binding() {
    use crate::services::tmux_common::spawn_markers::stamp_spawn_markers;
    use crate::services::tui_o::cutover::claude_thread::superseded_before_binding;
    use crate::services::tui_prompt_dedupe::{
        binding_context::{BindingContext, PreparedIncarnation},
        binding_events as p5,
    };
    struct RestoreBindingRoot(Option<PathBuf>);
    impl Drop for RestoreBindingRoot {
        fn drop(&mut self) {
            p5::set_test_root(self.0.as_deref());
        }
    }

    let root = crate::config::TestRuntimeRootGuard::new();
    let _namespace = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "TMUX_TMPDIR",
        root.path(),
    );
    let _restore = RestoreBindingRoot(p5::test_root());
    p5::set_test_root(Some(root.path()));
    let channel = 92_993;
    let pane = format!("cold-unplaced-{channel}");
    let projects = root.path().join("projects");
    let project = projects.join("fixture");
    std::fs::create_dir_all(&project).unwrap();
    let prepare = |native: &str| {
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: pane.clone(),
            channel_id: Some(channel),
            owner_runtime_root: crate::services::session_host::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some(native.to_owned()),
            launch_mode: "fresh".into(),
            provider_root: Some(projects.clone()),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap()
    };
    let old = uuid::Uuid::new_v4().to_string();
    let fresh = uuid::Uuid::new_v4().to_string();
    let first = prepare(&old);
    let failed = prepare(&fresh);
    let n2 = &failed.context.execution_nonce;
    let path = project.join(format!("{old}.jsonl"));
    std::fs::write(&path, turn("former")).unwrap();
    let source = source_id_for(&old, &path).unwrap();
    let mut binding = bound(1, channel, None, &source);
    binding.tmux_session = pane.clone();
    binding.execution_nonce = first.context.execution_nonce.clone();
    let record = p5::BindingEvent {
        seq: binding.seq,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: pane.clone(),
        execution_nonce: Some(binding.execution_nonce.clone()),
        old: None,
        new: p5::BindingTarget::Source(source.clone()),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: Some("SessionStart".into()),
            received_at: binding.committed_at,
        },
        committed_at: binding.committed_at,
    };
    let file = root
        .path()
        .join(p5::BINDING_EVENTS_DIR)
        .join(format!("{channel}.log"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut row = serde_json::to_value(record).unwrap();
    row["verified"] = true.into();
    std::fs::write(file, format!("{row}\n")).unwrap();
    let log = Log(vec![binding]);
    std::fs::remove_file(&path).unwrap();
    assert!(prelaunch_needs_absence(&log.0));
    let legacy = Historical {
        ended: Ok(false),
        owns_tail: false,
    };
    let pin = |nonce| pin_for_prelaunch(&legacy, &log.0, channel, At::Cursor, nonce);

    assert!(pin(None).is_err());
    let absent = pin(Some(n2.clone())).unwrap();
    stamp_spawn_markers(&pane, Some(&failed)).unwrap();
    assert!(absent.recheck(&legacy, &log, channel).unwrap().is_empty());
    let expected = project.join(format!("{fresh}.jsonl"));
    std::fs::write(&expected, turn("unsettled")).unwrap();
    assert!(pin(Some(n2.clone())).is_err());
    assert!(absent.recheck(&legacy, &log, channel).is_err());
    std::fs::write(&expected, b"").unwrap();
    assert!(absent.recheck(&legacy, &log, channel).is_ok());

    let installing = prepare(&uuid::Uuid::new_v4().to_string());
    let n3 = &installing.context.execution_nonce;
    stamp_spawn_markers(&pane, Some(&installing)).unwrap();
    assert!(pin(Some(n2.clone())).is_err());
    assert!(superseded_before_binding(&log.0[0], &source, n2, Some(n3)));
    assert!(!superseded_before_binding(
        &log.0[0],
        &source,
        n2,
        Some(&first.context.execution_nonce),
    ));
    std::fs::remove_file(first.path).unwrap();
    assert!(!superseded_before_binding(&log.0[0], &source, n2, Some(n3)));
}

fn turn(key: &str) -> String {
    let rows = [
        serde_json::json!({"type":"user", "uuid":format!("{key}-q"), "message":{"content":"question"}}),
        serde_json::json!({"type":"assistant", "uuid":format!("{key}-a"), "apiBlockIndex":0,
            "message":{"id":key, "content":[{"type":"text", "text":format!("answer {key}")}]}}),
        serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5}),
    ];
    rows.iter().map(|row| format!("{row}\n")).collect()
}

fn append(path: &Path, text: &str) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

/// A channel whose one bound transcript holds a closed turn, with Legacy's cursor at its end and
/// the delivery frontier covering it.
struct Channel {
    dir: tempfile::TempDir,
    channel: u64,
    source: SourceId,
    legacy: Legacy,
    log: Log,
    candidate: Candidate,
}

impl Channel {
    fn new(channel: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("current.jsonl");
        std::fs::write(&path, turn("first")).unwrap();
        let source = source_id_for("unit", &path).unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        let legacy = Legacy {
            cursor: Mutex::new(Some(end)),
            path,
            frontier: Mutex::new(Some(end)),
            tail: AtomicBool::new(false),
        };
        let log = Log(vec![bound(1, channel, None, &source)]);
        let candidate = Candidate::new(Adoption::Pending);
        Self {
            dir,
            channel,
            source,
            legacy,
            log,
            candidate,
        }
    }

    fn end(&self) -> u64 {
        std::fs::metadata(&self.source.path).unwrap().len()
    }

    fn store(&self) -> OStore {
        let root = self.dir.path().join("runtime");
        std::fs::create_dir_all(&root).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root);
        store.unwrap().unwrap()
    }

    fn pin(&self) -> Result<Snapshot, String> {
        pin(&self.legacy, &self.log.0, self.channel).map_err(String::from)
    }

    /// The host's first activation over `snapshot`, with no gateway or local blocker.
    fn activate(&self, store: &OStore, snapshot: &Snapshot) -> Result<(), String> {
        let (legacy, log, channel) = (&self.legacy, &self.log, self.channel);
        let sources = || snapshot.recheck(legacy, log, channel).map_err(String::from);
        let facts = Ok(ActivationFacts::default());
        activation::activate_with(
            store,
            channel,
            facts,
            || Ok(false),
            &self.candidate,
            sources,
        )
    }

    fn assert_released(&self, store: &OStore, result: Result<(), String>, reason: &str) {
        let detail = result.expect_err("the adoption is refused");
        assert!(
            detail.contains(reason),
            "refused for {reason}, not: {detail}"
        );
        assert_eq!(self.candidate.peek(), Adoption::Released);
        assert_eq!(store.read_init(self.channel).unwrap(), None, "no init");
    }
}

/// A channel rotated once: the old transcript it bound first, then its current one.
fn rotated(channel: u64, past_count: usize) -> (Channel, Vec<SourceId>) {
    let mut adopted = Channel::new(channel);
    let mut past = Vec::new();
    for index in 0..past_count {
        let path = adopted.dir.path().join(format!("past-{index}.jsonl"));
        std::fs::write(&path, turn(&format!("past{index}"))).unwrap();
        past.push(source_id_for("unit", &path).unwrap());
    }
    let mut events = Vec::new();
    let mut old: Option<&SourceId> = None;
    for source in past.iter().chain([&adopted.source]) {
        events.push(bound(events.len() as u64 + 1, channel, old, source));
        old = Some(source);
    }
    adopted.log = Log(events);
    (adopted, past)
}

/// The sources the adopted `channel`'s init names, in pin order.
fn adopted_sources(channel: &Channel) -> Vec<SourceId> {
    let store = channel.store();
    let snapshot = channel
        .pin()
        .expect("the budget does not refuse the channel");
    channel.activate(&store, &snapshot).unwrap();
    let init = store.read_init(channel.channel).unwrap().unwrap();
    init.sources.into_iter().map(|s| s.source_id).collect()
}

/// The head, then `past` newest first.
fn head_then(channel: &Channel, past: &[SourceId]) -> Vec<SourceId> {
    [channel.source.clone()]
        .into_iter()
        .chain(past.iter().rev().cloned())
        .collect()
}

#[test]
fn past_sources_exactly_at_the_byte_budget_are_all_pinned_and_the_next_older_is_dropped() {
    let (channel, past) = rotated(641010, 3);
    let newest = std::fs::metadata(&past[2].path).unwrap().len();
    let middle = std::fs::metadata(&past[1].path).unwrap().len();
    let pad = PAST_BUDGET_BYTES - newest - middle;
    append(&past[1].path, &"\n".repeat(pad as usize));
    assert_eq!(adopted_sources(&channel), head_then(&channel, &past[1..]));
}

fn prompt(key: &str) -> serde_json::Value {
    serde_json::json!({"type":"user", "uuid":format!("{key}-q"), "message":{"content":key}})
}

fn answer(key: &str) -> serde_json::Value {
    serde_json::json!({"type":"assistant", "uuid":format!("{key}-a"), "apiBlockIndex":0,
        "message":{"id":key, "content":[{"type":"text", "text":format!("answer {key}")}]}})
}

fn system(subtype: &str) -> serde_json::Value {
    serde_json::json!({"type":"system", "subtype":subtype})
}

/// A channel whose transcript is `rows`, with Legacy's cursor at its end and its delivered
/// frontier at the end of the first `delivered` rows.
fn delivered(channel: u64, rows: &[serde_json::Value], delivered: usize) -> Channel {
    let adopted = Channel::new(channel);
    let lines: Vec<String> = rows.iter().map(|row| format!("{row}\n")).collect();
    std::fs::write(&adopted.source.path, lines.concat()).unwrap();
    let frontier = lines[..delivered].iter().map(String::len).sum::<usize>();
    *adopted.legacy.cursor.lock().unwrap() = Some(adopted.end());
    *adopted.legacy.frontier.lock().unwrap() = Some(frontier as u64);
    adopted
}

/// How far past Legacy's frontier the undelivered records the adopted `channel` reports start.
fn abandoned_past_frontier(channel: &Channel) -> u64 {
    let snapshot = channel
        .pin()
        .expect("undelivered records do not refuse the channel");
    let frontier = channel.legacy.frontier.lock().unwrap().unwrap();
    match snapshot.abandoned() {
        Some(WriterAlarm::Abandoned { source, from, to }) => {
            assert_eq!((source, to), (channel.source.clone(), channel.end()));
            from - frontier
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn assistant_text_past_legacys_frontier_is_reported_undelivered() {
    // The TUI can write late text after the stop hook, where Legacy's reader ends the turn.
    let late = [answer("first"), system("stop_hook_summary"), answer("late")];
    let rows = [&[prompt("q")], &late[..], &[system("turn_duration")]].concat();
    let channel = delivered(641008, &rows, 3);
    assert_eq!(abandoned_past_frontier(&channel), 0);
}

/// The length of `row` as a transcript line.
fn line_len(row: &serde_json::Value) -> u64 {
    format!("{row}\n").len() as u64
}

#[test]
fn a_prompt_past_legacys_frontier_is_reported_undelivered() {
    let first = [prompt("q"), answer("first"), system("stop_hook_summary")];
    let next = [
        system("turn_duration"),
        prompt("next"),
        system("turn_duration"),
    ];
    let channel = delivered(641009, &[first, next].concat(), 3);
    let quiet = line_len(&system("turn_duration"));
    assert_eq!(abandoned_past_frontier(&channel), quiet);
}
