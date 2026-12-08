use chrono::{DateTime, Utc};

#[cfg(test)]
tokio::task_local! {
    pub(crate) static CHECK_NOW: DateTime<Utc>;
}

pub(super) fn clock_override() -> Option<DateTime<Utc>> {
    #[cfg(test)]
    if let Ok(now) = CHECK_NOW.try_with(|now| *now) {
        return Some(now);
    }
    None
}
