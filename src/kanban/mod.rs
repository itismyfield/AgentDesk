//! Kanban facade.
//!
//! Keep `crate::kanban::*` stable while the implementation is split into
//! smaller owner modules.

mod audit;
mod github_sync;
mod github_sync_target;
mod hooks;
mod review_tuning;
mod state_machine;
mod terminal_cleanup;
mod transition_cleanup;
mod transition_core;

pub use hooks::*;
pub use review_tuning::*;
pub use state_machine::*;
pub use transition_cleanup::*;
pub use transition_core::*;
