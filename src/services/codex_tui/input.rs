pub use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
pub use crate::services::tui_input::prompt_plan::{TuiInputAction, plan_prompt_submit};

mod composer_lock;
pub mod submission;
pub(crate) use composer_lock::with_composer_mutation_lock;
#[allow(unused_imports)]
pub use composer_lock::{try_with_composer_mutation_lock, wait_with_composer_mutation_lock};
pub use submission::owned_prompt_plan;

pub const PROMPT_READY_CANCELLED_ERROR: &str =
    crate::services::claude_tui::host_input::LegacyInput::Codex.cancelled();
