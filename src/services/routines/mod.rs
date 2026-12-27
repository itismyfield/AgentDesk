pub mod action;
#[cfg(any(test, feature = "test-support"))]
pub mod agent_executor;
pub mod builtin_check;
mod channel_input;
mod check_window;
pub mod discord_log;
pub mod discord_port;
pub mod execution_mode;
pub mod loader;
pub mod provider_choice;
mod requests;
pub mod run_diagnostics;
pub mod runtime;
pub mod runtime_config;
pub mod script_refs;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod text;

pub use action::{RoutineAction, validate_routine_action};
#[cfg(any(test, feature = "test-support"))]
pub use check_window::CHECK_NOW;
pub use discord_log::{RoutineDiscordLogger, RoutineLifecycleEvent};
pub use loader::{
    RoutineScriptLoader, discover_routine_script_refs, unregistered_routine_script_refs,
};
#[cfg(any(test, feature = "test-support"))]
pub use requests::definition_failure;
pub use requests::{
    AttachRequestError, AttachRoutineBody, HookRun, PatchRoutineBody, ResumeRoutineBody,
    RoutineListItem, RoutineRequestError, RoutineRunArchive, Routines,
};
pub use runtime::{after_startup_grace, execute_claimed_script_run, execute_due_runs};
pub use runtime_config::validate_routine_runtime_config;
pub use script_refs::registered_routine_script_refs;
pub use store::{
    HookClaim, NewRoutine, RoutinePatch, RoutineStore, hook_token_hash,
    is_resume_routine_requires_next_due_at, validate_routine_schedule,
};

mod trigger;
