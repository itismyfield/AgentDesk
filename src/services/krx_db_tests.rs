//! KRX db test files that call KE items, declared here so they leave the KRX crate.
//! Each file stays in place; every `mod` keeps the `cfg(test)` chain of its original declaration.

#[path = "../db/calendar_sync/postgres_tests.rs"]
mod calendar_sync_postgres;
#[path = "../db/server_campaigns/decision_gate_tests.rs"]
mod server_campaigns_decision_gate;
#[path = "../db/server_campaigns/evidence_store_tests.rs"]
mod server_campaigns_evidence_store;
#[path = "../db/server_campaigns/recovery_tests.rs"]
mod server_campaigns_recovery;
#[path = "../db/server_campaigns/storage_test_support.rs"]
pub(crate) mod server_campaigns_storage;
