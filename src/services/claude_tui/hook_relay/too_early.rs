use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::response_window::{may_publish, respond_by};

const FIRST_DELAY: Duration = Duration::from_millis(25);
const MAX_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub(super) struct Backoff {
    head: Option<PathBuf>,
    refusals: u32,
    next_send: Option<Instant>,
}

impl Backoff {
    pub(super) fn refused(&mut self, head: &Path, now: Instant) {
        if self.head.as_deref() != Some(head) {
            self.refusals = 0;
        }
        self.head = Some(head.to_path_buf());
        self.refusals = self.refusals.saturating_add(1);
        self.next_send = Some(now + delay(self.refusals));
    }

    pub(super) fn holds(&self, head: &Path, now: Instant) -> bool {
        self.head.as_deref() == Some(head) && self.next_send.is_some_and(|at| now < at)
    }
}

#[derive(Debug, Default)]
pub(super) struct CallerWindows {
    windows: HashMap<PathBuf, Option<DateTime<Utc>>>,
}

impl CallerWindows {
    pub(super) fn any_open(&mut self, request_paths: &[PathBuf], now: DateTime<Utc>) -> bool {
        let queued: HashSet<&PathBuf> = request_paths.iter().collect();
        self.windows.retain(|path, _| queued.contains(path));
        request_paths.iter().any(|path| {
            let window = match self.windows.get(path) {
                Some(window) => *window,
                None => match read_window(path) {
                    Some(window) => *self.windows.entry(path.clone()).or_insert(window),
                    None => None,
                },
            };
            may_publish(window, now)
        })
    }
}

fn read_window(path: &Path) -> Option<Option<DateTime<Utc>>> {
    #[derive(Deserialize)]
    struct Response {
        timeout_millis: u64,
    }
    #[derive(Deserialize)]
    struct Window {
        published_at: DateTime<Utc>,
        response: Option<Response>,
    }
    let encoded = std::fs::read(path).ok()?;
    let window = serde_json::from_slice::<Window>(&encoded).ok()?;
    let response = window.response.map(|response| response.timeout_millis);
    Some(response.map(|timeout| respond_by(window.published_at, timeout)))
}

pub(super) fn delay(refusals: u32) -> Duration {
    let factor = 1u32
        .checked_shl(refusals.saturating_sub(1))
        .unwrap_or(u32::MAX);
    let delay = FIRST_DELAY.saturating_mul(factor);
    delay.min(MAX_DELAY)
}
