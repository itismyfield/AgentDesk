#[cfg(unix)]
#[path = "services/claude/herdr_turn/first_input/tests.rs"]
mod claude_herdr_first_input;

#[cfg(unix)]
#[path = "services/codex/herdr_turn/first_input/pg_tests.rs"]
mod codex_herdr_first_input_pg;

#[path = "services/observability/events/capture_stress_tests.rs"]
mod capture_stress_tests;
