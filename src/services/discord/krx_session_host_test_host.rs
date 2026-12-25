#[cfg(test)]
#[path = "../session_host/herdr_gate_tests.rs"]
mod herdr_gate;
#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "herdr_termination_rig_test_support.rs"]
pub mod herdr_termination_rig;
#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "fixtures/herdr_termination_rig_socket.rs"]
pub mod herdr_termination_rig_socket;
#[cfg(unix)]
#[cfg(all(test, unix))]
#[path = "../session_host/herdr/launch_host_t19_real_tests.rs"]
mod launch_host_t19_real;
#[cfg(unix)]
#[cfg(test)]
#[path = "../session_host/herdr/unplaced_rig_tests.rs"]
mod unplaced_rig;
