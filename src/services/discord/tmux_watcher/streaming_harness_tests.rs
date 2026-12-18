//! Runs the real `tmux_output_watcher_with_restore` loop over a fake `tmux`, an
//! appended transcript and a recording Discord, one child process per test.

use super::super::fixture_test_support::streaming_harness_tests::{
    Harness, isolated_in_module, said, stop, user,
};
use std::time::Duration;

#[path = "n1a_turn_mode_tests.rs"]
mod n1a_turn_mode_tests;

/// Reruns a test from `submodule` in an isolated child with extra environment variables.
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
