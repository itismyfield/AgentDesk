pub struct HostedLaunchCommand {
    pub cwd: std::path::PathBuf,
    pub command: String,
}

impl HostedLaunchCommand {
    pub fn with_exit_status(mut self, context: &std::path::Path) -> Self {
        let path =
            crate::utils::format::shell_escape(&context.with_extension("status").to_string_lossy());
        self.command
            .push_str(r#"; (adk_rc=$?; set -C; printf '%s' "$adk_rc" > "#);
        self.command.push_str(&path);
        self.command.push_str(r#"; exit "$adk_rc")"#);
        self
    }
}
