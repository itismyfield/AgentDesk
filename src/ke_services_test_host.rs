//! KE services 시험(first_input·decision_gate·routines·session_resume 등) 가운데 ROOT·DL 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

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
