//! Reader counting after a later execution in the same pane replaced the source's writer.

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::writer::ReaderConfig;

/// Hops through `ids`, gives each event the pane and execution nonce `run` names for its seq,
/// and reads every source to its end.
fn executions(
    harness: &Harness,
    bindings: &Arc<FakeBindings>,
    ids: &[SourceId],
    run: impl Fn(u64) -> (&'static str, String),
) {
    let body = |i: usize| row(&format!("m{i}"), "body");
    executions_with(harness, bindings, ids, run, body);
}

/// As `executions`, writing `body(i)` to source `i`.
fn executions_with(
    harness: &Harness,
    bindings: &Arc<FakeBindings>,
    ids: &[SourceId],
    run: impl Fn(u64) -> (&'static str, String),
    body: impl Fn(usize) -> Vec<u8>,
) {
    for (seq, pair) in (2..).zip(ids.windows(2)) {
        bindings.commit(hop(seq, &pair[0], &pair[1]));
    }
    for event in bindings.events.lock().unwrap().iter_mut() {
        let (pane, nonce) = run(event.seq);
        (event.tmux_session, event.execution_nonce) = (pane.into(), nonce);
    }
    let total: u64 = ids
        .iter()
        .enumerate()
        .map(|(i, source)| {
            let bytes = body(i);
            append(&source.path, &bytes);
            bytes.len() as u64
        })
        .sum();
    let (mut sources, mut writer, mut deriver, _) = resume(harness, bindings.clone());
    let mut through = 0;
    while through < total {
        sources
            .capture(&mut writer, &mut deriver, &mut VecDeque::new())
            .unwrap();
        let next: u64 = writer.store().cursors().map(|c| c.captured_through).sum();
        assert!(
            next > through,
            "the fixture must capture every source to EOF"
        );
        through = next;
    }
}

fn restarted<B: BindingEvents>(
    harness: &Harness,
    bindings: Arc<B>,
) -> (Sources<B>, HealthyWriter, UnitDeriver) {
    restarted_as(harness, bindings, ShadowProvider::Claude, None)
}

fn restarted_as<B: BindingEvents>(
    harness: &Harness,
    bindings: Arc<B>,
    provider: ShadowProvider,
    readers: Option<ReaderConfig>,
) -> (Sources<B>, HealthyWriter, UnitDeriver) {
    let (mut writer, health, counts) = health_writer(harness);
    let mut sources = Sources::new(harness.channel_id, provider, bindings);
    if let Some(readers) = readers {
        sources = sources.with_readers(readers);
    }
    let mut deriver = UnitDeriver::new(harness.channel_id, provider);
    sources
        .resume(&mut writer, &mut deriver, &mut VecDeque::new())
        .unwrap();
    sources.follow(&mut writer).unwrap();
    sources.tend(&mut writer).unwrap();
    (sources, (writer, health, counts), deriver)
}

/// The published count and alarm after a restart, with every source left unretired.
fn restart_count(run: impl Fn(u64) -> (&'static str, String)) -> (usize, bool) {
    let (harness, ids, bindings) = fixture(MAX_READERS + 2);
    executions(&harness, &bindings, &ids, run);
    let (mut sources, (mut writer, health, counts), _) = restarted(&harness, bindings.clone());
    let alarmed = active(&health).contains(&format!("tui_o:too_many_readers:{CHANNEL}"));
    let count = *counts.lock().unwrap().last().unwrap();
    if alarmed {
        counts.lock().unwrap().clear();
        let last = ids.last().unwrap();
        bindings.commit(hop(LAST_HOP + 1, last, last));
        sources.tend(&mut writer).unwrap();
        assert_eq!(*counts.lock().unwrap(), [count]);
    }
    let store = writer.store();
    assert!(ids.iter().all(|s| !store.cursor(s).unwrap().retired));
    (count, alarmed)
}

const LAST_HOP: u64 = MAX_READERS as u64 + 2;

fn codex_count_after_pending(pending_nonce: &str) -> usize {
    let (harness, ids, bindings) = fixture(2);
    for seq in 2..=3 {
        bindings.commit(bound(
            seq,
            None,
            BindingTarget::Pending {
                payload_session_id: "waiting".into(),
                payload_transcript_path: ids[0].path.with_file_name("waiting.jsonl"),
            },
            BindingCause::Startup,
            None,
        ));
    }
    bindings.commit(event(
        4,
        BindingRecord::Rejected {
            detail: "superseded_by_executed_resume".into(),
            closes: None,
        },
        Utc::now(),
    ));
    bindings.commit(hop(5, &ids[0], &ids[1]));
    for event in bindings.events.lock().unwrap().iter_mut() {
        event.provider = ShadowProvider::Codex;
        event.execution_nonce = match event.seq {
            1 => "first",
            5 => "current",
            _ => pending_nonce,
        }
        .into();
    }
    let (sources, (_, _, counts), _) =
        restarted_as(&harness, bindings, ShadowProvider::Codex, None);
    assert_eq!(
        crate::services::tui_o::writer::rotation::probe::reading_count(&sources),
        2
    );
    *counts.lock().unwrap().last().unwrap()
}

#[test]
fn codex_ended_execution_pending_leaves_only_current_reader_counted() {
    assert_eq!(codex_count_after_pending("ended"), 1);
}

#[test]
fn codex_same_execution_pending_keeps_both_readers_counted() {
    assert_eq!(codex_count_after_pending("current"), 2);
}

#[test]
fn codex_channel_reset_five_times_counts_one_reader_on_every_restart() {
    for parent in [None, Some((812810, RuntimeHandoffKind::CodexTui))] {
        codex_reset_five_times(parent);
    }
}

fn codex_reset_five_times(parent: Option<(u64, RuntimeHandoffKind)>) {
    let (harness, ids, bindings) = fixture_for_parent(6, parent);
    for (seq, pair) in (2..).zip(ids.windows(2)) {
        bindings.commit(hop(seq, &pair[0], &pair[1]));
    }
    for event in bindings.events.lock().unwrap().iter_mut() {
        event.provider = ShadowProvider::Codex;
        event.execution_nonce = format!("execution-{}", event.seq);
    }
    for source in &ids {
        append(&source.path, &body(&source.session_id, "captured"));
    }
    {
        let (mut sources, mut writer, mut deriver, mut owed) =
            resume_codex(&harness, bindings.clone());
        for _ in &ids {
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
        }
        let mut unproven = writer.store().rotation().unwrap();
        for next in unproven.successors.values_mut() {
            next.replaced_by = None;
        }
        writer.store().write_rotation(&unproven).unwrap();
    }
    assert_restart_counts(&harness, bindings, ShadowProvider::Codex);
}

#[tokio::test(start_paused = true)]
async fn codex_five_hosted_relaunches_drain_late_reply_and_clear_retention() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let _config =
        crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
    let _host = root.set_value("AGENTDESK_INSTANCE_ID", "local");
    codex_drain_and_reopen(true).await;
}

#[tokio::test(start_paused = true)]
async fn codex_same_execution_clears_drain_then_retire_and_reopen() {
    codex_drain_and_reopen(false).await;
}

async fn codex_drain_and_reopen(relaunch: bool) {
    use crate::services::claude_tui::hook_server::HookEventKind;
    use crate::services::tui_o::writer::{
        rotation::RETIRE_QUIET, test_support::transition::hop_at,
    };
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };

    for parent in [None, Some((812810, RuntimeHandoffKind::CodexTui))] {
        let (harness, ids, bindings) = fixture_for_parent(1, parent);
        let launch = || {
            if !relaunch {
                return "one-execution".to_owned();
            }
            let policy = parent.map(|(id, _)| BindingContext::thread_parent_policy("codex", id));
            PreparedIncarnation::prepare_pinned(
                "codex",
                "tmux",
                Some(CHANNEL),
                None,
                false,
                ids[0].path.parent().map(Path::to_owned),
                (None, policy),
            )
            .unwrap()
            .context
            .execution_nonce
        };
        let runs: Vec<_> = (0..6).map(|_| launch()).collect();
        let mut unavailable = (relaunch && parent.is_some()).then(|| {
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                harness._runtime.path(),
            )
        });
        {
            let mut events = bindings.events.lock().unwrap();
            events[0].provider = ShadowProvider::Codex;
            events[0].execution_nonce = runs[0].clone();
        }
        let initial = ids[0].clone();
        let (mut sources, (mut writer, health, counts), mut deriver) =
            restarted_as(&harness, bindings.clone(), ShadowProvider::Codex, None);
        let mut owed = VecDeque::new();
        let mut old = initial.clone();
        let mut previous = Vec::new();
        for seq in 2..=6 {
            let id = format!("s{seq}");
            let path = initial.path.with_file_name(format!("{id}.jsonl"));
            let text = format!("reply {seq}");
            std::fs::write(&path, body(&id, &text)).unwrap();
            let new = source_id_for(&id, &path).unwrap();
            let mut next = hop_at(
                seq,
                "tmux",
                Some(&old),
                &new,
                if relaunch {
                    BindingCause::Startup
                } else {
                    BindingCause::Clear
                },
                HookEventKind::SessionStart.as_str(),
            );
            next.provider = ShadowProvider::Codex;
            next.execution_nonce = runs[seq as usize - 1].clone();
            bindings.commit(next);
            sources.follow(&mut writer).unwrap();
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            sources.tend(&mut writer).unwrap();
            tokio::time::advance(RETIRE_QUIET / 2).await;
            if seq == 2 {
                append(&old.path, &body("late", "late old answer"));
                sources
                    .capture(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
                sources.tend(&mut writer).unwrap();
                assert!(!writer.store().cursor(&old).unwrap().retired);
            }
            while let Some(item) = owed.pop_front() {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
            tokio::time::advance(RETIRE_QUIET).await;
            sources.tend(&mut writer).unwrap();
            previous.push(old);
            let alarm = format!("tui_o:reader_retention_stalled:{CHANNEL}");
            if relaunch && seq < 6 {
                old = new;
                continue;
            }
            if let Some(missing) = unavailable.take() {
                assert!(active(&health).contains(&alarm));
                drop(missing);
                sources = Sources::new(CHANNEL, ShadowProvider::Codex, bindings.clone());
                deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
                sources
                    .resume(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
                sources.follow(&mut writer).unwrap();
                sources.tend(&mut writer).unwrap();
                tokio::time::advance(RETIRE_QUIET).await;
                sources.tend(&mut writer).unwrap();
            }
            assert!(!active(&health).contains(&alarm));
            assert!(
                previous
                    .iter()
                    .all(|s| writer.store().cursor(s).unwrap().retired)
            );
            assert!(!writer.store().cursor(&new).unwrap().retired);
            assert_eq!(counts.lock().unwrap().last(), Some(&1));
            old = new;
        }
        let mut resume = hop_at(
            7,
            "tmux",
            Some(&old),
            &initial,
            BindingCause::Resume,
            HookEventKind::SessionStart.as_str(),
        );
        resume.provider = ShadowProvider::Codex;
        resume.execution_nonce = "resumed-execution".into();
        bindings.commit(resume);
        sources.follow(&mut writer).unwrap();
        append(&initial.path, &body("resumed", "resumed answer"));
        for _ in 0..2 {
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            while let Some(item) = owed.pop_front() {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
        }
        assert!(!writer.store().cursor(&initial).unwrap().retired);
        let mut posts = harness.port.posts();
        posts.sort();
        assert_eq!(
            posts,
            [
                "late old answer",
                "reply 2",
                "reply 3",
                "reply 4",
                "reply 5",
                "reply 6",
                "resumed answer"
            ]
        );
    }
}

#[test]
fn claude_channel_reset_five_times_counts_one_reader_on_every_restart() {
    for parent in [None, Some((812810, RuntimeHandoffKind::ClaudeTui))] {
        let (harness, ids, bindings) = fixture_for_parent(6, parent);
        executions(&harness, &bindings, &ids, |seq| {
            ("claude", format!("execution-{seq}"))
        });
        assert_restart_counts(&harness, bindings, ShadowProvider::Claude);
    }
}

fn assert_restart_counts(harness: &Harness, bindings: Arc<FakeBindings>, provider: ShadowProvider) {
    for restart in 1..=3 {
        let (_, (_, health, counts), _) = restarted_as(harness, bindings.clone(), provider, None);
        let counts = counts.lock().unwrap();
        assert!(!counts.is_empty(), "restart {restart}");
        assert!(counts.iter().all(|count| *count == 1), "{counts:?}");
        let alarm = format!("tui_o:too_many_readers:{CHANNEL}");
        assert!(!active(&health).contains(&alarm), "restart {restart}");
    }
}

#[test]
fn restart_counts_only_sources_an_unreplaced_execution_may_still_write() {
    let each_hop_new = restart_count(|seq| ("tmux", format!("execution-{seq}")));
    assert_eq!(each_hop_new, (1, false), "each hop from a new execution");
    let one_execution = restart_count(|_| ("tmux", "one".into()));
    assert_eq!(one_execution, (MAX_READERS + 2, true), "one execution");
    let other_pane = restart_count(|seq| {
        (
            if seq < LAST_HOP { "other" } else { "tmux" },
            format!("e{seq}"),
        )
    });
    assert_eq!(other_pane, (2, false), "each pane keeps its latest writer");
}

#[tokio::test(start_paused = true)]
async fn claude_large_retained_source_alarms_after_two_hours_only_if_old() {
    use chrono::TimeDelta;
    use std::time::Duration;

    let metadata = json!({"type": "queue-operation", "content": "x".repeat(128 << 10)});
    let metadata = format!("{metadata}\n");
    let padding = metadata.repeat((32 << 20) / metadata.len() + 1);
    let reason = format!("tui_o:reader_retention_stalled:{CHANNEL}");
    for (age, alarmed) in [(1, false), (8, true)] {
        let (harness, ids, bindings) = fixture(MAX_READERS + 1);
        let now = Utc::now();
        let run = |seq: u64| ("tmux", format!("execution-{seq}"));
        executions_with(&harness, &bindings, &ids, run, |i| {
            let id = format!("m{i}");
            if i == 0 {
                let dialogue = row_at(&id, "dialogue", now - TimeDelta::days(age));
                [padding.as_bytes(), &dialogue].concat()
            } else {
                row_at(&id, "recent dialogue", now)
            }
        });
        let (mut sources, (mut writer, health, counts), _) = restarted(&harness, bindings);
        assert_eq!(counts.lock().unwrap().last(), Some(&1));
        // Tokio waits for the blocking age worker before auto-advancing paused time.
        tokio::time::sleep(Duration::from_millis(1)).await;
        sources.tend(&mut writer).unwrap();
        tokio::time::advance(Duration::from_secs(2 * 3600 - 1)).await;
        sources.tend(&mut writer).unwrap();
        assert!(!active(&health).contains(&reason));
        tokio::time::advance(Duration::from_secs(1)).await;
        sources.tend(&mut writer).unwrap();
        assert_eq!(
            active(&health).contains(&reason),
            alarmed,
            "dialogue age {age} days"
        );
    }
}

/// Replaced, fully read Claude sources quiet for days retire after a restart only once their dialogue
/// is a week old, whether the pane still runs its last execution or the thread's session is gone.
#[tokio::test(start_paused = true)]
async fn claude_replaced_aged_sources_retire_without_retention_alarm() {
    use crate::services::tui_o::writer::rotation::RETIRE_QUIET;
    use chrono::TimeDelta;
    use std::time::{Duration, SystemTime};

    let reason = format!("tui_o:reader_retention_stalled:{CHANNEL}");
    for pane in ["tmux", "ended-thread"] {
        for (age, retires) in [(2, false), (8, true)] {
            let (harness, ids, bindings) = fixture(MAX_READERS + 1);
            let now = Utc::now();
            let run = |seq: u64| (pane, format!("execution-{seq}"));
            executions_with(&harness, &bindings, &ids, run, |i| {
                row_at(&format!("m{i}"), "dialogue", now - TimeDelta::days(age))
            });
            let quiet_since = SystemTime::now() - Duration::from_secs(age as u64 * 86_400);
            for source in &ids {
                let file = std::fs::OpenOptions::new().append(true).open(&source.path);
                file.unwrap().set_modified(quiet_since).unwrap();
            }
            let (mut sources, (mut writer, health, _), _) = restarted(&harness, bindings);
            for _ in 0..3 {
                tokio::time::advance(RETIRE_QUIET).await;
                sources.tend(&mut writer).unwrap();
            }
            tokio::time::advance(Duration::from_secs(2 * 3600)).await;
            sources.tend(&mut writer).unwrap();
            let store = writer.store();
            let (current, old) = ids.split_last().unwrap();
            let retired: Vec<_> = old
                .iter()
                .map(|s| store.cursor(s).unwrap().retired)
                .collect();
            assert_eq!(retired, vec![retires; old.len()], "{pane}, {age} days");
            assert!(
                !store.cursor(current).unwrap().retired,
                "{pane}, {age} days"
            );
            assert!(!active(&health).contains(&reason), "{pane}, {age} days");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn herdr_superseded_codex_sources_retire_after_one_hour_and_clear_degraded() {
    use super::super::retire_tests::reader_tend;
    use std::time::{Duration, SystemTime};

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _hosts = crate::config::session_hosts::force_for_test(Some("node"), &[(CHANNEL, "node")]);
    for readers in [None, Some(ReaderConfig { dormant: true })] {
        let (harness, ids, bindings) = fixture(MAX_READERS + 2);
        for (seq, pair) in (2..).zip(ids.windows(2)) {
            bindings.commit(hop(seq, &pair[0], &pair[1]));
        }
        for event in bindings.events.lock().unwrap().iter_mut() {
            event.provider = ShadowProvider::Codex;
            event.execution_nonce = format!("execution-{}", event.seq);
        }
        let mut lengths = Vec::new();
        for source in &ids {
            let record = body(&source.session_id, "captured");
            append(&source.path, &record);
            lengths.push(record.len() as u64);
        }
        {
            let (mut sources, mut writer, mut deriver, mut owed) =
                resume_codex(&harness, bindings.clone());
            for _ in &ids {
                sources
                    .capture(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
            }
            for (source, len) in ids.iter().zip(lengths) {
                assert_eq!(writer.store().cursor(source).unwrap().captured_through, len);
            }
        }
        let written = SystemTime::now();
        for source in &ids {
            std::fs::File::options()
                .write(true)
                .open(&source.path)
                .unwrap()
                .set_modified(written)
                .unwrap();
        }
        let written = std::fs::metadata(&ids[0].path).unwrap().modified().unwrap();
        let (mut sources, (mut writer, health, counts), _) =
            restarted_as(&harness, bindings, ShadowProvider::Codex, readers);
        let reason = format!("tui_o:reader_retention_stalled:{CHANNEL}");
        let (current, superseded) = ids.split_last().unwrap();
        for (silence, retires) in [(3_599, false), (3_600, true)] {
            for _ in &ids {
                tokio::time::advance(Duration::from_secs(60)).await;
                let wall = written + Duration::from_secs(silence);
                reader_tend(&mut sources, &mut writer, wall).await.unwrap();
            }
            let retired: Vec<_> = superseded
                .iter()
                .map(|source| writer.store().cursor(source).unwrap().retired)
                .collect();
            assert_eq!(
                retired,
                vec![retires; superseded.len()],
                "{readers:?}, {silence}s"
            );
            assert!(!writer.store().cursor(current).unwrap().retired);
            let degraded = !retires && readers.is_none();
            assert_eq!(
                active(&health).contains(&reason),
                degraded,
                "{readers:?}, {silence}s"
            );
        }
        assert_eq!(counts.lock().unwrap().last(), Some(&1));
        let remaining = active(&health);
        assert!(remaining.is_empty(), "{readers:?}: {remaining:?}");
    }
}

#[test]
fn replacement_health_reuses_the_committed_checkpoint_without_history_reads() {
    struct CurrentOnly(Arc<FakeBindings>);
    impl BindingEvents for CurrentOnly {
        fn binding_events_since(
            &self,
            channel: u64,
            after: u64,
        ) -> Result<Vec<BindingEvent>, String> {
            self.0.binding_events_since(channel, after)
        }
        fn binding_history(&self, _: u64) -> Result<Vec<BindingEvent>, String> {
            panic!("steady health must use the committed replacement evidence");
        }
        fn subscribe(&self, channel: u64) -> tokio::sync::watch::Receiver<u64> {
            self.0.subscribe(channel)
        }
    }

    let (harness, ids, bindings) = fixture(MAX_READERS + 2);
    executions(&harness, &bindings, &ids, |seq| {
        ("tmux", format!("execution-{seq}"))
    });
    let (mut sources, (mut writer, health, counts), _) =
        restarted(&harness, Arc::new(CurrentOnly(bindings.clone())));
    assert_eq!(counts.lock().unwrap().last(), Some(&1));

    let last = ids.last().unwrap();
    bindings.commit(hop(LAST_HOP + 1, last, last));
    sources.tend(&mut writer).unwrap();
    let alarmed = active(&health).contains(&format!("tui_o:too_many_readers:{CHANNEL}"));
    assert_eq!(
        (counts.lock().unwrap().last().copied(), alarmed),
        (Some(1), false),
        "a binding notice alone is not evidence that replaced writers returned"
    );
    replacement_projection_preserves_full_checkpoint_proof(&ids[0], &ids[1]);
    replacement_projection_at_reported_history_size();
}

#[test]
fn pending_claude_rotation_keeps_drained_history_out_but_counts_live_growth() {
    let (harness, ids, bindings) = fixture(MAX_READERS + 2);
    executions(&harness, &bindings, &ids, |seq| {
        ("tmux", format!("execution-{seq}"))
    });
    let pending = |seq, pane: &str| {
        let mut event = bound(
            seq,
            None,
            BindingTarget::Pending {
                payload_session_id: "waiting".into(),
                payload_transcript_path: ids[0].path.with_file_name("waiting.jsonl"),
            },
            BindingCause::Startup,
            None,
        );
        event.tmux_session = pane.into();
        event
    };
    let last = ids.last().unwrap();
    let rebound = |seq, pane: &str| {
        let mut event = bound(
            seq,
            None,
            BindingTarget::Source(last.clone()),
            BindingCause::Startup,
            None,
        );
        event.tmux_session = pane.into();
        event
    };
    let reason = format!("tui_o:too_many_readers:{CHANNEL}");
    let (mut sources, (mut writer, health, counts), mut deriver) =
        restarted(&harness, bindings.clone());
    assert_eq!(counts.lock().unwrap().last(), Some(&1));
    bindings.commit(pending(LAST_HOP + 1, "tmux"));
    let mut owed = VecDeque::new();
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.tend(&mut writer).unwrap();
    assert_eq!(writer.store().binding_checkpoint().unwrap(), Some(LAST_HOP));
    assert_eq!(
        crate::services::tui_o::writer::rotation::probe::reading_count(&sources),
        ids.len()
    );
    assert!(!active(&health).contains(&reason));
    bindings.commit(pending(LAST_HOP + 2, "pane-b"));
    bindings.commit(rebound(LAST_HOP + 3, "tmux"));
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.tend(&mut writer).unwrap();
    assert_eq!(
        writer.store().binding_checkpoint().unwrap(),
        Some(LAST_HOP + 1)
    );
    assert!(!active(&health).contains(&reason));
    let late: Vec<_> = (0..MAX_READERS)
        .map(|i| row(&format!("late-{i}"), "still writing"))
        .collect();
    for (source, data) in ids.iter().zip(&late) {
        append(&source.path, &data[..data.len() / 2]);
    }
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.tend(&mut writer).unwrap();
    assert_eq!(counts.lock().unwrap().last(), Some(&(MAX_READERS + 1)));
    assert!(active(&health).contains(&reason));
    for (source, data) in ids.iter().zip(&late) {
        append(&source.path, &data[data.len() / 2..]);
    }
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.tend(&mut writer).unwrap();
    assert!(active(&health).contains(&reason));
    bindings.commit(rebound(LAST_HOP + 4, "pane-b"));
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.tend(&mut writer).unwrap();
    assert_eq!(
        writer.store().binding_checkpoint().unwrap(),
        Some(LAST_HOP + 4)
    );
    assert_eq!(counts.lock().unwrap().last(), Some(&1));
    assert!(!active(&health).contains(&reason));
    let mut historical = writer.store().rotation().unwrap();
    assert!(
        historical
            .successors
            .values()
            .all(|next| next.replaced_by.is_some())
    );
    for next in historical.successors.values_mut() {
        next.replaced_by = None;
    }
    writer.store().write_rotation(&historical).unwrap();
    drop((sources, writer));
    for _ in 0..2 {
        let (sources, (mut writer, health, counts), _) = restarted(&harness, bindings.clone());
        assert!(
            writer
                .store()
                .rotation()
                .unwrap()
                .successors
                .values()
                .all(|next| next.replaced_by.is_some())
        );
        assert_eq!(
            crate::services::tui_o::writer::rotation::probe::reading_count(&sources),
            ids.len()
        );
        assert_eq!(counts.lock().unwrap().last(), Some(&1));
        assert!(!active(&health).contains(&reason));
    }
}

fn replacement_projection_preserves_full_checkpoint_proof(old: &SourceId, new: &SourceId) {
    use crate::services::tui_o::store::rotation::{Rotation, Successor};
    use crate::services::tui_o::writer::rotation::reader_count::ReplacementHistory;

    let scope = |mut event: BindingEvent, pane: &str, nonce: &str| {
        (event.tmux_session, event.execution_nonce) = (pane.into(), nonce.into());
        event
    };
    let pending = |seq, source: &SourceId| {
        bound(
            seq,
            None,
            BindingTarget::Pending {
                payload_session_id: source.session_id.clone(),
                payload_transcript_path: source.path.clone(),
            },
            BindingCause::Startup,
            None,
        )
    };
    let rejection = |seq, closes| {
        event(
            seq,
            BindingRecord::Rejected {
                detail: "not a bind".into(),
                closes,
            },
            Utc::now(),
        )
    };
    let resolution = |seq, resolves_seq, source: &SourceId| {
        event(
            seq,
            BindingRecord::Resolved {
                resolves_seq,
                source: source.clone(),
            },
            Utc::now(),
        )
    };
    let first = hop(1, old, old);
    let next = scope(hop(2, old, new), "tmux", "new");
    let waiting = scope(pending(3, new), "other", "nonce");
    let settled = scope(resolution(4, 3, new), "other", "nonce");
    let closed = scope(rejection(4, Some(3)), "tmux", "new");
    let wrong = scope(settled.clone(), "other", "wrong");
    let duplicate = rejection(5, Some(3));
    let other = scope(hop(3, new, old), "another", "nonce");
    let revisit = hop(3, new, old);
    let same = hop(2, old, new);
    let blank = scope(rejection(3, None), "tmux", " \t");
    let delayed = pending(1, old);
    let late = resolution(3, 1, old);
    let at_hop = resolution(2, 1, old);
    let newest = scope(hop(4, old, new), "tmux", "new");
    let adopt = scope(
        bound(
            4,
            None,
            BindingTarget::Source(new.clone()),
            BindingCause::Startup,
            None,
        ),
        "other",
        "next",
    );
    let foreign = scope(adopt.clone(), "foreign", "next");
    let repin = scope(hop(4, new, new), "other", "next");
    let bad = scope(resolution(5, 3, new), "other", "wrong");
    type Case<'a> = (&'a str, u64, &'a [&'a BindingEvent], Option<u64>);
    let cases: &[Case<'_>] = &[
        (
            "not yet adopted",
            3,
            &[&first, &next, &waiting, &adopt],
            None,
        ),
        (
            "authoritative takeover",
            4,
            &[&first, &next, &waiting, &adopt],
            Some(2),
        ),
        (
            "foreign pane takeover",
            4,
            &[&first, &next, &waiting, &foreign],
            None,
        ),
        (
            "same-session repin",
            4,
            &[&first, &next, &waiting, &repin],
            None,
        ),
        (
            "bad resolution after takeover",
            5,
            &[&first, &next, &waiting, &adopt, &bad],
            None,
        ),
        ("future pending", 2, &[&first, &next, &waiting], Some(2)),
        (
            "unrelated pending",
            3,
            &[&first, &next, &waiting, &settled],
            None,
        ),
        (
            "matching resolution",
            4,
            &[&first, &next, &waiting, &settled],
            Some(2),
        ),
        (
            "cross-pane rejection",
            4,
            &[&first, &next, &waiting, &closed],
            Some(4),
        ),
        ("wrong nonce", 4, &[&first, &next, &waiting, &wrong], None),
        (
            "duplicate settlement",
            5,
            &[&first, &next, &waiting, &settled, &duplicate],
            None,
        ),
        ("multiple panes", 3, &[&first, &next, &other], None),
        ("revisit after hop", 3, &[&first, &next, &revisit], None),
        ("same execution", 2, &[&first, &same], None),
        ("missing checkpoint", 3, &[&first, &next], None),
        ("blank nonce", 3, &[&first, &next, &blank], Some(2)),
        ("late binder", 4, &[&delayed, &next, &late, &newest], None),
        ("binder at hop", 4, &[&delayed, &at_hop, &newest], None),
    ];
    let key = source_key(old);
    for &(label, checkpoint, events, expected) in cases {
        let history: Vec<_> = events.iter().map(|&event| event.clone()).collect();
        let mut rotation = Rotation::default();
        rotation.successors.insert(
            key.clone(),
            Successor {
                seq: Some(2),
                tmux_session: Some("tmux".into()),
                replaced_by: Some(999),
                ..Successor::from(new.clone())
            },
        );
        ReplacementHistory::new(history).project(&mut rotation, checkpoint);
        assert_eq!(rotation.successors[&key].replaced_by, expected, "{label}");
    }
}

fn replacement_projection_at_reported_history_size() {
    use crate::services::tui_o::store::rotation::{Rotation, Successor};
    use crate::services::tui_o::writer::rotation::reader_count::ReplacementHistory;

    const SUCCESSORS: usize = 593;
    const PENDING: usize = 478;
    const CHECKPOINT: u64 = 1_945;

    let source = |i| SourceId {
        session_id: format!("s{i}"),
        path: format!("/recordings/{i}.jsonl").into(),
        dev: 1,
        ino: i as u64 + 1,
    };
    let next = source(SUCCESSORS);
    let old: Vec<_> = (0..SUCCESSORS).map(source).collect();
    let mut rotation = Rotation::default();
    let mut history = Vec::new();
    for (i, source) in old.iter().enumerate() {
        let seq = history.len() as u64 + 1;
        let target = if i < PENDING {
            BindingTarget::Pending {
                payload_session_id: source.session_id.clone(),
                payload_transcript_path: source.path.clone(),
            }
        } else {
            BindingTarget::Source(source.clone())
        };
        history.push(bound(seq, None, target, BindingCause::Startup, None));
        if i < PENDING {
            history.push(event(
                seq + 1,
                BindingRecord::Resolved {
                    resolves_seq: seq,
                    source: source.clone(),
                },
                Utc::now(),
            ));
        }
    }
    for source in old {
        let seq = history.len() as u64 + 1;
        let mut successor = hop(seq, &source, &next);
        successor.execution_nonce = "new".into();
        history.push(successor);
        rotation.successors.insert(
            source_key(&source),
            Successor {
                seq: Some(seq),
                tmux_session: Some("tmux".into()),
                ..Successor::from(next.clone())
            },
        );
    }
    while history.len() < CHECKPOINT as usize {
        let mut seen = event(
            history.len() as u64 + 1,
            BindingRecord::Rejected {
                detail: "not a bind".into(),
                closes: None,
            },
            Utc::now(),
        );
        seen.execution_nonce = "new".into();
        history.push(seen);
    }
    let count = history.len();
    let start = std::time::Instant::now();
    ReplacementHistory::new(history).project(&mut rotation, CHECKPOINT);
    let elapsed = start.elapsed();
    assert_eq!(rotation.successors.len(), SUCCESSORS);
    assert!(
        rotation
            .successors
            .values()
            .all(|successor| successor.replaced_by == Some(CHECKPOINT))
    );
    eprintln!(
        "replacement projection events={} successors={SUCCESSORS} elapsed={elapsed:?}",
        count
    );
}
