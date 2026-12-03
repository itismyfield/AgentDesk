use super::run_diagnostics::{self, RunEntryPath};
use super::store::{ClaimedRoutineRun, RoutineStore};

pub struct DueTickOptions<'a> {
    pub max_due_per_tick: u32,
    pub instance_id: Option<&'a str>,
}

impl From<u32> for DueTickOptions<'_> {
    fn from(max_due_per_tick: u32) -> Self {
        Self {
            max_due_per_tick,
            instance_id: None,
        }
    }
}

impl DueTickOptions<'_> {
    pub(super) async fn record_start(&self, store: &RoutineStore, run: &ClaimedRoutineRun) {
        run_diagnostics::started(store, run, RunEntryPath::Scheduled, self.instance_id).await;
    }
}
