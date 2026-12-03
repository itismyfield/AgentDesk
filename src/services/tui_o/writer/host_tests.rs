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
use crate::services::tui_prompt_dedupe::binding_events as p5;
#[cfg(unix)]
use chrono::TimeDelta;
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
