//! Consecutive server-replacement recovery failures of one execution: a stuck row warns twice at
//! most, and a new execution warns afresh.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

/// The failure that warns once more before later repeats drop to debug.
const STILL_FAILING: u32 = 10;

/// Per channel, the failing execution's nonce once a failure read it, and its failure count.
static STREAKS: LazyLock<Mutex<HashMap<u64, (Option<String>, u32)>>> =
    LazyLock::new(Default::default);

/// Logs one recovery outcome. A failure before the nonce was read continues the current streak.
pub(super) fn note(
    provider: &str,
    channel: u64,
    nonce: Option<String>,
    outcome: &Result<(), String>,
) {
    let mut streaks = STREAKS.lock().unwrap_or_else(PoisonError::into_inner);
    let Err(error) = outcome else {
        let attempts = streaks.remove(&channel).map_or(0, |(_, failed)| failed);
        drop(streaks);
        tracing::info!(
            provider,
            channel_id = channel,
            attempts,
            "herdr_server_replaced recovered"
        );
        return;
    };
    let streak = streaks.entry(channel).or_insert((None, 0));
    match (&nonce, &streak.0) {
        (Some(seen), Some(held)) if seen != held => *streak = (nonce, 0),
        (Some(_), None) => streak.0 = nonce,
        _ => {}
    }
    streak.1 = streak.1.saturating_add(1);
    let (attempts, nonce) = (streak.1, streak.0.clone().unwrap_or_default());
    drop(streaks);
    match attempts {
        1 => tracing::info!(provider, channel_id = channel, nonce, attempts, %error,
            "herdr_server_replaced recovery failed"),
        2 => tracing::warn!(provider, channel_id = channel, nonce, attempts, %error,
            "herdr_server_replaced recovery failing"),
        STILL_FAILING => tracing::warn!(provider, channel_id = channel, nonce, attempts, %error,
            "herdr_server_replaced recovery still failing; repeats at debug"),
        _ => tracing::debug!(provider, channel_id = channel, nonce, attempts, %error,
            "herdr_server_replaced recovery failed"),
    }
}
