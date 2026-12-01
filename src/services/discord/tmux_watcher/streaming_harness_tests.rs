//! Runs the real `tmux_output_watcher_with_restore` loop over a fake `tmux`, an
//! appended transcript and a recording Discord, one child process per test.

use super::super::fixture_test_support::streaming_harness_tests::{
    CLAUDE, Harness, Observed, PostRetry, field, isolated_in_module, said, stop, user,
};
use super::super::*;
use crate::services::discord::outbound::delivery_record as dr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(test)]
#[path = "streaming_baseline_tests.rs"]
mod streaming_baseline_tests;

#[path = "o_delegated_watcher_tests.rs"]
mod o_delegated_watcher_tests;

#[cfg(test)]
#[path = "post_stream_exit_host_tests.rs"]
mod post_stream_exit_host_tests;

#[cfg(test)]
#[path = "herdr_entry_host_tests.rs"]
mod herdr_entry_host_tests;

#[path = "n1a_turn_mode_tests.rs"]
mod n1a_turn_mode_tests;

#[path = "scheduled_watcher_harness_tests.rs"]
mod scheduled_watcher_harness_tests;

#[path = "o_tail_owned_close_tests.rs"]
mod o_tail_owned_close_tests;

/// True inside the isolated child. The parent re-runs `test` there with its own
/// runtime root, fake `tmux` on `PATH` and a zero streaming interval, then checks it passed.
pub fn isolated(test: &str) -> bool {
    isolated_in("streaming_baseline_tests", test, &[])
}

/// `isolated` for a test in the sibling module `submodule`, with extra child env.
pub fn isolated_in(submodule: &str, test: &str, envs: &[(&str, &str)]) -> bool {
    let module = format!("{}::{submodule}", module_path!());
    isolated_in_module(&module, test, envs)
}

impl Harness {
    /// A watcher-less channel over `seed`, with the pane busy.
    pub async fn new(case: u64, seed: &str) -> Self {
        Self::on(case, seed, None).await
    }

    /// [`Harness::new`] on a runtime whose stored rows live in `pool`.
    pub async fn on(case: u64, seed: &str, pool: Option<sqlx::PgPool>) -> Self {
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
        Self::on_shared(case, seed, shared).await
    }
}
