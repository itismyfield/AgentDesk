pub mod receipt;
#[cfg(test)]
mod register_tests;
pub mod write;
#[cfg(test)]
mod write_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "replay_disposition_tests.rs"]
pub mod tests;
