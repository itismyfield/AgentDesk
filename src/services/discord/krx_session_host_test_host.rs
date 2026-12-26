#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "herdr_termination_rig_test_support.rs"]
pub mod herdr_termination_rig;
