pub(crate) use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::{self, test_override};
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::runner::{RepostHook, Turned};
use crate::services::tui_o::store::ledger::PieceRecord;
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::adoption::{LegacyCursor, LegacyView};
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::{
    Custody, HostIo, HostParts, Readiness, RepostTurn, start,
};

use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, CapturedRecord, MAX_READ_BYTES, ShadowProvider, SourceId,
    UnitKey,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::store::{ChannelStore, InitSource, Initialized};
use crate::services::tui_o::writer::actor::POLL_INTERVAL;
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
use crate::services::tui_o::writer::pieces::{Derived, PieceWork, UnitDeriver};
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::test_support::{
    BOT, CHANNEL, FakeLease, FakePort, Harness, RESTART_POLICY_CALLS, Reply, Writer, ledger_path,
    outcome, piece, unit,
};
use crate::services::tui_o::writer::{ReaderConfig, WriterAlarm, WriterConfig, deliver};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
#[path = "host_bo_provider_tests.rs"]
mod bo_provider;
#[path = "late_adopt_binding_tests.rs"]
mod late_binding;
#[path = "late_adopt_cleanup_tests.rs"]
mod late_cleanup;
#[path = "late_adopt_host_tests.rs"]
mod late_host;
#[path = "repair_io_tests.rs"]
mod repair_io;
#[cfg(unix)]
#[path = "thread_child_host_tests.rs"]
mod thread_child;
use crate::services::tui_prompt_dedupe::binding_events as p5;
#[cfg(unix)]
use chrono::TimeDelta;

const OTHER: u64 = 8;

fn host(harness: &Harness, io: &Arc<TestIo>, pg: bool, ready: &Arc<Readiness>) -> usize {
    hosted(harness, io, pg, ready).len()
}

