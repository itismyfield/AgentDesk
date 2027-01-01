pub(crate) use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::{self, test_override};
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::{HostIo, HostParts, Readiness, start};

use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, MAX_READ_BYTES, ShadowProvider, SourceId,
};
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::ledger::PieceOutcome;
use crate::services::tui_o::writer::actor::POLL_INTERVAL;
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::test_support::{
    CHANNEL, FakeLease, FakePort, Harness, Writer, outcome, piece,
};
use crate::services::tui_o::writer::{WriterAlarm, WriterConfig, deliver};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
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

#[tokio::test(start_paused = true)]
async fn a_closed_bound_turn_is_pinned_at_eof_without_reposting() {
    let closed = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    let history = [row("m0", "old body"), format!("{closed}\n").into_bytes()].concat();
    let (harness, path) = fresh(startup);
    append(&path, &history);
    let eof = std::fs::metadata(&path).unwrap().len();
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let tasks = start_host(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    assert!(ready.is_ready(CHANNEL));
    let init = harness.store.read_init(CHANNEL).unwrap().unwrap();
    assert_eq!(init.sources[0].delivery_start, eof);
    assert!(harness.port.posts().is_empty());
    assert!(io.alarms.0.lock().unwrap().is_empty());
    append(&path, &row("m1", "new body"));
    polls(6).await;
    assert_eq!(harness.port.posts(), ["new body"]);
    abort(tasks);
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
#[path = "hosted_resume_tests.rs"]
mod hosted_resume;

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

#[tokio::test(start_paused = true)]
async fn an_unregistered_member_starts_no_writer_and_rebinding_resumes_its_store() {
    let (harness, path, source) = switched_over(&row("m0", "before the switch"));
    p5_log(harness._runtime.path(), CHANNEL, &startup(source));
    harness.gate.acquired();
    let saved = std::fs::read(init_path(&harness, CHANNEL)).unwrap();
    let missing = format!("tui_o:binding_missing:{CHANNEL}");
    for (registered, pending) in [(true, false), (false, false), (false, true), (true, true)] {
        if registered && !pending {
            append(&path, &row("sent", "delivered"));
        }
        if pending && !registered {
            append(&path, &row("m1", "undelivered"));
        }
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
        let reboot =
            || BootChannels::reboot_from_store_for_test(&config, harness._runtime.path()).unwrap();
        if !registered {
            let alarms = crate::logging::tests::capture_logs_with_default_filter(|| {
                reboot();
                reboot();
            });
            assert_eq!(
                alarms
                    .lines()
                    .filter(|line| line.contains("WARN") && line.contains("binding_missing"))
                    .count(),
                usize::from(pending),
                "{alarms}"
            );
            assert!(!crate::services::tui_o::alarm::health_reasons().contains(&missing));
        }
        let boot = reboot();
        assert!(boot.channels().contains(&CHANNEL));
        let _boot = test_override::force_boot(boot);
        if !registered {
            assert_eq!(
                cutover::peek_o_owns_tui_output_for_channel(CHANNEL, None),
                Ok(true)
            );
            assert_eq!(
                cutover::peek_o_owns_tui_output_for_channel(CHANNEL, Some(CodexTui)),
                Ok(true)
            );
        }
        assert_eq!(
            cutover::peek_o_owns_tui_output_for_channel(CHANNEL, Some(ClaudeTui)),
            Ok(true)
        );
        let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
        let tasks = start_host(&harness, &io, &ready);
        assert_eq!(tasks.len(), usize::from(registered));
        polls(3).await;
        assert_eq!(ready.is_ready(CHANNEL), registered);
        if !registered {
            assert!(io.calls().is_empty());
        }
        if registered && pending {
            assert_eq!(harness.port.posts(), ["delivered", "undelivered"]);
        } else {
            assert_eq!(harness.port.posts(), ["delivered"]);
        }
        if registered && !pending {
            append(
                &path,
                b"{\"type\":\"file-history-snapshot\",\"messageId\":\"sent\",\"snapshot\":{}}\n",
            );
            polls(3).await;
        }
        assert_eq!(std::fs::read(init_path(&harness, CHANNEL)).unwrap(), saved);
        abort(tasks);
        polls(2).await;
        if registered && pending {
            unused_store_opens_on_first_use(&harness, &path, reboot).await;
        }
    }
}

async fn unused_store_opens_on_first_use(
    harness: &Harness,
    path: &Path,
    reboot: impl Fn() -> BootChannels,
) {
    use crate::services::tui_o::writer::boot;
    let mut posts = harness.port.posts();
    let opened = || {
        let opening = |event: &boot::Event| event.stage == "recover" && event.status == "start";
        boot::events().iter().filter(|e| opening(e)).count()
    };
    for (owed, busy, days, opens, used) in [
        (false, false, 8, false, true),
        (true, false, 8, true, false),
        (false, true, 8, true, false),
        (false, false, 1, true, false),
        (false, false, 8, false, false),
        (false, false, 8, false, true),
    ] {
        if owed {
            append(path, &row("owed", "owed before the restart"));
            posts.push("owed before the restart".into());
        }
        let last = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
        let transcript = std::fs::File::options().append(true).open(path).unwrap();
        transcript.set_modified(last).unwrap();
        let _boot = test_override::force_boot(reboot());
        let (io, ready) = (TestIo::over(harness), Arc::new(Readiness::default()));
        io.busy.store(busy, Ordering::SeqCst);
        boot::capture();
        let tasks = start_host(harness, &io, &ready);
        polls(5).await;
        assert!(ready.accepts(CHANNEL));
        assert_eq!(opened(), usize::from(opens), "{owed} {busy} {days}");
        assert_eq!(harness.port.posts(), posts);
        if used {
            let pair = [
                format!("first {}", posts.len()),
                format!("second {}", posts.len()),
            ];
            let rows = pair.each_ref().map(|body| row(body, body));
            append(path, &rows.concat());
            posts.extend(pair);
            polls(6).await;
            assert!(ready.accepts(CHANNEL));
            assert_eq!(opened(), 1);
            assert_eq!(harness.port.posts(), posts);
        }
        assert_eq!(io.alarms.halted(), []);
        ready.retire(CHANNEL).await;
        assert!(!ready.is_hosted(CHANNEL));
        abort(tasks);
    }
}

#[path = "host_managed_tests.rs"]
mod managed;
