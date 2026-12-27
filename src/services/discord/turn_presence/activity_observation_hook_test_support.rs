use super::lock;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

type Reads = Vec<(u64, u64, bool)>;

type ReadStages = Arc<Mutex<Vec<(&'static str, Reads)>>>;

static READ_TRACES: LazyLock<Mutex<HashMap<u64, ReadStages>>> = LazyLock::new(Default::default);

pub struct ReadTrace(u64, ReadStages);

impl ReadTrace {
    pub fn new(channel: u64) -> Self {
        let stages: ReadStages = Arc::default();
        assert!(lock(&READ_TRACES).insert(channel, stages.clone()).is_none());
        Self(channel, stages)
    }
    pub fn take(&self) -> Vec<(&'static str, Reads)> {
        std::mem::take(&mut *lock(&self.1))
    }
}

impl Drop for ReadTrace {
    fn drop(&mut self) {
        lock(&READ_TRACES).remove(&self.0);
    }
}

pub(in crate::services::discord) fn record_io(channel: u64, stage: &'static str, reads: Reads) {
    if let Some(stages) = lock(&READ_TRACES).get(&channel) {
        #[cfg(target_os = "linux")]
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        #[cfg(not(target_os = "linux"))]
        let tid = format!("{:?}", std::thread::current().id());
        eprintln!("S1_IO_WORKER channel={channel} stage={stage} tid={tid}");
        lock(stages).push((stage, reads));
    }
}