fn empty_init(channel: u64) -> Initialized {
    let (initial_anchor, build_digest, at) = (100, "b".to_string(), Utc::now());
    Initialized {
        policy_parent: None,
        channel,
        sources: Vec::new(),
        initial_anchor,
        build_digest,
        at,
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_selected_channel_gets_an_actor_and_it_is_ready_only_while_owned() {
    let (harness, path, source) = switched_over(&row("m0", "before the switch"));
    harness
        .store
        .init_fixture_channel(&empty_init(OTHER))
        .unwrap();
    let startup = p5_event(CHANNEL, "claude", p5::BindingTarget::Source(source));
    p5_log(harness._runtime.path(), CHANNEL, &startup);
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    assert_eq!(host(&harness, &io, true, &ready), 1);
    append(&path, &row("m1", "first"));
    polls(3).await;
    // Bindings are read once per host; a lease is taken for each writer it starts.
    let expected = [("port", 0), ("bindings", CHANNEL), ("lease", 0)];
    assert_eq!(io.calls(), expected, "the unselected channel gets nothing");
    assert!(
        !ready.is_ready(CHANNEL),
        "a resumed actor alone is not ready"
    );
    assert!(io.alarms.has(CHANNEL, &WriterAlarm::PausedNoGateway));
    assert!(harness.port.posts().is_empty());
    harness.gate.acquired();
    polls(3).await;
    assert!(ready.is_ready(CHANNEL) && !ready.is_ready(OTHER));
    assert_eq!(harness.port.posts(), ["first"]);
    assert_eq!(
        host(&harness, &io, true, &ready),
        0,
        "one actor per channel"
    );
    harness.gate.lost();
    polls(1).await;
    assert!(!ready.is_ready(CHANNEL));
    assert_eq!(io.alarms.halted(), []);
}

#[tokio::test(start_paused = true)]
async fn a_published_flag_alone_does_not_accept_work() {
    let (harness, _, source) = switched_over(&row("m0", "before the switch"));
    let startup = p5_event(CHANNEL, "claude", p5::BindingTarget::Source(source));
    p5_log(harness._runtime.path(), CHANNEL, &startup);
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    harness.gate.acquired();
    let hosts = hosted(&harness, &io, true, &ready);
    polls(3).await;
    assert!(ready.is_ready(CHANNEL) && ready.accepts(CHANNEL));
    harness.gate.lost();
    assert!(
        ready.is_ready(CHANNEL),
        "the published flag still trails the gate"
    );
    assert!(!ready.accepts(CHANNEL), "a lost gate takes no work");
    harness.gate.acquired();
    polls(1).await;
    assert!(ready.accepts(CHANNEL));
    hosts.iter().for_each(|host| host.abort());
    polls(3).await;
    assert!(!ready.is_ready(CHANNEL), "the exited host closes readiness");
    assert!(!ready.accepts(CHANNEL), "an ended actor takes no work");
}

/// Each actor the host starts gets the host's re-post turn, and runs it every poll.
#[tokio::test(start_paused = true)]
async fn f6_every_hosted_actor_runs_the_hosts_repost_turn() {
    let (harness, _, source) = switched_over(b"");
    let startup = p5_event(CHANNEL, "claude", p5::BindingTarget::Source(source));
    p5_log(harness._runtime.path(), CHANNEL, &startup);
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    harness.gate.acquired();
    assert_eq!(host(&harness, &io, true, &ready), 1);
    polls(3).await;
    assert!(io.repost_turns.load(Ordering::SeqCst) >= 2);
}

#[test]
fn nothing_is_hosted_while_the_writer_is_off_or_selects_no_channel() {
    let unprepared =
        || -> HostParts<TestIo> { panic!("nothing is owned, yet host parts were built") };
    let empty = test_override::force_channels(&[]);
    assert!(start(ShadowProvider::Claude, true, unprepared).is_empty());
    drop(empty);
    let _foreign = test_override::force_foreign(&[(CHANNEL, ClaudeTui)], "home");
    assert!(
        start(ShadowProvider::Claude, true, unprepared).is_empty(),
        "off the O home"
    );
}

#[tokio::test(start_paused = true)]
async fn another_providers_channel_is_left_to_its_own_bot() {
    let (harness, _, _) = switched_over(&row("m0", "before the switch"));
    let _selected = test_override::force_channels(&[(CHANNEL, CodexTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    assert_eq!(host(&harness, &io, true, &ready), 0);
    assert_eq!(io.calls(), []);
}

#[tokio::test(start_paused = true)]
async fn a_channel_without_its_own_recovered_store_is_held_without_an_actor() {
    let (harness, _, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let store_dir = harness._runtime.path().join("o_store");
    let foreign = 10;
    copy_dir(
        &store_dir.join(CHANNEL.to_string()),
        &store_dir.join(foreign.to_string()),
    );
    let _selected = test_override::force_channels(&[(foreign, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    assert_eq!(host(&harness, &io, true, &ready), 1);
    polls(3).await;
    assert_eq!(io.calls(), [], "no gateway, lease or binding is taken");
    assert!(harness.port.posts().is_empty());
    let halted = io.alarms.halted();
    assert!(
        matches!(halted.as_slice(), [(c, detail)] if *c == foreign && detail.contains("init names another channel")),
        "{halted:?}"
    );
    assert!(!ready.is_ready(foreign));

    let bare = Harness::new();
    std::fs::remove_file(bare._runtime.path().join("o_store").join("o_era")).unwrap();
    let io = TestIo::over(&bare);
    let _bare = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    assert_eq!(host(&bare, &io, true, &ready), 1);
    polls(1).await;
    assert!(io.alarms.halted()[0].1.contains("no writer era"));
    assert_eq!(io.calls(), []);
}

#[tokio::test(start_paused = true)]
async fn an_actor_that_cannot_resume_its_sources_is_never_ready() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    std::fs::remove_file(&path).unwrap();
    harness.gate.acquired();
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    assert_eq!(host(&harness, &io, true, &ready), 1);
    polls(3).await;
    assert!(!ready.is_ready(CHANNEL));
    let halted = io.alarms.halted();
    assert!(matches!(halted.as_slice(), [(CHANNEL, detail)] if detail.contains("source reopen")));
}

#[tokio::test(start_paused = true)]
async fn latest_missing_source_without_absence_observation_stays_halted() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.channel().set_binding_checkpoint(0).unwrap();
    std::fs::remove_file(path).unwrap();
    harness.gate.acquired();
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let tasks = hosted(&harness, &io, true, &ready);
    polls(3).await;
    assert!(!ready.accepts(CHANNEL));
    assert!(
        matches!(io.alarms.halted().as_slice(), [(CHANNEL, detail)] if detail.contains("source reopen"))
    );
    abort(tasks);
}

#[tokio::test(start_paused = true)]
async fn stale_halt_cleared_only_after_resume() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.channel().set_binding_checkpoint(0).unwrap();
    let aside = path.with_extension("held");
    std::fs::rename(&path, &aside).unwrap();
    harness.gate.acquired();
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let health = Arc::new(crate::services::tui_o::alarm::AlarmHealth::default());
    let mut io = TestIo::over(&harness);
    Arc::get_mut(&mut io).unwrap().alarms.2 = Some(Arc::new(
        crate::services::tui_o::alarm::AlarmRouter::new(None, None, health.clone()),
    ));
    let reason = format!("tui_o:halted:{CHANNEL}");
    for cycle in 0..3 {
        let ready = Arc::new(Readiness::default());
        let tasks = hosted(&harness, &io, true, &ready);
        for sample in 0..3 {
            polls(1).await;
            assert!(!ready.accepts(CHANNEL));
            assert!(
                health
                    .current_at(std::time::Instant::now())
                    .contains(&reason),
                "failed resume must retain halted health: cycle={cycle} sample={sample}"
            );
            assert!(
                !io.alarms
                    .1
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, action)| *action == "cleared"),
                "a transient health gap is forbidden even between samples"
            );
        }
        abort(tasks);
    }
    std::fs::rename(&aside, &path).unwrap();
    let ready = Arc::new(Readiness::default());
    let tasks = hosted(&harness, &io, true, &ready);
    polls(3).await;
    assert!(ready.accepts(CHANNEL), "{:?}", io.alarms.halted());
    assert!(
        !health
            .current_at(std::time::Instant::now())
            .contains(&reason),
        "successful resume must clear the old halted health reason"
    );
    assert!(
        io.alarms
            .1
            .lock()
            .unwrap()
            .iter()
            .any(|(_, action)| *action == "cleared")
    );
    abort(tasks);
}

#[tokio::test(start_paused = true)]
async fn without_a_pg_gateway_lease_a_selected_channel_is_held_and_stays_with_o() {
    let (harness, _, _) = switched_over(&row("m0", "before the switch"));
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    assert_eq!(host(&harness, &io, false, &ready), 0);
    harness.gate.acquired();
    polls(3).await;
    assert_eq!(io.calls(), []);
    let halted = io.alarms.halted();
    assert!(matches!(halted.as_slice(), [(CHANNEL, detail)] if detail.contains("no PG gateway")));
    assert!(!ready.is_ready(CHANNEL));
    let owned = cutover::o_owns_tui_output_for_channel(CHANNEL, Some(ClaudeTui));
    assert_eq!(owned, Ok(true), "Legacy does not take the body back");
}

#[test]
fn a_recovered_channel_knows_its_newest_post_while_the_gateway_is_down() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let (harness, posted) = runtime.block_on(async {
        let (harness, _, _) = switched_over(&row("m0", "before the switch"));
        harness.gate.acquired();
        let mut writer = harness.writer();
        assert_eq!(writer.deliver(&piece("m1", "hello")).await, Step::Done);
        let Some(PieceOutcome::Posted(posted)) = outcome(&mut writer, "m1") else {
            panic!("piece not posted");
        };
        drop(writer);
        (harness, posted)
    });
    // Serialize the simulated reboot on the test thread, outside the actor future.
    let _restart = deliver::forget_posted_for_tests(CHANNEL);
    runtime.block_on(async {
        let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
        io.port_down.store(true, Ordering::SeqCst);
        let tasks = hosted(&harness, &io, true, &ready);
        polls(3).await;
        assert_eq!(
            io.calls(),
            [("port", 0)],
            "the actor still waits for its gateway"
        );
        assert!(deliver::last_posted(CHANNEL) >= Some(posted));
        abort(tasks);
    });
}

#[test]
fn a_channel_binding_log_carries_each_production_event_of_its_channel_and_provider_only() {
    let root = tempfile::tempdir().unwrap();
    p5::set_test_root(Some(root.path()));
    let logs = [(CHANNEL, "claude"), (OTHER, "claude"), (9, "codex")];
    for (channel, provider) in logs {
        let new = p5::BindingTarget::Pending {
            payload_session_id: format!("s{channel}"),
            payload_transcript_path: None,
        };
        p5_log(root.path(), channel, &p5_event(channel, provider, new));
    }
    let log = ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude);
    let events = log.binding_events_since(CHANNEL, 0).unwrap();
    let seen: Vec<_> = events.iter().map(|e| (e.seq, e.channel_id)).collect();
    assert_eq!(seen, [(1, CHANNEL)]);
    let pending = &events[0].record;
    assert!(
        matches!(pending, BindingRecord::Bound { new: BindingTarget::Pending { payload_session_id, .. }, .. } if payload_session_id == "s7")
    );
    assert!(log.binding_events_since(OTHER, 0).is_err());
    let codex = ChannelBindingLog::new(9, ShadowProvider::Claude);
    assert!(codex.binding_events_since(9, 0).is_err());

    let (harness, _, old) = switched_over(b"");
    let path = old.path.with_file_name("foreign.jsonl");
    std::fs::write(&path, b"").unwrap();
    let new = source_id_for("foreign", &path).unwrap();
    let mut store = harness.channel();
    store.attach_source(&new).unwrap();
    store.set_binding_checkpoint(1).unwrap();
    let foreign = p5::BindingTarget::Source(new);
    let mut value: serde_json::Value =
        serde_json::from_slice(&p5_event(CHANNEL, "codex", foreign)).unwrap();
    value["old"] = serde_json::to_value(&old).unwrap();
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    p5_log(root.path(), CHANNEL, &line);
    p5::forget_channel_for_tests(CHANNEL);
    let mut writer = harness.writer();
    let mut sources = crate::services::tui_o::writer::rotation::Sources::new(
        CHANNEL,
        ShadowProvider::Claude,
        Arc::new(ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude)),
    );
    sources
        .resume(
            &mut writer,
            &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
            &mut VecDeque::new(),
        )
        .unwrap();
    assert!(writer.store().rotation().unwrap().successors.is_empty());
    assert!(
        harness
            .alarms
            .taken()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::BindingLogUnavailable { .. }))
    );
    p5::set_test_root(None);
}

