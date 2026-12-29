use super::super::startup_doctor::StartupDoctorEffects;
use super::super::*;
pub struct ReconcileBarrier {
    remaining: std::sync::atomic::AtomicUsize,
    started: std::sync::atomic::AtomicBool,
    health_registry: Arc<status::HealthRegistry>,
    api_port: u16,
    effects: Arc<dyn StartupDoctorEffects>,
}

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

impl ReconcileBarrier {
    #[cfg(any(test, feature = "test-support"))]
    pub fn inactive(registry: Arc<status::HealthRegistry>) -> Arc<Self> {
        struct UnexpectedDoctor;

        #[async_trait::async_trait]
        impl StartupDoctorEffects for UnexpectedDoctor {
            async fn record_skip(&self) {
                unreachable!()
            }
            async fn run_now(&self) {
                unreachable!()
            }
            async fn upgrade_skip(&self) {
                unreachable!()
            }
        }

        Self::new(0, registry, 0, Arc::new(UnexpectedDoctor))
    }

    pub fn new(
        count: usize,
        health_registry: Arc<status::HealthRegistry>,
        api_port: u16,
        effects: Arc<dyn StartupDoctorEffects>,
    ) -> Arc<Self> {
        Arc::new(Self {
            remaining: std::sync::atomic::AtomicUsize::new(count),
            started: std::sync::atomic::AtomicBool::new(false),
            health_registry,
            api_port,
            effects,
        })
    }

    pub fn registry(&self) -> &Arc<status::HealthRegistry> {
        &self.health_registry
    }

    pub fn api_port(&self) -> u16 {
        self.api_port
    }

    pub async fn arrive(&self, provider: Option<&ProviderKind>) {
        let _rearm = arrive_with(self, provider).await;
    }

    pub async fn prepare_native_boot(
        &self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
    ) -> bool {
        self.native_boot(
            shared,
            super::native_input::prepare_native_boot(shared, provider),
        )
        .await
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
        status::note_startup_doctor_saw_empty_registry();
        barrier.effects.record_skip().await;
        return Some(spawn_startup_doctor_rearm(
            health_registry.clone(),
            barrier.effects.clone(),
            baseline_generation,
        ));
    }

    barrier.effects.run_now().await;
    None
}

const STARTUP_DOCTOR_REARM_WINDOW: Duration = status::RECONCILE_STALL_AFTER;
const STARTUP_DOCTOR_REARM_POLL_INTERVAL: Duration = Duration::from_secs(2);

fn spawn_startup_doctor_rearm(
    health_registry: Arc<status::HealthRegistry>,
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

#[cfg(test)]
#[path = "startup_doctor/startup_doctor_rearm_tests"]
mod startup_doctor_rearm_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PausedSkipEffects {
        entered_skip: Arc<tokio::sync::Notify>,
        release_skip: Arc<tokio::sync::Notify>,
        ran_now: Arc<AtomicUsize>,
        upgraded: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl super::StartupDoctorEffects for PausedSkipEffects {
        async fn record_skip(&self) {
            self.entered_skip.notify_one();
            self.release_skip.notified().await;
        }

        async fn run_now(&self) {
            self.ran_now.fetch_add(1, Ordering::AcqRel);
        }

        async fn upgrade_skip(&self) {
            self.upgraded.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_registration_during_the_skip_write_still_rearms_the_doctor() {
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let entered_skip = Arc::new(tokio::sync::Notify::new());
        let release_skip = Arc::new(tokio::sync::Notify::new());
        let ran_now = Arc::new(AtomicUsize::new(0));
        let upgraded = Arc::new(AtomicUsize::new(0));

        let effects = Arc::new(PausedSkipEffects {
            entered_skip: entered_skip.clone(),
            release_skip: release_skip.clone(),
            ran_now: ran_now.clone(),
            upgraded: upgraded.clone(),
        });
        let state = super::ReconcileBarrier::new(1, registry.clone(), 0, effects);
        let barrier = tokio::spawn(async move {
            super::arrive_with(&state, Some(&super::ProviderKind::Claude)).await
        });

        entered_skip.notified().await;
        registry
            .register_standby(
                "codex".to_string(),
                crate::services::chat::make_shared_data_for_tests(),
            )
            .await;
        assert!(registry.registration_generation() > 0);
        release_skip.notify_one();

        let rearm = barrier
            .await
            .expect("barrier task")
            .expect("the skip branch arms a rearm watcher");
        rearm.await.expect("rearm task");

        assert_eq!(
            upgraded.load(Ordering::Acquire),
            1,
            "a registration accepted while the skip was being written must replace the skip"
        );
        assert_eq!(
            ran_now.load(Ordering::Acquire),
            0,
            "the count was observed as empty, so the immediate diagnostic must not have run"
        );
    }
}
