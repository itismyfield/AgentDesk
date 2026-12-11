//! Daemon ownership of agy print process groups.

use std::{io, process::Command, sync::Arc};

use crate::services::process::{
    configure_child_process_group,
    reaping::{CommandReapExt, ReapingChild},
};
use crate::services::provider::CancelToken;

#[cfg(unix)]
pub(super) mod unix;
#[cfg(unix)]
pub use unix::{drain_for_restart, initialize};

/// Fence agy launches and wait for admitted runners to stop and settle their recordings.
#[cfg(unix)]
pub async fn shutdown() -> io::Result<()> {
    unix::shutdown().await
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
