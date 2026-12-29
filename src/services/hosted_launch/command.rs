use std::path::{Path, PathBuf};

pub struct HostedLaunchCommand {
    pub cwd: PathBuf,
    pub command: String,
}

impl HostedLaunchCommand {
    pub fn with_exit_status(mut self, context: &Path) -> Self {
        self.command.push_str(
            &crate::services::tui_prompt_dedupe::binding_context::exit_status_suffix(context),
        );
        self
    }
}
