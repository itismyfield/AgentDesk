//! KRX (claude) tests that call root-crate items, kept here so they leave the KRX crate.

#[cfg(unix)]
#[path = "krx_claude_tests/tui_session_launch_tests.rs"]
mod tui_session_launch_tests;
