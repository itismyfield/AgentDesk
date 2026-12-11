use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Neither `Clone` nor `Copy`, like the runtime the Discord layer hands in.
struct FixtureHost {
    lifecycle: IntakeWorkerLifecycle,
    shutting_down: Arc<AtomicBool>,
}

impl IntakeHost for FixtureHost {
    fn intake_lifecycle(&self) -> &IntakeWorkerLifecycle {
        &self.lifecycle
    }

    fn shutdown_probe(&self) -> ShutdownProbe {
        let flag = Arc::clone(&self.shutting_down);
        Box::new(move || flag.load(Ordering::Acquire))
    }
}

#[test]
fn a_shutdown_probe_reads_its_hosts_flag_live() {
    let host = FixtureHost {
        lifecycle: IntakeWorkerLifecycle::default(),
        shutting_down: Arc::new(AtomicBool::new(false)),
    };
    let probe = host.shutdown_probe();
    assert!(!probe());
    host.shutting_down.store(true, Ordering::Release);
    assert!(probe());
    assert!(!host.intake_lifecycle().admission_is_fenced());
}
