use crate::services::discord::session_transition::UnplacedLease;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
pub const UNPLACED_QUIET: Duration = Duration::from_secs(60);
const ENDED_KEPT: Duration = Duration::from_secs(3_600);

static IN_FLIGHT: LazyLock<Mutex<HashMap<String, Option<Instant>>>> = LazyLock::new(Mutex::default);
static PROCESS_SEEN: LazyLock<Instant> = LazyLock::new(Instant::now);

fn in_flight() -> MutexGuard<'static, HashMap<String, Option<Instant>>> {
    IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn launch_in_flight(nonce: &str) -> bool {
    matches!(in_flight().get(nonce), Some(None))
}

pub(crate) struct LaunchInFlight(String);

impl LaunchInFlight {
    pub(crate) fn begin(nonce: &str) -> Arc<Self> {
        LazyLock::force(&PROCESS_SEEN);
        let mut launches = in_flight();
        launches.retain(|_, ended| ended.is_none_or(|at| at.elapsed() < ENDED_KEPT));
        launches.insert(nonce.to_owned(), None);
        Arc::new(Self(nonce.to_owned()))
    }

    pub(crate) fn nonce(&self) -> &str {
        &self.0
    }
}

impl Drop for LaunchInFlight {
    fn drop(&mut self) {
        in_flight().insert(self.0.clone(), Some(Instant::now()));
    }
}

pub(crate) fn quiet_since(nonce: &str, created: SystemTime, quiet: Duration) -> Result<(), String> {
    let since = match in_flight().get(nonce) {
        Some(None) => return Err("launch in flight".into()),
        Some(Some(ended)) => *ended,
        None => *PROCESS_SEEN,
    };
    let created_age = created.elapsed().unwrap_or(Duration::ZERO);
    if since.elapsed() < quiet || created_age < quiet {
        return Err("launch too recent".into());
    }
    Ok(())
}

pub(crate) type BorrowedLease<'a> = &'a UnplacedLease;
#[cfg(unix)]
pub(crate) type OwnedLease = UnplacedLease;

pub fn quiet() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(quiet) = QUIET.with(std::cell::Cell::get) {
        return quiet;
    }
    UNPLACED_QUIET
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static QUIET: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}
