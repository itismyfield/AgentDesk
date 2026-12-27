use super::super::*;
use super::{ReconcileBarrier, StartupDoctorEffects};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum StartupDoctorBarrier {
    Waiting(usize),
    Released,
    AlreadyReleased,
}

pub(super) fn startup_doctor_barrier_arrive(
    remaining: &std::sync::atomic::AtomicUsize,
    started: &std::sync::atomic::AtomicBool,
) -> StartupDoctorBarrier {
    match remaining.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)) {
        Ok(1) if !started.swap(true, Ordering::AcqRel) => StartupDoctorBarrier::Released,
        Ok(n) if n > 1 => StartupDoctorBarrier::Waiting(n - 1),
        _ => StartupDoctorBarrier::AlreadyReleased,
    }
}

pub(super) const STARTUP_DOCTOR_HTTP_BIND_TIMEOUT: Duration = Duration::from_secs(30);
const STARTUP_DOCTOR_HTTP_BIND_POLL_INTERVAL: Duration = Duration::from_millis(200);
const STARTUP_DOCTOR_HTTP_BIND_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) async fn wait_for_local_http_bind(api_port: u16) {
    let start = tokio::time::Instant::now();
    let addr = format!("127.0.0.1:{api_port}");
    loop {
        if let Ok(Ok(_stream)) = tokio::time::timeout(
            STARTUP_DOCTOR_HTTP_BIND_PROBE_TIMEOUT,
            tokio::net::TcpStream::connect(&addr),
        )
        .await
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            let elapsed_ms = start.elapsed().as_millis();
            tracing::info!("  [{ts}] ✓ startup_doctor http bind ready ({addr}, {elapsed_ms}ms)");
            return;
        }
        if start.elapsed() >= STARTUP_DOCTOR_HTTP_BIND_TIMEOUT {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ startup_doctor http bind not observed within {:?} ({addr}) — running anyway",
                STARTUP_DOCTOR_HTTP_BIND_TIMEOUT
            );
            return;
        }
        tokio::time::sleep(STARTUP_DOCTOR_HTTP_BIND_POLL_INTERVAL).await;
    }
}

struct ProcessStartupDoctorEffects {
    api_port: u16,
}

#[async_trait::async_trait]
impl StartupDoctorEffects for ProcessStartupDoctorEffects {
    async fn record_skip(&self) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        let startup_doctor = tokio::task::spawn_blocking(|| {
            crate::cli::doctor::startup::record_startup_diagnostic_skipped(
                crate::cli::doctor::startup::NO_PROVIDER_RUNTIMES_SKIP_REASON,
            )
        })
        .await;
        report_diagnostic(
            startup_doctor,
            &ts,
            "⏭ startup_doctor skipped — no provider runtimes registered; wrote",
            "⏭ startup_doctor skipped — no provider runtimes registered; already recorded for this boot",
            "startup_doctor skipped but artifact write failed",
            "startup_doctor skipped but artifact task failed",
        );
    }

    async fn run_now(&self) {
        wait_for_local_http_bind(self.api_port).await;

        let startup_doctor =
            tokio::task::spawn_blocking(crate::cli::doctor::startup::run_startup_diagnostic_once)
                .await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        report_diagnostic(
            startup_doctor,
            &ts,
            "✓ startup_doctor wrote",
            "✓ startup_doctor already recorded for this boot",
            "startup_doctor_failed",
            "startup_doctor_failed",
        );
    }

    async fn upgrade_skip(&self) {
        wait_for_local_http_bind(self.api_port).await;

        let startup_doctor = tokio::task::spawn_blocking(
            crate::cli::doctor::startup::rerun_startup_diagnostic_after_late_registration,
        )
        .await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        report_diagnostic(
            startup_doctor,
            &ts,
            "✓ startup_doctor replaced the no-provider skip with",
            "✓ startup_doctor left this boot's artifact alone — it is no longer the no-provider skip",
            "startup_doctor_failed",
            "startup_doctor_failed",
        );
    }
}

impl ReconcileBarrier {
    pub(crate) fn new(
        count: usize,
        health_registry: Arc<health::HealthRegistry>,
        api_port: u16,
    ) -> Arc<Self> {
        Arc::new(Self {
            remaining: std::sync::atomic::AtomicUsize::new(count),
            started: std::sync::atomic::AtomicBool::new(false),
            health_registry,
            api_port,
            effects: Arc::new(ProcessStartupDoctorEffects { api_port }),
        })
    }

