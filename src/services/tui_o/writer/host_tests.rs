pub(crate) use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::runner::{RepostHook, Turned};
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, CapturedRecord, MAX_READ_BYTES, UnitKey,
};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::ledger::PieceRecord;
use crate::services::tui_o::writer::actor::POLL_INTERVAL;
use crate::services::tui_o::writer::adoption::{LegacyCursor, LegacyView};
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvents};
use crate::services::tui_o::writer::deliver::ChannelWriter;
use crate::services::tui_o::writer::host::{HostIo, Readiness, RepostTurn};
use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::test_support::{
    BOT, CHANNEL, FakeLease, FakePort, Harness, RESTART_POLICY_CALLS, Writer, ledger_path, unit,
};
use crate::services::tui_o::writer::{ReaderConfig, WriterConfig};
use sha2::Digest;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize};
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
#[cfg(unix)]
use chrono::TimeDelta;

const OTHER: u64 = 8;

fn host(harness: &Harness, io: &Arc<TestIo>, pg: bool, ready: &Arc<Readiness>) -> usize {
    hosted(harness, io, pg, ready).len()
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

fn abort(tasks: Vec<tokio::task::JoinHandle<()>>) {
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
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
