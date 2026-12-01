//! DL 나머지 영역 시험 중 `all(test, unix)` 사슬인 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "session_idle_cleanup_tests.rs"]
mod session_idle_cleanup_tests;

#[path = "host_defer_gate_tests.rs"]
mod host_defer_readiness_tests;

#[path = "session_locator_pg_tests.rs"]
mod session_locator_pg_tests;

#[path = "session_runtime/restore_cwd_locator_tests.rs"]
mod restore_cwd_locator_tests;

#[path = "live_bridge/guard_tests.rs"]
mod live_bridge_guard_tests;

#[path = "../claude_tui/hook_server/codex_ingress_tests.rs"]
mod claude_tui_hook_server_codex_ingress_tests;
