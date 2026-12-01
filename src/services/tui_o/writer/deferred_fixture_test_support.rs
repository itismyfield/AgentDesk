//! A selected channel whose transcript ends in an open turn Legacy has read and delivered.

use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::channel_policy::Adoption;
use crate::services::tui_o::cutover::test_override::{self, ChannelsGuard};
use crate::services::tui_o::writer::WriterAlarm;
use crate::services::tui_o::writer::activation::test_hook::{self, Step};
use crate::services::tui_o::writer::adoption::{LegacyCursor, LegacyView};
use crate::services::tui_o::writer::host::Readiness;
use crate::services::tui_o::writer::test_support::{CHANNEL, Harness, append, polls, row};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Legacy's relay as it moves: cursor and delivered frontier on `path`, and how often a pin read them.
pub struct Moving {
    pub(super) path: Mutex<PathBuf>,
    pub(super) cursor: AtomicU64,
    pub frontier: AtomicU64,
    pub(super) reads: AtomicUsize,
}

impl Moving {
    /// Legacy has read and delivered all of `path`.
    pub(super) fn caught_up(&self, path: &Path) {
        let end = std::fs::metadata(path).unwrap().len();
        *self.path.lock().unwrap() = path.to_path_buf();
        self.cursor.store(end, Ordering::SeqCst);
        self.frontier.store(end, Ordering::SeqCst);
    }

    pub(super) fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl LegacyView for Moving {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, _: &str) -> LegacyCursor {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let path = self.path.lock().unwrap().clone();
        let offset = self.cursor.load(Ordering::SeqCst);
        LegacyCursor::Bound { path, offset }
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        Some(self.frontier.load(Ordering::SeqCst))
    }

    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

pub(super) fn closed() -> Vec<u8> {
    let record = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    format!("{record}\n").into_bytes()
}

/// A selected channel whose transcript ends in an open turn Legacy has read and delivered.
pub struct Open {
    pub harness: Harness,
    pub path: PathBuf,
    pub io: Arc<TestIo>,
    pub legacy: Arc<Moving>,
    pub ready: Arc<Readiness>,
    _selected: ChannelsGuard,
}

impl Open {
    pub fn new() -> Self {
        let (harness, path) = fresh(startup);
        append(&path, &row("m0", "asked"));
        harness.gate.acquired();
        let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
        let io = TestIo::over(&harness);
        let legacy = Arc::new(Moving {
            path: Mutex::new(path.clone()),
            cursor: AtomicU64::default(),
            frontier: AtomicU64::default(),
            reads: AtomicUsize::default(),
        });
        legacy.caught_up(&path);
        *io.legacy.lock().unwrap() = Some(Arc::clone(&legacy) as Arc<dyn LegacyView>);
        let ready = Arc::new(Readiness::default());
        Self {
            harness,
            path,
            io,
            legacy,
            ready,
            _selected,
        }
    }

    /// Hosts the channel and lets its first attempt run.
    pub(super) async fn start(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let tasks = start_host(&self.harness, &self.io, &self.ready);
        polls(3).await;
        tasks
    }

    /// The TUI closes the turn and Legacy delivers it.
    pub fn close(&self) {
        append(&self.path, &closed());
        self.legacy.caught_up(&self.path);
    }

    pub(super) fn facts(&self) -> usize {
        let calls = self.io.calls();
        calls
            .iter()
            .filter(|call| **call == ("facts", CHANNEL))
            .count()
    }

    pub(super) fn start_of_o(&self) -> Option<u64> {
        let init = self.harness.store.read_init(CHANNEL).unwrap()?;
        init.sources.first().map(|source| source.delivery_start)
    }

    pub fn len(&self) -> u64 {
        std::fs::metadata(&self.path).unwrap().len()
    }

    pub fn alarms(&self) -> Vec<(u64, WriterAlarm)> {
        self.io.alarms.0.lock().unwrap().clone()
    }

    pub(super) fn assert_waiting(&self, why: &str) {
        assert_eq!(adoption(CHANNEL), Adoption::Deferred, "{why}");
        assert!(!self.harness.store.has_channel_dir(CHANNEL), "{why}");
        assert_eq!(self.alarms(), [], "{why}");
        assert!(!self.ready.is_ready(CHANNEL), "{why}");
    }

    /// Committed at Legacy's cursor, with a ready actor that posts the next unit once.
    pub(super) async fn assert_adopted(&self) {
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        assert_eq!(
            self.start_of_o(),
            Some(self.len()),
            "O starts at Legacy's cursor"
        );
        assert_eq!(self.alarms(), [], "a deferred adoption abandons nothing");
        append(&self.path, &row("m9", "next"));
        polls(3).await;
        assert!(self.ready.is_ready(CHANNEL));
        assert_eq!(self.harness.port.posts(), ["next"]);
    }
}

/// Hooks are process-wide and keyed by channel, so a test that sets one runs in its own process.
pub fn isolated(name: &str) -> bool {
    test_override::isolated_binding_case(name)
}

pub fn hook_reached(step: Step, then: impl FnOnce() + Send + 'static) -> Arc<AtomicBool> {
    let reached = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&reached);
    test_hook::set(CHANNEL, step, move || {
        then();
        seen.store(true, Ordering::SeqCst);
        Ok(())
    });
    reached
}
