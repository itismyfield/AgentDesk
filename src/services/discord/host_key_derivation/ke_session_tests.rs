//! KE agent-channel tests that call discord fixtures, declared here so they leave the KE
//! crate. Each `#[path]` file stays in place and keeps the cfg chain of its original declaration.

#[cfg(unix)]
#[path = "../../agent_channels_reload_pg_tests.rs"]
mod agent_channels_reload_pg;