    #[cfg(test)]
    pub(super) fn with_effects(
        count: usize,
        health_registry: Arc<health::HealthRegistry>,
        effects: Arc<dyn StartupDoctorEffects>,
    ) -> Arc<Self> {
        Arc::new(Self {
            remaining: std::sync::atomic::AtomicUsize::new(count),
            started: std::sync::atomic::AtomicBool::new(false),
            health_registry,
            api_port: 0,
            effects,
        })
    }

    pub(super) async fn arrive(&self, provider: Option<&ProviderKind>) {
        let _rearm = arrive_with(self, provider, self.effects.clone()).await;
    }

    pub(super) async fn native_boot(
        &self,
        shared: &SharedData,
        prepare: impl std::future::Future<Output = bool>,
    ) -> bool {
        let ready = prepare.await;
        #[cfg(unix)]
        if *super::boot_sigterm::watch().borrow() {
            return ready;
        }
        if !ready && !shared.restart.shutting_down.load(Ordering::Acquire) {
            self.arrive(None).await;
        }
        ready
    }
}

async fn arrive_with(
    barrier: &ReconcileBarrier,
    arriving_provider: Option<&ProviderKind>,
    effects: Arc<dyn StartupDoctorEffects>,
) -> Option<tokio::task::JoinHandle<()>> {
    let health_registry = &barrier.health_registry;
    match startup_doctor_barrier_arrive(&barrier.remaining, &barrier.started) {
        StartupDoctorBarrier::Waiting(waiting) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                provider = arriving_provider
                    .map(ProviderKind::as_str)
                    .unwrap_or("unknown"),
                "  [{ts}] ⏳ startup_doctor waiting for {waiting} provider reconcile(s)"
            );
            return None;
        }
        StartupDoctorBarrier::AlreadyReleased => return None,
        StartupDoctorBarrier::Released => {}
    }

    let baseline_generation = health_registry.registration_generation();

    if health_registry.registered_provider_count().await == 0 {
        health::note_startup_doctor_saw_empty_registry();
        effects.record_skip().await;
        return Some(spawn_startup_doctor_rearm(
            health_registry.clone(),
            effects,
            baseline_generation,
        ));
    }

    effects.run_now().await;
    None
}

const STARTUP_DOCTOR_REARM_WINDOW: Duration = health::RECONCILE_STALL_AFTER;
const STARTUP_DOCTOR_REARM_POLL_INTERVAL: Duration = Duration::from_secs(2);

fn spawn_startup_doctor_rearm(
    health_registry: Arc<health::HealthRegistry>,
    effects: Arc<dyn StartupDoctorEffects>,
    recorded_generation: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let start = tokio::time::Instant::now();
        loop {
            let generation = health_registry.registration_generation();
            if start.elapsed() >= STARTUP_DOCTOR_REARM_WINDOW {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ startup_doctor rearm window closed with no provider runtime registered — the recorded skip stands"
                );
                return;
            }
            if generation > recorded_generation
                && health_registry.registered_provider_count().await > 0
            {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] 🔁 startup_doctor rearmed — a provider runtime registered after the reconcile barrier released"
                );
                effects.upgrade_skip().await;
                return;
            }
            tokio::time::sleep(STARTUP_DOCTOR_REARM_POLL_INTERVAL).await;
        }
    })
}

fn report_diagnostic<E: std::fmt::Display>(
    result: Result<Result<Option<std::path::PathBuf>, E>, tokio::task::JoinError>,
    ts: &impl std::fmt::Display,
    wrote: &str,
    unchanged: &str,
    write_failed: &str,
    task_failed: &str,
) {
    match result {
        Ok(Ok(Some(path))) => tracing::info!("  [{ts}] {wrote} {}", path.display()),
        Ok(Ok(None)) => tracing::info!("  [{ts}] {unchanged}"),
        Ok(Err(error)) => tracing::warn!("  [{ts}] ⚠ {write_failed}: {error}"),
        Err(error) => tracing::warn!("  [{ts}] ⚠ {task_failed}: {error}"),
    }
}
