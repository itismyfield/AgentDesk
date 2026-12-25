use super::host_start_support::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::channel_policy::Adoption;
use crate::services::tui_o::cutover::test_override::{self, ChannelsGuard};
use crate::services::tui_o::writer::WriterAlarm;
use crate::services::tui_o::writer::host::Readiness;
use crate::services::tui_o::writer::test_support::{CHANNEL, Harness, append, polls, row};
use std::path::PathBuf;
use std::sync::Arc;

pub(super) fn closed() -> Vec<u8> {
    let record = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    format!("{record}\n").into_bytes()
}

pub struct Open {
    pub harness: Harness,
    pub path: PathBuf,
    pub io: Arc<TestIo>,
    pub ready: Arc<Readiness>,
    _selected: ChannelsGuard,
}

impl Open {
    pub fn new() -> Self {
        let (harness, path) = fresh(startup);
        append(&path, &row("m0", "asked"));
        harness.gate.acquired();
        let _selected = test_override::reserve_channels(&[(CHANNEL, ClaudeTui)]);
        let io = TestIo::over(&harness);
        let ready = Arc::new(Readiness::default());
        Self {
            harness,
            path,
            io,
            ready,
            _selected,
        }
    }

    /// Hosts the channel and lets its first attempt run.
    pub async fn start(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let tasks = start_host(&self.harness, &self.io, &self.ready);
        polls(3).await;
        tasks
    }

    pub fn close(&self) {
        append(&self.path, &closed());
    }

    pub fn start_of_o(&self) -> Option<u64> {
        let init = self.harness.store.read_init(CHANNEL).unwrap()?;
        init.sources.first().map(|source| source.delivery_start)
    }

    pub fn len(&self) -> u64 {
        std::fs::metadata(&self.path).unwrap().len()
    }

    pub fn alarms(&self) -> Vec<(u64, WriterAlarm)> {
        self.io.alarms.0.lock().unwrap().clone()
    }

    pub fn assert_waiting(&self, why: &str) {
        assert_eq!(adoption(CHANNEL), Adoption::Deferred, "{why}");
        assert!(!self.harness.store.has_channel_dir(CHANNEL), "{why}");
        assert_eq!(self.alarms(), [], "{why}");
        assert!(!self.ready.is_ready(CHANNEL), "{why}");
    }

    pub async fn assert_adopted(&self) {
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        assert_eq!(
            self.start_of_o(),
            Some(self.len()),
            "O starts at the closed transcript's exact end"
        );
        assert_eq!(self.alarms(), [], "a deferred adoption abandons nothing");
        append(&self.path, &row("m9", "next"));
        polls(3).await;
        assert!(self.ready.is_ready(CHANNEL));
        assert_eq!(self.harness.port.posts(), ["next"]);
    }
}
