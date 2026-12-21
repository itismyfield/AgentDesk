pub mod canary;
pub mod context;
pub mod diagnostics;
pub mod orchestration;
pub mod registry;
pub mod session_guard;
pub mod smoke;
pub mod snapshot;
pub mod upgrade;

pub use canary::{AgentInfo, select_canary_agent};
pub use context::ProviderExecutionContext;
pub use diagnostics::{
    MigrationDiagnostics, ProviderCliActionRequest, ProviderCliStatusResponse, ProviderDiagnostics,
    migration_state_wire_value,
};
pub use registry::{
    LaunchArtifact, ProviderCliChannel, ProviderCliMigrationState, build_retention_set,
    cleanup_dry_run,
};
