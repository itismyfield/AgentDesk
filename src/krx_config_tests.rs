//! KRX (config/runtime_layout/settings) tests that call root-crate items, declared here.
//! `#[path]` files keep their original cfg chain; the other children hold moved inline tests.

#[path = "krx_config_tests/retired_providers_tests.rs"]
mod retired_providers_tests;
#[path = "krx_config_tests/runtime_validation_tests.rs"]
mod runtime_validation_tests;
#[path = "krx_config_tests/settings_cli_tests.rs"]
mod settings_cli_tests;
#[cfg(unix)]
#[path = "krx_config_tests/skill_sync_shipped_tree_tests.rs"]
mod skill_sync_shipped_tree_tests;
