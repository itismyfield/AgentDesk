//! KE services 시험(first_input·decision_gate·routines·session_resume 등) 가운데 ROOT·DL 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.


#[cfg(unix)]
#[path = "services/claude/herdr_turn/first_input/tests.rs"]
mod claude_herdr_first_input;

#[cfg(unix)]
#[path = "services/codex/herdr_turn/first_input/pg_tests.rs"]
mod codex_herdr_first_input_pg;


#[path = "services/observability/events/capture_stress_tests.rs"]
mod capture_stress_tests;

#[cfg(unix)]
#[path = "high_risk_recovery.rs"]
pub(crate) mod high_risk_recovery;
