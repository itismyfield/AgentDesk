use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub const ADMISSION_ENV: &str = "ADK_HOSTED_ADMISSION";
const STOP_FILE: [&str; 2] = ["hosted", "admission-off"];

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StopCause {
        Env => "env",
        File => "file",
        ProbeError => "probe_error",
        ApprovalSnapshot => "approval_snapshot_unavailable",
    }
    pub fn as_str(self) -> &'static str
);

#[derive(Debug)]
pub struct Admission {
    env_stopped: bool,
    stop_file: Option<PathBuf>,
    latched: AtomicBool,
}

impl Admission {
    pub fn new(enabled: bool, stop_file: Option<PathBuf>) -> Self {
        Self {
            env_stopped: !enabled,
            stop_file,
            latched: AtomicBool::new(false),
        }
    }

    fn from_env(stop_file: impl FnOnce() -> Option<PathBuf>) -> Self {
        let enabled = crate::utils::env_flag(ADMISSION_ENV, true);
        Self::new(enabled, stop_file())
    }

    pub(crate) fn check(&self) -> Result<(), StopCause> {
        if self.env_stopped {
            return Err(StopCause::Env);
        }
        if self.latched.load(Ordering::SeqCst) {
            return Err(StopCause::File);
        }
        let Some(stop_file) = &self.stop_file else {
            return Err(StopCause::ProbeError);
        };
        match std::fs::metadata(stop_file) {
            Ok(_) => {
                self.latched.store(true, Ordering::SeqCst);
                Err(StopCause::File)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(StopCause::ProbeError),
        }
    }
}

pub(crate) fn stop_file_path() -> Option<PathBuf> {
    crate::config::runtime_root()
        .map(|root| STOP_FILE.iter().fold(root, |path, part| path.join(part)))
}

static PROCESS: OnceLock<Admission> = OnceLock::new();

pub fn check() -> Result<(), StopCause> {
    if crate::config::session_hosts::with_boot_migration(|metadata| {
        metadata.is_some_and(|metadata| metadata.admission_stopped())
    }) {
        return Err(StopCause::ApprovalSnapshot);
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED.with(|forced| forced.borrow().clone()) {
        return forced.check();
    }
    PROCESS
        .get_or_init(|| Admission::from_env(stop_file_path))
        .check()
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED: std::cell::RefCell<Option<std::sync::Arc<Admission>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub struct ForcedAdmission(Option<std::sync::Arc<Admission>>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_for_test(admission: Admission) -> ForcedAdmission {
    let forced = Some(std::sync::Arc::new(admission));
    ForcedAdmission(FORCED.with(|cell| cell.replace(forced)))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedAdmission {
    fn drop(&mut self) {
        FORCED.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

#[cfg(test)]
#[path = "hosted_admission_tests.rs"]
mod tests;
