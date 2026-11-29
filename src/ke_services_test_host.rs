//! KE services 시험(first_input·decision_gate·routines·session_resume 등) 가운데 ROOT·DL 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[cfg(unix)]
#[path = "services/claude/first_input/tests.rs"]
mod claude_first_input;

#[cfg(unix)]
#[path = "services/claude/herdr_turn/first_input/tests.rs"]
mod claude_herdr_first_input;

#[cfg(unix)]
#[path = "services/codex/herdr_turn/first_input/pg_tests.rs"]
mod codex_herdr_first_input_pg;

#[cfg(unix)]
#[path = "services/codex/tui_session_launch/first_input/tests.rs"]
mod codex_tui_session_launch_first_input;

#[path = "services/observability/events/capture_stress_tests.rs"]
mod capture_stress_tests;

#[path = "services/dispatches/discord_delivery/owner_tests.rs"]
mod dispatch_delivery_owner_tests;

#[path = "services/routines/agent_executor/owned_session/tests.rs"]
mod routine_owned_session_tests;

#[path = "services/routines/failure_escalation_pg_tests.rs"]
mod routine_failure_escalation_pg_tests;

#[path = "services/routines/session_control/provider_choice_tests.rs"]
mod routine_provider_choice_tests;

#[path = "high_risk_recovery.rs"]
pub(crate) mod high_risk_recovery;
