#![cfg(test)]
#![recursion_limit = "256"]

pub(crate) use agentdesk::*;
pub(crate) use adk_test_support::test_support;
pub(crate) use agentdesk::{bootstrap, cli, server};
include!("../../../src/config/runtime_root_guard/test_process.rs");

pub(crate) use agentdesk::upper_host_test_support::force_server_parse_outcome_for_test;

pub(crate) mod services;
pub(crate) mod launch;
pub(crate) use ke_services_test_host::high_risk_recovery;

pub(crate) use adk_engine::compat;
pub(crate) use adk_engine::dispatch;
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
pub(crate) use adk_runtime::credential;
pub(crate) use adk_runtime::db;
pub(crate) use adk_runtime::domain;
#[cfg(unix)]
pub(crate) use adk_runtime::intake_consent_authority;
pub(crate) use adk_engine::engine;
pub(crate) use adk_engine::github;
pub(crate) use adk_runtime::error;
pub(crate) use adk_runtime::eventbus;
pub(crate) use adk_engine::api_caller_observability;
pub(crate) use adk_engine::app_state;
pub(crate) use adk_engine::kanban;
pub(crate) use adk_engine::manual_intervention;
pub(crate) use adk_runtime::logging;
#[cfg(test)]
pub(crate) use adk_runtime::phase_gate;
pub(crate) use adk_runtime::pipeline;
pub(crate) use adk_runtime::queue_contract;
pub(crate) use adk_runtime::receipt;
pub(crate) use adk_engine::reconcile;
pub(crate) use adk_runtime::runtime_layout;
pub(crate) use adk_engine::supervisor;
pub(crate) use adk_engine::ui;
pub(crate) use adk_runtime::utils;
#[cfg(test)]
pub(crate) use adk_runtime::auto_queue_log;

#[cfg(test)]
#[path = "../../../src/ke_assembly_test_host.rs"]
mod ke_assembly_test_host;
#[cfg(test)]
#[path = "../../../src/ke_auto_queue_test_host.rs"]
mod ke_auto_queue_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/ke_auto_queue_unix_test_host.rs"]
mod ke_auto_queue_unix_test_host;
#[cfg(test)]
#[path = "../../../src/ke_engine_test_host.rs"]
mod ke_engine_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/ke_engine_unix_test_host.rs"]
mod ke_engine_unix_test_host;
#[cfg(test)]
#[path = "../../../src/ke_routines_tests.rs"]
mod ke_routines_tests;
#[cfg(test)]
#[path = "../../../src/ke_services_test_host.rs"]
mod ke_services_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/ke_services_unix_test_host.rs"]
mod ke_services_unix_test_host;
#[cfg(test)]
#[path = "../../../src/krx_claude_tests.rs"]
mod krx_claude_tests;
#[cfg(test)]
#[path = "../../../src/krx_config_tests.rs"]
mod krx_config_tests;
#[cfg(all(test, unix))]
#[path = "../../../src/krx_config_unix_tests.rs"]
mod krx_config_unix_tests;
#[cfg(test)]
#[path = "../../../src/krx_db_b_tests.rs"]
mod krx_db_b_tests;
#[cfg(test)]
#[path = "../../../src/krx_db_tests.rs"]
mod krx_db_tests;
#[cfg(test)]
#[path = "../../../src/krx_services_tests.rs"]
mod krx_services_tests;
#[cfg(test)]
#[path = "../../../src/krx_session_host_tests.rs"]
mod krx_session_host_tests;
#[cfg(test)]
#[path = "../../../src/krx_tui_o_tests.rs"]
mod krx_tui_o_tests;
#[cfg(all(test, unix))]
#[path = "../../../src/krx_tui_o_unix_tests.rs"]
mod krx_tui_o_unix_tests;
