use crate::services::process::wait_with_output_timeout;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_PREVIEW_BYTES: usize = 4096;

#[derive(Debug)]
pub struct GitCommand {
    repo: Option<PathBuf>,
    args: Vec<OsString>,
    timeout: Duration,
    envs: Vec<(OsString, OsString)>,
}

impl Default for GitCommand {
    fn default() -> Self {
        Self::new()
    }
}

impl GitCommand {
    pub fn new() -> Self {
        Self {
            repo: None,
            args: Vec::new(),
            timeout: DEFAULT_GIT_TIMEOUT,
            envs: Vec::new(),
        }
    }

    pub fn repo(mut self, repo: impl AsRef<Path>) -> Self {
        self.repo = Some(repo.as_ref().to_path_buf());
        self
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    pub fn run_text(self) -> Result<String, GitCommandError> {
        let output = self.run_output()?;
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    pub fn run_output(self) -> Result<Output, GitCommandError> {
        let context = GitCommandContext::new(&self);
        let args_for_span = context.args.join(" ");
        let repo_for_span = context
            .repo
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "<current>".to_string());
        let span = tracing::debug_span!(
            "git.command",
            repo = %repo_for_span,
            args = %args_for_span,
            timeout_ms = self.timeout.as_millis()
        );
        let _guard = span.enter();

        let mut command = super::git_command();
        command.args(&self.args);
        if let Some(repo) = &self.repo {
            command.current_dir(repo);
        }
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let child = command
            .spawn()
            .map_err(|source| GitCommandError::spawn(context.clone(), source))?;
        let started_at = Instant::now();
        let output =
            wait_with_output_timeout(child, self.timeout, "git command").map_err(|error| {
                if started_at.elapsed() >= self.timeout {
                    GitCommandError::timed_out(context.clone(), self.timeout)
                } else {
                    GitCommandError::wait(context.clone(), io::Error::other(error))
                }
            })?;
        tracing::debug!(status = %output.status, elapsed_ms = started_at.elapsed().as_millis(), "git command finished");

        if !output.status.success() {
            return Err(GitCommandError::status(context, output));
        }

        Ok(output)
    }
}

#[derive(Debug, Clone)]
struct GitCommandContext {
    args: Vec<String>,
    repo: Option<PathBuf>,
}

impl GitCommandContext {
    fn new(command: &GitCommand) -> Self {
        Self {
            args: command
                .args
                .iter()
                .map(|arg| arg.to_string_lossy().to_string())
                .collect(),
            repo: command.repo.clone(),
        }
    }

    fn command_line(&self) -> String {
        if self.args.is_empty() {
            "git".to_string()
        } else {
            format!("git {}", self.args.join(" "))
        }
    }
}

#[derive(Debug)]
pub struct GitCommandError {
    kind: GitCommandErrorKind,
    context: GitCommandContext,
    timeout: Option<Duration>,
    status: Option<ExitStatus>,
    stderr: Vec<u8>,
    source: Option<io::Error>,
}

impl GitCommandError {
    fn new(kind: GitCommandErrorKind, context: GitCommandContext) -> Self {
        Self {
            kind,
            context,
            timeout: None,
            status: None,
            stderr: Vec::new(),
            source: None,
        }
    }

    fn spawn(context: GitCommandContext, source: io::Error) -> Self {
        Self {
            source: Some(source),
            ..Self::new(GitCommandErrorKind::Spawn, context)
        }
    }

    fn wait(context: GitCommandContext, source: io::Error) -> Self {
        Self {
            source: Some(source),
            ..Self::new(GitCommandErrorKind::Wait, context)
        }
    }

    fn timed_out(context: GitCommandContext, timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            ..Self::new(GitCommandErrorKind::Timeout, context)
        }
    }

    fn status(context: GitCommandContext, output: Output) -> Self {
        Self {
            status: Some(output.status),
            stderr: output.stderr,
            ..Self::new(GitCommandErrorKind::Status, context)
        }
    }

    pub fn status_code(&self) -> Option<i32> {
        self.status.and_then(|status| status.code())
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }

    #[cfg(test)]
    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }
}

impl fmt::Display for GitCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.context.command_line())?;
        if let Some(repo) = &self.context.repo {
            write!(f, " in {}", repo.display())?;
        }
        match self.kind {
            GitCommandErrorKind::Spawn => write!(f, " failed to start")?,
            GitCommandErrorKind::Wait => write!(f, " failed while waiting")?,
            GitCommandErrorKind::Timeout => {
                let timeout = self.timeout.unwrap_or(DEFAULT_GIT_TIMEOUT);
                write!(f, " timed out after {}ms", timeout.as_millis())?;
            }
            GitCommandErrorKind::Status => {
                if let Some(status) = self.status {
                    write!(f, " failed with status {status}")?;
                } else {
                    write!(f, " failed")?;
                }
            }
        }
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        if !self.stderr.is_empty() {
            write!(f, ": stderr: {}", preview_text(&self.stderr))?;
        }
        Ok(())
    }
}

impl std::error::Error for GitCommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitCommandErrorKind {
    Spawn,
    Wait,
    Timeout,
    Status,
}

fn preview_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut preview = text.trim().to_string();
    if preview.len() > STDERR_PREVIEW_BYTES {
        crate::utils::format::safe_truncate(&mut preview, STDERR_PREVIEW_BYTES);
        preview.push_str("...");
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::{GitCommand, STDERR_PREVIEW_BYTES, preview_text};
    use std::time::Duration;

    // A multi-byte char straddling the cap used to panic in `String::truncate`.
    #[test]
    fn preview_text_truncates_multibyte_stderr_on_a_char_boundary() {
        let stderr = "한".repeat(STDERR_PREVIEW_BYTES);
        assert!(!stderr.is_char_boundary(STDERR_PREVIEW_BYTES));

        let preview = preview_text(stderr.as_bytes());

        let body = preview
            .strip_suffix("...")
            .expect("truncated preview ends with ...");
        assert!(body.len() <= STDERR_PREVIEW_BYTES);
        assert!(stderr.starts_with(body));
    }

    #[test]
    fn run_text_captures_stdout() {
        let version = GitCommand::new()
            .timeout(Duration::from_secs(5))
            .args(["--version"])
            .run_text()
            .expect("git --version should run");

        assert!(version.starts_with("git version "));
    }

    #[test]
    fn status_error_preserves_stderr() {
        let error = GitCommand::new()
            .timeout(Duration::from_secs(5))
            .args(["rev-parse", "--verify", "definitely-not-a-real-ref"])
            .run_output()
            .expect_err("invalid ref should fail");

        assert!(!error.stderr().is_empty());
        assert!(error.status_code().is_some());
    }
}
