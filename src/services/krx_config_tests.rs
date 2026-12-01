//! KRX (logging/observability/platform) tests that call KE items, declared here to leave KRX.
//! `#[path]` files keep their original cfg chain; the other children hold moved inline tests.

#[path = "../logging/auto_queue_tests.rs"]
mod auto_queue_tests;
#[path = "krx_config_tests/logging_filter_tests.rs"]
mod logging_filter_tests;
#[cfg(unix)]
#[path = "krx_config_tests/tmux_readiness_tests.rs"]
mod tmux_readiness_tests;
