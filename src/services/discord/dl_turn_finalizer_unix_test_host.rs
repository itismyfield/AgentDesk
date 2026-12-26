#[path = "queue_io/cancel_backstop_tests.rs"]
mod cancel_backstop_tests;

#[path = "queue_io/owned_backstop_tests.rs"]
mod owned_backstop_tests;

#[cfg(unix)]
#[path = "queue_io/input_owner/ingress_tests.rs"]
pub(super) mod ingress_tests;

#[path = "turn_finalizer/native_input_tests.rs"]
pub(super) mod native_input_tests;

#[cfg(unix)]
#[path = "queue_io/input_owner/restart_gate_tests.rs"]
mod restart_gate_tests;
