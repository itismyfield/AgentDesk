//! TUI O integration tests that use root-crate services.

#[cfg(unix)]
#[path = "services/tui_o/writer/transition_apply_tests.rs"]
mod apply_tests;
#[cfg(unix)]
#[path = "services/tui_o/writer/deferred_pg_tests.rs"]
mod deferred_pg;
#[cfg(unix)]
#[path = "services/tui_o/writer/transition_route_tests.rs"]
mod route_tests;
