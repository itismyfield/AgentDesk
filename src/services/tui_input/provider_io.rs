use crate::services::{
    process::{kill_child_tree, spawn_simple_cancel_watcher},
    provider::{CancelToken, cancel_requested, register_child_pid},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
};
pub(crate) fn default_provider_home(provider: &str, variable: &str) -> Option<PathBuf> {
    if crate::config::test_instance::requested() {
        return crate::config::test_instance::environment::provider_home(provider)
            .ok()
            .flatten();
    }
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(format!(".{provider}"))))
}
pub(crate) enum ReadMode {
    Transcript,
    Receipt,
    Observation,
}
impl ReadMode {
    pub(crate) fn open(self, path: impl AsRef<Path>) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(match self {
                Self::Transcript => libc::O_NOFOLLOW | libc::O_NONBLOCK,
                Self::Receipt => libc::O_NOFOLLOW,
                Self::Observation => libc::O_NONBLOCK,
            });
        }
        options.open(path)
    }
    pub(crate) fn open_regular_readonly(self, path: impl AsRef<Path>) -> io::Result<File> {
        let file = self.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("transcript is not a regular file"));
        }
        Ok(file)
    }
}
pub(crate) fn run_simple_cancellable_command(
    mut command: Command,
    token: Option<Arc<CancelToken>>,
    prompt: Option<&str>,
    provider: &str,
    read_error: &str,
) -> Result<Output, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("Failed to start {provider}: {e}"))?;
    let pid = child.id();
    register_child_pid(token.as_deref(), pid);
    let cancelled = || format!("{provider} request cancelled");
    if cancel_requested(token.as_deref()) {
        kill_child_tree(&mut child);
        return Err(cancelled());
    }
    let watcher = spawn_simple_cancel_watcher(token.clone(), pid);
    if let Some(prompt) = prompt
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(prompt.as_bytes());
    }
    let result = child.wait_with_output();
    watcher.disarm();
    let was_cancelled = cancel_requested(token.as_deref());
    let output = result.map_err(|e| format!("{read_error}: {e}"))?;
    if was_cancelled {
        return Err(cancelled());
    }
    Ok(output)
}
