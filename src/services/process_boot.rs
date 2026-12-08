use std::sync::OnceLock;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod memory;

#[derive(Clone, Debug)]
pub struct Boot {
    pub id: String,
    pub started_at_ms: i64,
    pub(crate) monotonic: std::time::Instant,
}

pub fn initialize() -> &'static Boot {
    static BOOT: OnceLock<Boot> = OnceLock::new();
    BOOT.get_or_init(|| Boot {
        monotonic: std::time::Instant::now(),
        id: uuid::Uuid::new_v4().to_string(),
        started_at_ms: chrono::Utc::now().timestamp_millis(),
    })
}

/// Schedule one memory sample per server process, ten minutes after boot.
pub fn schedule_memory_sample() {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        static SCHEDULED: std::sync::Once = std::sync::Once::new();
        SCHEDULED.call_once(|| {
            let boot = initialize();
            let started = tokio::time::Instant::from_std(boot.monotonic);
            let deadline = started + std::time::Duration::from_secs(600);
            tokio::spawn(async move {
                tokio::time::sleep_until(deadline).await;
                let uptime_secs = started.elapsed().as_secs();
                tokio::task::spawn_blocking(move || memory::log_sample(boot, uptime_secs));
            });
        });
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Boot {
    pub fn for_test(id: String, started_at_ms: i64, monotonic: std::time::Instant) -> Self {
        Self {
            id,
            started_at_ms,
            monotonic,
        }
    }
}
