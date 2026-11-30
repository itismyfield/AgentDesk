//! KRX (tui_o) tests that call discord-layer items, declared here so they leave the KRX crate.
//! Mounted ungated, so each `mod` keeps its original declaration's exact cfg; files stay put.

#[cfg(all(test, unix))]
#[path = "../tui_o/writer/input_notices/admission_tests.rs"]
pub(crate) mod admission;
#[cfg(test)]
#[path = "../tui_o/repost/admission_tests.rs"]
pub(crate) mod admission_tests;
#[cfg(test)]
#[cfg(unix)]
#[path = "../tui_o/writer/canary_policy_tests.rs"]
mod canary_policy;
#[cfg(test)]
#[cfg(unix)]
#[path = "../tui_o/writer/executed_resume_tests.rs"]
mod executed_resume;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "../tui_o/writer/deferred_fixture_test_support.rs"]
pub mod host_deferred_support;
#[cfg(test)]
#[cfg(unix)]
#[path = "../tui_o/writer/host_tests.rs"]
pub(crate) mod host_start;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "../tui_o/writer/host_fixture_test_support.rs"]
pub mod host_start_support;
#[cfg(test)]
#[cfg(unix)]
#[path = "../tui_o/writer/input_notice_transport_tests.rs"]
pub(crate) mod input_notice_transport;
#[cfg(test)]
#[path = "../tui_o/store/ledger/input_notices/tests.rs"]
mod ledger_input_notices;
#[cfg(test)]
#[cfg(unix)]
#[path = "../tui_o/writer/local_retry_tests.rs"]
mod local_retry_tests;
#[cfg(all(test, unix))]
#[path = "../tui_o/writer/actor/notice_work_tests.rs"]
mod notice_work;
#[cfg(test)]
#[path = "outbound/o_writer_repost_io_tests.rs"]
pub(crate) mod repost_io;
#[cfg(any(test, feature = "test-support"))]
#[path = "outbound/test_support/o_writer_repost_io.rs"]
pub mod repost_io_support;
#[cfg(test)]
#[path = "../tui_o/repost/probe_tests.rs"]
pub(crate) mod repost_probe;
#[cfg(any(test, feature = "test-support"))]
#[path = "../tui_o/repost/probe_test_support.rs"]
pub mod repost_probe_support;
#[cfg(test)]
#[cfg(unix)]
#[path = "../tui_o/writer/repost_turn_tests.rs"]
mod repost_turn;
#[cfg(test)]
#[path = "../tui_o/repost/runner_activation_tests.rs"]
mod runner_activation;
#[cfg(test)]
#[path = "../tui_o/repost/runner_tests.rs"]
mod runner_tests;
