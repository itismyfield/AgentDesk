//! `ke_services_test_host`의 Unix 전용 짝. `#[path]` 선언만 둔다.

#[path = "services/routines/legacy_body_census_tests.rs"]
mod routine_legacy_body_census_tests;

#[path = "services/session_resume/background_tests.rs"]
mod resume_background_tests;