fn abort(tasks: Vec<tokio::task::JoinHandle<()>>) {
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
}

#[tokio::test(start_paused = true)]
async fn a_new_empty_channel_gets_one_first_init_and_a_ready_actor_that_a_restart_reuses() {
    let (harness, path) = fresh(startup);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let tasks = start_host(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(io.alarms.halted(), []);
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    let era = harness.store.read_era().unwrap().unwrap();
    assert_eq!(era.initial_channels, [CHANNEL]);
    let init = harness.store.read_init(CHANNEL).unwrap().unwrap();
    let source = source_id_for("s1", &path).unwrap();
    let attached: Vec<_> = init
        .sources
        .iter()
        .map(|s| (&s.source_id, s.delivery_start))
        .collect();
    assert_eq!(attached, [(&source, 0)]);
    assert!(
        ready.is_ready(CHANNEL),
        "the actor resumed over the new init"
    );
    let calls = io.calls();
    let at = |name| calls.iter().position(|call| call.0 == name).unwrap();
    assert!(
        at("facts") < at("adopted") && at("adopted") < at("port"),
        "a committed first activation is reported before the actor can take work: {calls:?}"
    );
    append(&path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first"]);

    abort(tasks);
    polls(2).await;
    let written = std::fs::read(init_path(&harness, CHANNEL)).unwrap();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let _tasks = start_host(&harness, &io, &ready);
    append(&path, &row("m2", "second"));
    polls(3).await;
    assert!(
        !io.calls().contains(&("facts", CHANNEL)) && !io.calls().contains(&("adopted", CHANNEL)),
        "a restart recovers, it does not activate"
    );
    assert_eq!(
        std::fs::read(init_path(&harness, CHANNEL)).unwrap(),
        written
    );
    assert_eq!(harness.store.read_era().unwrap().unwrap(), era);
    assert!(ready.is_ready(CHANNEL));
    assert_eq!(harness.port.posts(), ["first", "second"]);
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_is_not_new_and_empty_is_held_without_any_store() {
    let facts = |edit: fn(&mut ActivationFacts)| {
        let mut facts = ActivationFacts::default();
        edit(&mut facts);
        Ok(facts)
    };
    let pending = |source| {
        let pending = p5::BindingTarget::Pending {
            payload_session_id: "s2".into(),
            payload_transcript_path: None,
        };
        let mut later: serde_json::Value =
            serde_json::from_slice(&p5_event(CHANNEL, "claude", pending)).unwrap();
        later["seq"] = 2.into();
        [
            startup(source),
            serde_json::to_vec(&later).unwrap(),
            b"\n".to_vec(),
        ]
        .concat()
    };
    let codex = |source| p5_event(CHANNEL, "codex", p5::BindingTarget::Source(source));
    let unbound = |_: SourceId| Vec::new();
    type Case = (
        &'static str,
        Result<ActivationFacts, String>,
        fn(SourceId) -> Vec<u8>,
        &'static [u8],
        bool,
    );
    let cases: [Case; 10] = [
        (
            "open intake rows",
            facts(|f| f.open_intake = 1),
            startup,
            b"",
            true,
        ),
        (
            "sessions on another node",
            facts(|f| f.runner_sessions = 1),
            startup,
            b"",
            true,
        ),
        (
            "node override to runner",
            facts(|f| f.node_override = Some("runner".into())),
            startup,
            b"",
            true,
        ),
        (
            "Legacy retains delivery custody",
            facts(|_| ()),
            startup,
            b"",
            true,
        ),
        ("no PG pool", Err("no PG pool".into()), startup, b"", true),
        ("no PG gateway lease", facts(|_| ()), startup, b"", false),
        ("no source is bound", facts(|_| ()), unbound, b"", true),
        (
            "legacy cursor not established",
            facts(|_| ()),
            startup,
            b"legacy answer\n",
            true,
        ),
        ("still pending", facts(|_| ()), pending, b"", true),
        ("Codex", facts(|_| ()), codex, b"", true),
    ];
    for (why, facts, event, body, pg) in cases {
        let (harness, path) = fresh(event);
        append(&path, body);
        harness.gate.acquired();
        let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
        let io = TestIo::over(&harness);
        *io.facts.lock().unwrap() = facts;
        let custody = if why.starts_with("Legacy") {
            Custody::Row
        } else {
            Custody::Free
        };
        *io.custody.lock().unwrap() = Ok(custody);
        let ready = Arc::new(Readiness::default());
        host(&harness, &io, pg, &ready);
        polls(3).await;
        // A released channel's output stays with Legacy, so only an undecided one is held.
        let (halted, released) = (io.alarms.halted(), io.alarms.released());
        let (named, other) = if pg {
            (released, halted)
        } else {
            (halted, released)
        };
        assert!(
            matches!(named.as_slice(), [(CHANNEL, detail)] if detail.contains(why)),
            "{why}: {named:?}"
        );
        assert_eq!(other, [], "{why}");
        assert_eq!(harness.store.read_era().unwrap(), None, "{why}");
        assert!(!harness.store.has_channel_dir(CHANNEL), "{why}");
        assert!(!io.calls().iter().any(|(call, _)| *call == "port"), "{why}");
        assert!(
            !ready.is_ready(CHANNEL) && harness.port.posts().is_empty(),
            "{why}"
        );
        // Nothing was written, so Legacy keeps the channel; without a lease nothing was decided.
        let left = if pg {
            Adoption::Released
        } else {
            Adoption::Pending
        };
        assert_eq!(adoption(CHANNEL), left, "{why}");
    }
}

#[tokio::test(start_paused = true)]
async fn missing_or_damaged_store_state_holds_instead_of_a_first_init() {
    let (harness, _, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    std::fs::remove_file(init_path(&harness, CHANNEL)).unwrap();
    let orphan = init_path(&harness, OTHER);
    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    let empty = |source| p5_event(OTHER, "claude", p5::BindingTarget::Source(source));
    let path = harness._runtime.path().join("other.jsonl");
    std::fs::write(&path, b"").unwrap();
    p5_log(
        harness._runtime.path(),
        OTHER,
        &empty(source_id_for("s2", &path).unwrap()),
    );
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui), (OTHER, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    assert_eq!(host(&harness, &io, true, &ready), 2);
    polls(3).await;
    let halted = io.alarms.halted();
    let held = |channel, why: &str| halted.iter().any(|(c, d)| *c == channel && d.contains(why));
    assert!(held(CHANNEL, "era channel has no init"), "{halted:?}");
    assert!(held(OTHER, "store files but no init"), "{halted:?}");
    assert_eq!(adoption(OTHER), Adoption::Held, "store files keep O's hold");
    assert_eq!(io.alarms.released(), [], "a held channel is not released");
    assert!(!init_path(&harness, CHANNEL).exists() && !orphan.exists());
    assert!(
        !io.calls().contains(&("facts", CHANNEL)),
        "an era channel is never activated again"
    );

    let (damaged, _, _) = switched_over(&row("m0", "before the switch"));
    std::fs::write(init_path(&damaged, CHANNEL), b"{\"channel\":").unwrap();
    let (io, ready) = (TestIo::over(&damaged), Arc::new(Readiness::default()));
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    host(&damaged, &io, true, &ready);
    polls(3).await;
    assert!(matches!(io.alarms.halted().as_slice(), [(CHANNEL, d)] if d.contains("StoreDamage")));
    assert_eq!(
        std::fs::read(init_path(&damaged, CHANNEL)).unwrap(),
        b"{\"channel\":"
    );
    assert_eq!(io.calls(), []);
}

#[tokio::test(start_paused = true)]
async fn a_writer_that_stops_takes_no_work_before_its_next_poll() {
    let (harness, path, source) = switched_over(&row("m0", "before the switch"));
    let startup = p5_event(CHANNEL, "claude", p5::BindingTarget::Source(source));
    p5_log(harness._runtime.path(), CHANNEL, &startup);
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    harness.gate.acquired();
    let _hosts = hosted(&harness, &io, true, &ready);
    polls(3).await;
    assert!(ready.accepts(CHANNEL));
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Refused(403));
    append(&path, &row("m1", "refused"));
    for _ in 0..500 {
        if !harness.port.posts().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(harness.port.posts(), ["refused"]);
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert!(
        io.alarms
            .has(CHANNEL, &WriterAlarm::Blocked { status: 403 })
    );
    assert!(
        !ready.accepts(CHANNEL),
        "a stopped writer takes no work while its poll sleeps"
    );
}

#[tokio::test(start_paused = true)]
async fn a_gate_lost_while_activation_facts_are_read_creates_nothing_until_owned_again() {
    let (harness, _) = fresh(startup);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let gate = Arc::clone(&harness.gate);
    *io.on_facts.lock().unwrap() = Some(Box::new(move || gate.lost()));
    let _tasks = start_host(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(harness.store.read_era().unwrap(), None);
    assert!(!harness.store.has_channel_dir(CHANNEL));
    assert!(!ready.is_ready(CHANNEL) && !ready.accepts(CHANNEL));
    assert_eq!(io.alarms.halted(), [], "a lost gate is waited on, not held");
    harness.gate.acquired();
    polls(3).await;
    let facts = io
        .calls()
        .iter()
        .filter(|call| **call == ("facts", CHANNEL))
        .count();
    assert_eq!(facts, 2, "the facts are read again once Owned");
    let era = harness.store.read_era().unwrap().unwrap();
    assert_eq!(era.initial_channels, [CHANNEL]);
    assert!(ready.accepts(CHANNEL));
    assert_eq!(io.alarms.halted(), []);
}

/// Legacy holding its cursor at `cursor` on `path`, with its delivered frontier at `frontier`.
struct Cursor {
    path: PathBuf,
    cursor: u64,
    frontier: u64,
}

impl LegacyView for Cursor {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, _: &str) -> LegacyCursor {
        let (path, offset) = (self.path.clone(), self.cursor);
        LegacyCursor::Bound { path, offset }
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        Some(self.frontier)
    }

    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

#[tokio::test(start_paused = true)]
async fn a_closed_turn_legacy_has_not_delivered_is_given_up_only_after_the_stall() {
    let closed = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    let debt = [row("m0", "undelivered"), format!("{closed}\n").into_bytes()].concat();
    for held in [Custody::Row, Custody::Free] {
        let (harness, path) = fresh(startup);
        append(&path, &debt);
        harness.gate.acquired();
        let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
        let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
        let legacy = Cursor {
            path: path.clone(),
            cursor: debt.len() as u64,
            frontier: 0,
        };
        *io.legacy.lock().unwrap() = Some(Arc::new(legacy));
        *io.custody.lock().unwrap() = Ok(held);
        let tasks = start_host(&harness, &io, &ready);
        polls(3).await;
        // Legacy may still send the turn from its frontier, so nothing is given up at boot.
        assert_eq!(adoption(CHANNEL), Adoption::Deferred, "{held:?}");
        assert_eq!(*io.alarms.0.lock().unwrap(), [], "{held:?}");
        assert!(!harness.store.has_channel_dir(CHANNEL), "{held:?}");
        assert_eq!(harness.port.posts(), Vec::<String>::new(), "{held:?}");
        // A Legacy that never delivers it is given up once, only after the stall.
        let minutes = |n: u64| std::time::Duration::from_secs(n * 60);
        tokio::time::sleep(minutes(39)).await;
        assert_eq!(adoption(CHANNEL), Adoption::Deferred, "{held:?}");
        tokio::time::sleep(minutes(3)).await;
        assert_eq!(adoption(CHANNEL), Adoption::Committed, "{held:?}");
        let init = harness.store.read_init(CHANNEL).unwrap().unwrap();
        let (source, to) = (init.sources[0].source_id.clone(), debt.len() as u64);
        let abandoned = WriterAlarm::Abandoned {
            source,
            from: 0,
            to,
        };
        assert_eq!(
            *io.alarms.0.lock().unwrap(),
            [(CHANNEL, abandoned)],
            "{held:?}"
        );
        assert_eq!(harness.port.posts(), Vec::<String>::new(), "{held:?}");
        abort(tasks);
    }
}

/// The log the real judgment writes for A → Pending B (clear) → C → resume B → Pending D (clear)
/// resolved, read as O reads it: the superseded Pending B is passed by evidence in the log.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn o_recovers_past_a_superseded_pending_when_a_later_source_is_bound() {
    use crate::services::tui_o::writer::binding::BindingLog;
    let [a, b, c, d] = [(); 4].map(|_| uuid::Uuid::new_v4().to_string());
    let mut bound_a = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join(format!("{a}.jsonl"));
        let body = session_row(&a);
        std::fs::write(&path, &body).unwrap();
        let source_id = source_id_for(&a, &path).unwrap();
        bound_a = Some(path);
        let delivery_start = body.len() as u64;
        let prefix_hash = hex::encode(Sha256::digest(&body));
        vec![InitSource {
            source_id,
            delivery_start,
            prefix_hash,
        }]
    });
    harness.gate.acquired();
    let a_path = bound_a.unwrap();
    let path = |session: &str| a_path.with_file_name(format!("{session}.jsonl"));
    let pane = ProducerPane::launch(&a, &a_path);
    let bindings = Arc::new(BindingLog);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    append(&a_path, &row("m1", "a tail"));
    let prompt = "user_prompt_submit";
    pane.send("session_start", Some("clear"), &b, &path(&b), 10);
    std::fs::write(path(&c), session_row(&c)).unwrap();
    pane.send(prompt, None, &c, &path(&c), 20);
    std::fs::write(path(&b), session_row(&b)).unwrap();
    pane.send("session_start", Some("resume"), &b, &path(&b), 30);
    pane.send("session_start", Some("clear"), &d, &path(&d), 40);
    std::fs::write(path(&d), session_row(&d)).unwrap();
    pane.send(prompt, None, &d, &path(&d), 41);
    append(&path(&d), &row("n1", "d out"));
    assert_eq!(pane.bound().as_deref(), Some(d.as_str()), "[O:binding_d]");
    let events = bindings.binding_events_since(CHANNEL, 0).unwrap();
    let last = events.last().unwrap().seq;
    let pending = |e: &&BindingEvent| {
        matches!(
            &e.record,
            BindingRecord::Bound {
                new: BindingTarget::Pending { .. },
                ..
            }
        )
    };
    // The only Resolved names D, so B's Pending was passed, not resolved.
    let resolved = |e: &&BindingEvent| matches!(&e.record, BindingRecord::Resolved { source, .. } if source.session_id == d);
    let any = |e: &&BindingEvent| matches!(&e.record, BindingRecord::Resolved { .. });
    let counts = (
        events.iter().filter(pending).count(),
        events.iter().filter(any).count(),
        events.iter().filter(resolved).count(),
    );
    assert_eq!(
        counts,
        (2, 1, 1),
        "[O:pendings] only D's is resolved {events:#?}"
    );
    polls(6).await;
    let store = harness.channel();
    assert_eq!(
        store.binding_checkpoint().unwrap(),
        Some(last),
        "[O:checkpoint]"
    );
    let d_source = source_id_for(&d, &path(&d)).unwrap();
    assert!(store.cursor(&d_source).is_some(), "[O:d_reader]");
    assert_eq!(harness.port.posts(), ["a tail", "d out"], "[O:posts]");
    let stalled = |alarm: &WriterAlarm| matches!(alarm, WriterAlarm::BindingPending { .. });
    assert!(!harness.alarms.taken().iter().any(stalled), "[O:no_wait]");
    let (bound, _) =
        crate::services::tui_o::writer::adoption::logged(&events).expect("[O:fresh] adoptable");
    assert_eq!(bound.last().map(|s| &s.session_id), Some(&d), "[O:fresh]");

    // A restart of O and of the log writer reads the same log to the same place.
    halt(stop, task).await;
    p5::forget_channel_for_tests(CHANNEL);
    append(&path(&d), &row("n2", "d after restart"));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(6).await;
    let posts = harness.port.posts();
    assert_eq!(posts, ["a tail", "d out", "d after restart"], "[O:restart]");
    assert_eq!(
        harness.channel().binding_checkpoint().unwrap(),
        Some(last),
        "[O:restart]"
    );
    assert!(!harness.alarms.taken().iter().any(stalled), "[O:restart]");
    halt(stop, task).await;
}

/// The real judgment logs no record for a resume of the session the pane already holds verified,
/// so that hook proves no old source; a /clear it does log proves every hop of the pane.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_resume_the_log_keeps_unchanged_leaves_the_old_source_read_and_a_logged_clear_retires_it()
{
    use crate::services::tui_o::writer::binding::BindingLog;
    let [a, b, d] = [(); 3].map(|_| uuid::Uuid::new_v4().to_string());
    let mut bound_a = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join(format!("{a}.jsonl"));
        let body = session_row(&a);
        std::fs::write(&path, &body).unwrap();
        let source_id = source_id_for(&a, &path).unwrap();
        bound_a = Some(path);
        let delivery_start = body.len() as u64;
        let prefix_hash = hex::encode(Sha256::digest(&body));
        vec![InitSource {
            source_id,
            delivery_start,
            prefix_hash,
        }]
    });
    harness.gate.acquired();
    let a_path = bound_a.unwrap();
    let a_source = source_id_for(&a, &a_path).unwrap();
    let path = |session: &str| a_path.with_file_name(format!("{session}.jsonl"));
    let pane = ProducerPane::launch(&a, &a_path);
    let bindings = Arc::new(BindingLog);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    std::fs::write(path(&b), session_row(&b)).unwrap();
    pane.send("user_prompt_submit", None, &b, &path(&b), 10);
    assert_eq!(pane.bound().as_deref(), Some(b.as_str()), "[P21:bound_b]");
    let before = bindings.binding_events_since(CHANNEL, 0).unwrap();
    pane.send("session_start", Some("resume"), &b, &path(&b), 20);
    let after = bindings.binding_events_since(CHANNEL, 0).unwrap();
    assert_eq!(after, before, "[P21:unchanged]");
    polls(15).await;
    let retired = |source: &SourceId| harness.channel().cursor(source).unwrap().retired;
    assert!(!retired(&a_source), "[P21:unproven]");

    pane.send("session_start", Some("clear"), &d, &path(&d), 30);
    std::fs::write(path(&d), session_row(&d)).unwrap();
    pane.send("user_prompt_submit", None, &d, &path(&d), 31);
    assert_eq!(pane.bound().as_deref(), Some(d.as_str()), "[P21:bound_d]");
    polls(15).await;
    let b_source = source_id_for(&b, &path(&b)).unwrap();
    assert!(retired(&a_source), "[P21:clear_proves_a]");
    assert!(retired(&b_source), "[P21:clear_proves_b]");
    halt(stop, task).await;
}

