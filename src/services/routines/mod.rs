pub mod action;
#[cfg(any(test, feature = "test-support"))]
pub mod agent_executor;
mod channel_input;
mod check_window;
mod command_runner;
pub mod discord_log;
pub mod discord_port;
pub mod execution_mode;
pub mod loader;
pub mod migrated;
pub mod provider_choice;
pub mod run_diagnostics;
pub mod runtime;
pub mod runtime_config;
pub mod script_refs;
mod search;
pub mod store;

pub use action::{RoutineAction, validate_routine_action};
#[cfg(any(test, feature = "test-support"))]
pub use check_window::CHECK_NOW;
pub use discord_log::{RoutineDiscordLogger, RoutineLifecycleEvent};
pub use loader::{
    RoutineScriptLoader, discover_routine_script_refs, unregistered_routine_script_refs,
};
pub use migrated::{is_migrated_launchd_script_ref, validate_migrated_launchd_activation};
pub use runtime::{DueTickOptions, after_startup_grace, execute_claimed_script_run, run_due_tick};
pub use runtime_config::validate_routine_runtime_config;
pub use script_refs::registered_routine_script_refs;
pub use search::search_routines;
pub use store::{
    DeleteRoutineResult, HookClaim, NewRoutine, RoutinePatch, RoutineStore, hook_token_hash,
    is_resume_routine_requires_next_due_at, validate_routine_schedule,
};

mod trigger;
