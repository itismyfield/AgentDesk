//! `ke_services_test_host`의 Unix 전용 짝. `#[path]` 선언만 둔다.

#[path = "services/routines/legacy_body_census_tests.rs"]
mod routine_legacy_body_census_tests;

#[path = "services/session_resume/background_tests.rs"]
mod resume_background_tests;

#[path = "services/turn_orchestrator/queued_head/v2/owner_tests.rs"]
mod queued_head_owner_tests;

#[cfg(unix)]
#[path = "services/turn_orchestrator/queued_head/v2/source_admission/tests/pg_tests.rs"]
mod queued_head_source_admission_pg_tests;
