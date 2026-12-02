use std::sync::atomic::AtomicU64;
use std::time::Duration;

use super::super::host_deferred_support::*;
use super::*;
use crate::services::tui_o::writer::activation::test_hook::Step;
use crate::services::tui_o::writer::adoption::LegacyCursor;
use std::sync::atomic::AtomicBool;

/// Long enough for the host to see a change, wait out its quiet period and retry.
async fn retried() {
    tokio::time::sleep(Duration::from_secs(30)).await;
}

#[path = "stall_tests.rs"]
mod stall;
