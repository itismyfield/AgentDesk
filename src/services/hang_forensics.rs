use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static PROCESS_START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn mono_ms() -> u64 {
    PROCESS_START.elapsed().as_millis() as u64
}

static DB_PROBES_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static DB_PROBES_STARTED: AtomicU64 = AtomicU64::new(0);
static DB_PROBES_FAILED: AtomicU64 = AtomicU64::new(0);
static LAST_DB_OK_AT: AtomicU64 = AtomicU64::new(0);
static LAST_DB_ERR_AT: AtomicU64 = AtomicU64::new(0);
static RUNTIME_TICKS: AtomicU64 = AtomicU64::new(0);
static LAST_RUNTIME_TICK_AT: AtomicU64 = AtomicU64::new(0);
static RUNTIME_WORKERS: AtomicU64 = AtomicU64::new(0);

pub const RUNTIME_TICK_PERIOD: std::time::Duration = std::time::Duration::from_secs(1);

pub const RUNTIME_TICK_STALE_MS: u64 = 5_000;

#[must_use = "the probe stays counted as in-flight until the guard is dropped"]
pub struct DbProbeGuard {
    settled: bool,
}

impl DbProbeGuard {
    pub fn new() -> Self {
        DB_PROBES_STARTED.fetch_add(1, Ordering::Relaxed);
        DB_PROBES_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        Self { settled: false }
    }

