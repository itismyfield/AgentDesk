//! Startup-only menu detection; pane text is diagnostic evidence, never source authority.
use super::input::composer_status::startup_modal;
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) struct StartupCheck<'a> {
    cwd: &'a Path,
    tmux: Option<&'a str>,
    next_probe: Instant,
    error: Option<String>,
}

impl<'a> StartupCheck<'a> {
    pub(super) fn new(cwd: &'a Path, tmux: Option<&'a str>) -> Self {
        Self {
            cwd,
            tmux,
            next_probe: Instant::now(),
            error: None,
        }
    }

    pub(super) fn check(&mut self) -> Option<String> {
        let tmux = self.tmux?;
        if Instant::now() < self.next_probe {
            return None;
        }
        self.next_probe = Instant::now() + Duration::from_millis(500);
        let pane = crate::services::session_host::TmuxHost.capture_bounded(
            tmux,
            -80,
            Duration::from_millis(100),
        )?;
        let (reason, action) = startup_modal(&pane)?;
        Some(format!(
            "Codex startup blocked by {reason} dialog in {}. {action}",
            self.cwd.display()
        ))
    }

    pub(super) fn alive(&mut self, alive: bool) -> bool {
        if !alive {
            return false;
        }
        self.error = self.check();
        self.error.is_none()
    }

    pub(super) fn finish<T>(
        &mut self,
        result: Result<T, String>,
        progressed: impl FnOnce() -> Option<T>,
    ) -> Result<T, String> {
        match (result, self.error.take()) {
            (Err(_), Some(error)) => progressed().ok_or(error),
            (result, _) => result,
        }
    }
}

#[cfg(unix)]
pub(crate) fn is_startup_dialog_error(error: &str) -> bool {
    error
        .strip_prefix("Codex startup blocked by ")
        .is_some_and(|rest| {
            [
                "folder trust dialog in ",
                "sign-in dialog in ",
                "update dialog in ",
            ]
            .iter()
            .any(|reason| rest.starts_with(reason))
        })
}
