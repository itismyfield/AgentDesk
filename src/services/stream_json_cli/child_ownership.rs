//! Daemon ownership of child process groups: the shutdown/restart fence and agy print groups.

use std::{
    io,
    process::{Child, Command},
    sync::Arc,
};

use crate::services::process::{
    configure_child_process_group,
    reaping::{CommandReapExt, ReapingChild},
};
use crate::services::provider::CancelToken;

#[cfg(unix)]
pub(super) mod unix;
#[cfg(unix)]
pub use unix::{drain_for_restart, initialize};

/// Fence daemon child launches and wait for admitted owners to stop and settle their results.
#[cfg(unix)]
pub async fn shutdown() -> io::Result<()> {
    unix::shutdown().await
}

/// Held by a daemon-owned child group's owner until its result is stored.
pub struct DaemonChildAdmission {
    #[cfg(unix)]
    _admission: unix::Admission,
}

pub fn spawn_daemon_child(
    command: &mut Command,
    cancel: &Arc<CancelToken>,
) -> io::Result<(Child, DaemonChildAdmission)> {
    #[cfg(unix)]
    {
        let (child, admission) = unix::spawn_daemon_child(command, cancel)?;
        Ok((
            child,
            DaemonChildAdmission {
                _admission: admission,
            },
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = cancel;
        configure_child_process_group(command);
        Ok((command.spawn()?, DaemonChildAdmission {}))
    }
}

#[derive(Default)]
pub(super) struct Turn {
    #[cfg(unix)]
    admission: Option<unix::Admission>,
}

impl Turn {
    pub(super) fn admit(
        _agy_print: bool,
        _cancel: &mut Option<Arc<CancelToken>>,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        if _agy_print {
            return Ok(Self {
                admission: unix::admit(_cancel)?,
            });
        }
        Ok(Self::default())
    }

    pub(super) fn recording_settled(&mut self, _terminal: bool) {
        #[cfg(unix)]
        if let Some(admission) = &mut self.admission {
            admission.unsettled = !_terminal;
        }
    }
}

#[derive(Default)]
pub(super) struct OwnedGroup {
    #[cfg(unix)]
    guardian: Option<unix::Guardian>,
}

impl OwnedGroup {
    pub(super) fn spawn(
        command: &mut Command,
        _agy_print: bool,
        _cancel: Option<&CancelToken>,
    ) -> io::Result<(ReapingChild, Self)> {
        #[cfg(unix)]
        if _agy_print && let Some(result) = unix::spawn(command, _cancel) {
            let (child, guardian) = result?;
            return Ok((
                child,
                Self {
                    guardian: Some(guardian),
                },
            ));
        }

        configure_child_process_group(command);
        Ok((command.spawn_reaping()?, Self::default()))
    }

    pub(super) fn is_managed(&self) -> bool {
        #[cfg(unix)]
        return self.guardian.is_some();
        #[cfg(not(unix))]
        false
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(guardian) = &mut self.guardian {
            guardian.stop()?;
        }
        Ok(())
    }
}