    pub fn finish(mut self, ok: bool) {
        let at = mono_ms().saturating_add(1);
        if ok {
            LAST_DB_OK_AT.store(at, Ordering::Relaxed);
        } else {
            DB_PROBES_FAILED.fetch_add(1, Ordering::Relaxed);
            LAST_DB_ERR_AT.store(at, Ordering::Relaxed);
        }
        self.settled = true;
        DB_PROBES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for DbProbeGuard {
    fn drop(&mut self) {
        if !self.settled {
            DB_PROBES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub(crate) async fn observe_db<T>(
    query: impl std::future::Future<Output = T>,
    succeeded: impl FnOnce(&T) -> bool,
) -> T {
    let guard = DbProbeGuard::new();
    let outcome = query.await;
    guard.finish(succeeded(&outcome));
    outcome
}

pub struct ProbedPool<'p> {
    pool: &'p sqlx::PgPool,
}

impl<'p> ProbedPool<'p> {
    pub fn wrap(pool: Option<&'p sqlx::PgPool>) -> Option<Self> {
        pool.map(|pool| Self { pool })
    }

    pub(crate) async fn probe<T, Fut>(
        &self,
        build: impl FnOnce(&'p sqlx::PgPool) -> Fut,
        succeeded: impl FnOnce(&T) -> bool,
    ) -> T
    where
        Fut: std::future::Future<Output = T>,
    {
        observe_db(build(self.pool), succeeded).await
    }
}

pub fn record_runtime_tick() {
    RUNTIME_TICKS.fetch_add(1, Ordering::Relaxed);
    LAST_RUNTIME_TICK_AT.store(mono_ms().saturating_add(1), Ordering::Relaxed);
}

pub fn spawn_runtime_liveness_beacon() -> BeaconArmed {
    spawn_runtime_liveness_beacon_with_period(RUNTIME_TICK_PERIOD)
}

pub fn spawn_runtime_liveness_beacon_with_period(period: std::time::Duration) -> BeaconArmed {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return BeaconArmed { workers: None };
    };
    let workers = handle.metrics().num_workers() as u64;
    RUNTIME_WORKERS.store(workers, Ordering::Relaxed);
    handle.spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            record_runtime_tick();
        }
    });
    BeaconArmed {
        workers: Some(workers),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "the watchdog thread takes this by value; dropping it means the beacon was armed for nothing"]
pub struct BeaconArmed {
    workers: Option<u64>,
}

impl BeaconArmed {
    #[cfg(any(test, feature = "test-support"))]
    pub fn workers(self) -> Option<u64> {
        self.workers
    }

    pub fn boot_report(self) -> Result<String, String> {
        match self.workers {
            Some(workers) => Ok(format!(
                "hang_forensics: runtime-liveness beacon armed on {workers} worker thread(s)"
            )),
            None => Err(
                "hang_forensics: runtime-liveness beacon NOT armed — no tokio runtime \
                 on the calling thread. Every watchdog failure will report \
                 verdict=undetermined_no_beacon and the next hang investigation is back to \
                 reading a `sample` dump that cannot answer the question."
                    .to_string(),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breadcrumbs {
    pub db_in_flight: u64,
    pub db_probes_started: u64,
    pub db_probes_failed: u64,
    pub last_db_ok_age_ms: Option<u64>,
    pub last_db_err_age_ms: Option<u64>,
    pub runtime_ticks: u64,
    pub runtime_tick_age_ms: Option<u64>,
    pub runtime_workers: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeLiveness {
    Scheduling { age_ms: u64 },
    Stalled { age_ms: u64 },
    Unknown,
}

impl RuntimeLiveness {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Scheduling { .. } => "scheduling",
            Self::Stalled { .. } => "stalled",
            Self::Unknown => "unknown",
        }
    }
}

pub fn age_since(stored: u64, now: u64) -> Option<u64> {
    let at = stored.checked_sub(1)?;
    Some(now.saturating_sub(at))
}

pub fn snapshot() -> Breadcrumbs {
    let now = mono_ms();
    Breadcrumbs {
        db_in_flight: DB_PROBES_IN_FLIGHT.load(Ordering::Relaxed),
        db_probes_started: DB_PROBES_STARTED.load(Ordering::Relaxed),
        db_probes_failed: DB_PROBES_FAILED.load(Ordering::Relaxed),
        last_db_ok_age_ms: age_since(LAST_DB_OK_AT.load(Ordering::Relaxed), now),
        last_db_err_age_ms: age_since(LAST_DB_ERR_AT.load(Ordering::Relaxed), now),
        runtime_ticks: RUNTIME_TICKS.load(Ordering::Relaxed),
        runtime_tick_age_ms: age_since(LAST_RUNTIME_TICK_AT.load(Ordering::Relaxed), now),
        runtime_workers: RUNTIME_WORKERS.load(Ordering::Relaxed),
    }
}

impl Breadcrumbs {
    pub fn runtime_liveness(&self) -> RuntimeLiveness {
        self.runtime_liveness_with_threshold(RUNTIME_TICK_STALE_MS)
    }

    pub fn runtime_liveness_with_threshold(&self, stale_limit_ms: u64) -> RuntimeLiveness {
        match self.runtime_tick_age_ms {
            None => RuntimeLiveness::Unknown,
            Some(age_ms) if age_ms <= stale_limit_ms => RuntimeLiveness::Scheduling { age_ms },
            Some(age_ms) => RuntimeLiveness::Stalled { age_ms },
        }
    }

    pub fn render(&self) -> String {
        fn age(value: Option<u64>) -> String {
            value.map_or_else(|| "never".to_string(), |ms| ms.to_string())
        }
        format!(
            "db_in_flight={} db_probes_started={} db_probes_failed={} last_db_ok_age_ms={} last_db_err_age_ms={} runtime={} runtime_workers={} runtime_ticks={} runtime_tick_age_ms={}",
            self.db_in_flight,
            self.db_probes_started,
            self.db_probes_failed,
            age(self.last_db_ok_age_ms),
            age(self.last_db_err_age_ms),
            self.runtime_liveness().label(),
            self.runtime_workers,
            self.runtime_ticks,
            age(self.runtime_tick_age_ms),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthVerdict {
    Responsive,
    RuntimeStalled,
    ListenerGone,
    HandlerBlockedOnDb,
    HandlerSlowDbIdle,
    ConnectionResetBeforeRequest,
    UndeterminedNoBeacon,
}

impl HealthVerdict {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Responsive => "responsive",
            Self::RuntimeStalled => "runtime_stalled",
            Self::ListenerGone => "listener_gone",
            Self::HandlerBlockedOnDb => "handler_blocked_on_db",
            Self::HandlerSlowDbIdle => "handler_slow_db_idle",
            Self::ConnectionResetBeforeRequest => "connection_reset_before_request",
            Self::UndeterminedNoBeacon => "undetermined_no_beacon",
        }
    }
}

pub fn classify_health(
    outcome: &HealthProbeOutcome,
    liveness: RuntimeLiveness,
    crumbs: &Breadcrumbs,
) -> HealthVerdict {
    use HealthProbeOutcome as Stage;
    use HealthVerdict as Verdict;
    match outcome {
        Stage::Responded { .. } => Verdict::Responsive,
        Stage::RequestFailed { .. } => Verdict::ConnectionResetBeforeRequest,
        Stage::ConnectFailed { .. } => match liveness {
            RuntimeLiveness::Unknown => Verdict::UndeterminedNoBeacon,
            RuntimeLiveness::Stalled { .. } => Verdict::RuntimeStalled,
            RuntimeLiveness::Scheduling { .. } => Verdict::ListenerGone,
        },
        Stage::NoResponse { .. } => match liveness {
            RuntimeLiveness::Unknown => Verdict::UndeterminedNoBeacon,
            RuntimeLiveness::Stalled { .. } => Verdict::RuntimeStalled,
            RuntimeLiveness::Scheduling { .. } if crumbs.db_in_flight > 0 => {
                Verdict::HandlerBlockedOnDb
            }
            RuntimeLiveness::Scheduling { .. } => Verdict::HandlerSlowDbIdle,
        },
    }
}

pub fn verdict(outcome: &HealthProbeOutcome, crumbs: &Breadcrumbs) -> &'static str {
    classify_health(outcome, crumbs.runtime_liveness(), crumbs).label()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthProbeOutcome {
    Responded { elapsed_ms: u64 },
    ConnectFailed { elapsed_ms: u64, error: String },
    RequestFailed { elapsed_ms: u64, error: String },
    NoResponse { elapsed_ms: u64, error: String },
}

impl HealthProbeOutcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Responded { .. })
    }

    pub fn stage(&self) -> &'static str {
        match self {
            Self::Responded { .. } => "responded",
            Self::ConnectFailed { .. } => "connect_failed",
            Self::RequestFailed { .. } => "request_failed",
            Self::NoResponse { .. } => "no_response",
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        match self {
            Self::Responded { elapsed_ms }
            | Self::ConnectFailed { elapsed_ms, .. }
            | Self::RequestFailed { elapsed_ms, .. }
            | Self::NoResponse { elapsed_ms, .. } => *elapsed_ms,
        }
    }

    pub fn error(&self) -> &str {
        match self {
            Self::Responded { .. } => "-",
            Self::ConnectFailed { error, .. }
            | Self::RequestFailed { error, .. }
            | Self::NoResponse { error, .. } => error.as_str(),
        }
    }

    pub fn render(&self) -> String {
        format!(
            "stage={} elapsed_ms={} err={}",
            self.stage(),
            self.elapsed_ms(),
            self.error()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeObservation {
    pub outcome: HealthProbeOutcome,
    pub observed_at: Instant,
}

pub fn probe_health_once(addr: &str, host: &str, deadline: Instant) -> ProbeObservation {
    use std::io::{ErrorKind, Read, Write};

    let started = Instant::now();
    let elapsed_ms = |at: Instant| at.saturating_duration_since(started).as_millis() as u64;
    let failed = |stage: fn(u64, String) -> HealthProbeOutcome, error: String| {
        let observed_at = Instant::now();
        ProbeObservation {
            outcome: stage(elapsed_ms(observed_at), error),
            observed_at,
        }
    };
    let connect_failed =
        |elapsed_ms, error| HealthProbeOutcome::ConnectFailed { elapsed_ms, error };
    let request_failed =
        |elapsed_ms, error| HealthProbeOutcome::RequestFailed { elapsed_ms, error };
    let no_response = |elapsed_ms, error| HealthProbeOutcome::NoResponse { elapsed_ms, error };
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero())
    };
    let expired = || "probe deadline reached".to_string();

    if remaining().is_none() {
        return failed(connect_failed, expired());
    }
    let socket_addr = match addr.parse() {
        Ok(parsed) => parsed,
        Err(e) => return failed(connect_failed, format!("bad addr {addr}: {e}")),
    };
    let mut stream = loop {
        let Some(timeout) = remaining() else {
            return failed(connect_failed, expired());
        };
        match std::net::TcpStream::connect_timeout(&socket_addr, timeout) {
            Ok(stream) => break stream,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return failed(connect_failed, e.to_string()),
        }
    };
    let request = format!("GET /api/health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    let mut pending = request.as_bytes();
    while !pending.is_empty() {
        let Some(timeout) = remaining() else {
            return failed(request_failed, expired());
        };
        if let Err(e) = stream.set_write_timeout(Some(timeout)) {
            return failed(request_failed, e.to_string());
        }
        if remaining().is_none() {
            return failed(request_failed, expired());
        }
        match stream.write(pending) {
            Ok(0) => return failed(request_failed, "peer closed during request".to_string()),
            Ok(written) => pending = &pending[written..],
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return failed(request_failed, e.to_string()),
        }
    }

    let mut buf = [0u8; 512];
    loop {
        let Some(timeout) = remaining() else {
            return failed(no_response, expired());
        };
        if let Err(e) = stream.set_read_timeout(Some(timeout)) {
            return failed(no_response, e.to_string());
        }
        if remaining().is_none() {
            return failed(no_response, expired());
        }
        let read = stream.read(&mut buf);
        let observed_at = Instant::now();
        let outcome = match read {
            Ok(n) if n > 0 => HealthProbeOutcome::Responded {
                elapsed_ms: elapsed_ms(observed_at),
            },
            Ok(_) => HealthProbeOutcome::NoResponse {
                elapsed_ms: elapsed_ms(observed_at),
                error: "peer closed without responding".to_string(),
            },
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => HealthProbeOutcome::NoResponse {
                elapsed_ms: elapsed_ms(observed_at),
                error: e.to_string(),
            },
        };
        return ProbeObservation {
            outcome,
            observed_at,
        };
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn counter_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static COUNTER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    COUNTER_TESTS.lock().unwrap_or_else(|e| e.into_inner())
}
