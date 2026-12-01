//! KE engine 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "engine/ops/read_bridge/contract_tests.rs"]
#[cfg(test)]
mod contract_tests;
#[path = "engine/ops/read_bridge/epoch_tests.rs"]
#[cfg(test)]
mod epoch_tests;
#[path = "engine/ops/exec_ops/exec_allowlist_tests.rs"]
#[cfg(test)]
mod exec_allowlist_tests;
#[path = "ke_engine_test_support.rs"]
#[cfg(not(feature = "test-support"))]
mod test_support;
#[path = "ke_engine_test_support.rs"]
#[cfg(feature = "test-support")]
pub mod test_support;
pub(crate) use test_support::policy_engine;
