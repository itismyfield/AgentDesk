//! A confirmed `!clear` end proves the hop of the fresh launch that follows it, so O retires the
//! old source through its usual gates; any record that does not name exactly that hop proves none.

use std::time::{Duration, SystemTime};

use super::*;
use crate::services::tui_o::store::clear_end::{self, ClearEnd};
use crate::services::tui_o::writer::ReaderConfig;
use crate::services::tui_o::writer::rotation::{RETIRE_QUIET, Sources, probe};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, PreparedIncarnation, stable_host_identity,
};

#[path = "clear_end_empty_session_tests.rs"]
mod empty_session;

/// The runtime root execution contexts are read under, held with the env lock it needs.
struct Contexts {
    _env: (tempfile::TempDir, [crate::config::TestEnvVarGuard; 2]),
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn contexts() -> Contexts {
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let env =
        crate::services::tui_prompt_dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    Contexts {
        _env: env,
        _lock: lock,
    }
}

fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Publishes execution `nonce`'s launch context for pane "tmux" of the channel.
fn launched(nonce: &str, expected: &str, mode: &str) {
    PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: Utc::now(),
        execution_nonce: nonce.into(),
        tmux_session: "tmux".into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: String::new(),
        host: None,
        expected_native_session_id: Some(expected.into()),
        launch_mode: mode.into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
}

/// A bind of `new` in pane "tmux" by execution `nonce` that no provider hook made.
fn hop(seq: u64, old: &SourceId, new: &SourceId, cause: BindingCause, nonce: &str) -> BindingEvent {
    let mut event = hop_at(seq, "tmux", Some(old), new, cause, "");
    event.execution_nonce = nonce.into();
    event
}

fn clear_end(source: &SourceId, ended: &str, binding_seq: u64) -> ClearEnd {
    ClearEnd {
        channel: CHANNEL,
        provider: "claude".into(),
        tmux_session: "tmux".into(),
        execution_nonce: ended.into(),
        source: source.clone(),
        binding_seq,
        host: stable_host_identity(),
        ended_at: Utc::now(),
        basis: "confirmed_clear".into(),
    }
}

/// Publishes `record` under the runtime root the transcripts beside `path` share with the store.
fn publish(path: &Path, record: ClearEnd) {
    clear_end::append(path.parent().unwrap(), record).unwrap();
}

/// A clear of execution `ended` writing `old`, then a fresh launch binding a new transcript at
/// `seq`; returns the new source and the launch's execution.
fn clear_and_launch(
    bindings: &FakeBindings,
    (old_path, old, ended): (&Path, &SourceId, &str),
    seq: u64,
) -> (SourceId, String) {
    publish(old_path, clear_end(old, ended, seq - 1));
    let (name, session) = (format!("h{seq}"), format!("s{seq}"));
    let file = format!("{name}.jsonl");
    let (_, new) = transcript(old_path, &file, &session, &row(&name, &name));
    let launch = nonce();
    launched(&launch, &session, "fresh");
    bindings.commit(hop(seq, old, &new, BindingCause::Startup, &launch));
    (new, launch)
}

fn engine(harness: &Harness, bindings: Arc<FakeBindings>, at: SystemTime) -> ReaderEngine {
    let policy = Some(ReaderConfig { dormant: true });
    reader_engine_at(harness, bindings, policy, at)
}

/// Waits for the started prefix validation without consuming it.
async fn validated(sources: &Sources<FakeBindings>) {
    for _ in 0..1000 {
        if probe::ready(sources) {
            return;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("prefix validation did not finish");
}

/// Tends once, and once more after any validation it started finished.
async fn tend_validated(sources: &mut Sources<FakeBindings>, writer: &mut Writer, at: SystemTime) {
    sources.tend_at(writer, at).unwrap();
    if probe::validating(sources) {
        validated(sources).await;
        sources.tend_at(writer, at).unwrap();
    }
}

fn too_many(alarm: &WriterAlarm) -> bool {
    matches!(alarm, WriterAlarm::TooManyReaders { .. })
}

#[tokio::test(start_paused = true)]
async fn spaced_confirmed_clears_never_exceed_three_readers() {
    use crate::services::tui_o::writer::boot;

    let mut replayed = Vec::new();
    let _contexts = contexts();
    let (harness, a_path, a, bindings) = started(&row("m0", "before the clears"));
    let t0 = SystemTime::now();
    let (mut sources, mut writer, mut deriver, mut owed) = engine(&harness, bindings.clone(), t0);
    let (mut old, mut ended, mut at) = (a, "nonce".to_owned(), t0);
    for seq in 2..=4 {
        let (new, launch) = clear_and_launch(&bindings, (&a_path, &old, &ended), seq);
        sources.follow(&mut writer).unwrap();
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        for _ in 0..3 {
            tend_validated(&mut sources, &mut writer, at).await;
            tokio::time::advance(RETIRE_QUIET + Duration::from_secs(1)).await;
            at += RETIRE_QUIET + Duration::from_secs(1);
        }
        tend_validated(&mut sources, &mut writer, at).await;
        assert!(
            retired(&harness, &old),
            "clear {seq} retires its old source"
        );
        assert!(harness.alarms.readers() <= Some(3), "clear {seq}");
        while let Some(item) = owed.pop_front() {
            assert_eq!(writer.deliver(&item).await, Step::Done);
        }
        drop((sources, writer, deriver));
        let recovered = engine(&harness, bindings.clone(), at);
        assert!(recovered.3.is_empty());
        drop(recovered);
        boot::capture();
        (sources, writer, deriver, owed) = engine(&harness, bindings.clone(), at);
        assert!(owed.is_empty());
        let costs = boot::events()
            .into_iter()
            .find_map(|event| event.details.resume_replay)
            .unwrap();
        replayed.push(costs.sources);
        eprintln!(
            "provider=claude clear={seq} resume_replay sources={}",
            costs.sources
        );
        (old, ended) = (new, launch);
    }
    assert_eq!(harness.port.posts(), ["h2", "h3", "h4"]);
    assert_eq!(replayed, [replayed[0]; 3]);
    assert!(!harness.alarms.taken().iter().any(too_many));
}

#[tokio::test(start_paused = true)]
async fn burst_confirmed_clears_return_within_three_readers_once_validated() {
    let _contexts = contexts();
    let (harness, a_path, a, bindings) = started(&row("m0", "before the clears"));
    let (mut old, mut ended) = (a, "nonce".to_owned());
    for seq in 2..=4 {
        let (new, launch) = clear_and_launch(&bindings, (&a_path, &old, &ended), seq);
        (old, ended) = (new, launch);
    }
    let t0 = SystemTime::now();
    let (mut sources, mut writer, mut deriver, mut owed) = engine(&harness, bindings, t0);
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    // Four readers at once may alarm; the limit holds again once a proven one retires.
    tend_validated(&mut sources, &mut writer, t0).await;
    tokio::time::advance(RETIRE_QUIET + Duration::from_secs(1)).await;
    let quiet = t0 + RETIRE_QUIET + Duration::from_secs(1);
    for _ in 0..3 {
        tend_validated(&mut sources, &mut writer, quiet).await;
    }
    assert!(
        harness.alarms.readers() <= Some(3),
        "{:?}",
        harness.alarms.readers()
    );
}
