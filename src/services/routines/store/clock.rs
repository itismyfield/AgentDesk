use chrono::{DateTime, Utc};

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    pub static CHECK_NOW: DateTime<Utc>;
}

pub(in crate::services::routines) fn clock_override() -> Option<DateTime<Utc>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(now) = CHECK_NOW.try_with(|now| *now) {
        return Some(now);
    }
    None
}

pub(in crate::services::routines) fn now() -> DateTime<Utc> {
    clock_override().unwrap_or_else(Utc::now)
}