#[path = "deferred_tests.rs"]
pub(crate) mod deferred;

#[cfg(unix)]
#[path = "resume_tests.rs"]
mod resume;

#[cfg(unix)]
#[path = "reclaim_tests.rs"]
mod reclaim;

#[cfg(test)]
#[path = "herdr_resume_tests.rs"]
mod herdr_resume;

#[cfg(unix)]
#[path = "clear_launch_tests.rs"]
mod clear_launch;

#[path = "rotation_unsettled_tests.rs"]
mod rotation_unsettled;

#[path = "host_first_init_tests.rs"]
mod first_init;

#[path = "host_managed_tests.rs"]
mod managed;

#[cfg(unix)]
#[path = "host_renumber_tests.rs"]
mod renumber;

#[cfg(unix)]
#[path = "readers_host_tests.rs"]
mod readers_host;

#[cfg(unix)]
#[path = "s2a_actor_tests.rs"]
mod s2a;

#[cfg(unix)]
#[path = "../repost/projection_tests.rs"]
mod receipt_projection;

#[tokio::test(start_paused = true)]
async fn an_unregistered_member_starts_no_writer_and_rebinding_resumes_its_store() {
    let (harness, _, source) = switched_over(&row("m0", "before the switch"));
    p5_log(harness._runtime.path(), CHANNEL, &startup(source));
    harness.gate.acquired();
    let saved = std::fs::read(init_path(&harness, CHANNEL)).unwrap();
    for registered in [false, true] {
        let agents = if registered {
            serde_json::json!([{"id": "fixture", "name": "Fixture", "channels": {
                "claude": {"id": CHANNEL.to_string(), "runtime": "tui"}
            }}])
        } else {
            serde_json::json!([])
        };
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "server": {}, "agents": agents,
            "tui_o": {"writer": {"all_tui": false, "channels": []}}
        }))
        .unwrap();
        // A second selected channel causes the real committed-store seed to run.
        let mut value = serde_json::to_value(config).unwrap();
        value["agents"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "selected", "name": "Selected", "channels": {
                    "codex": {"id": OTHER.to_string(), "runtime": "tui"}
                }
            }));
        value["tui_o"]["writer"]["channels"] = serde_json::json!([OTHER]);
        let config = serde_json::from_value::<crate::config::Config>(value).unwrap();
        let boot = BootChannels::validate(&config)
            .unwrap()
            .seeded_for_test(&config, |channels, _| {
                Ok(crate::services::tui_o::channel_policy::stored(
                    Some(harness._runtime.path()),
                    &channels
                        .union(&std::collections::BTreeSet::from([CHANNEL]))
                        .copied()
                        .collect(),
                ))
            })
            .unwrap();
        assert!(boot.channels().contains(&CHANNEL));
        let _boot = test_override::force_boot(boot);
        if !registered {
            assert_eq!(
                cutover::o_owns_tui_output_for_channel(CHANNEL, None),
                Ok(true)
            );
            assert_eq!(
                cutover::peek_o_owns_tui_output_for_channel(CHANNEL, Some(CodexTui)),
                Ok(true)
            );
        }
        let ran = std::cell::Cell::new(false);
        let body = cutover::claim_then_send(
            Some(cutover::BodyClaim::new(CHANNEL, Some(ClaudeTui))),
            || async { ran.set(true) },
        )
        .await;
        assert_eq!(body, Ok(cutover::BodySend::OwnedByO));
        assert!(!ran.get(), "no Legacy body or fallback closure");
        let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
        let tasks = start_host(&harness, &io, &ready);
        assert_eq!(tasks.len(), usize::from(registered));
        polls(3).await;
        assert_eq!(ready.is_ready(CHANNEL), registered);
        if !registered {
            assert!(io.calls().is_empty());
        }
        assert_eq!(std::fs::read(init_path(&harness, CHANNEL)).unwrap(), saved);
        abort(tasks);
        polls(2).await;
    }
}
