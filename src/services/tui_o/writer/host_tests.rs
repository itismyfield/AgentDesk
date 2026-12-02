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
#[path = "late_adopt_binding_tests.rs"]
mod late_binding;
#[path = "late_adopt_cleanup_tests.rs"]
mod late_cleanup;
#[path = "late_adopt_host_tests.rs"]
mod late_host;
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

fn abort(tasks: Vec<tokio::task::JoinHandle<()>>) {
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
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


#[cfg(unix)]
#[path = "host_renumber_tests.rs"]
mod renumber;

#[cfg(unix)]
#[path = "readers_host_tests.rs"]
mod readers_host;

#[cfg(unix)]
#[path = "s2a_actor_tests.rs"]
mod s2a;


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
