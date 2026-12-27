#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "hosted_termination_rig_test_support.rs"]
pub mod hosted_termination_rig;
