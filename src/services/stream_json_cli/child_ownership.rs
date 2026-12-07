//! Daemon ownership of agy print process groups.

use std::{io, process::Command};

use crate::services::process::{
    configure_child_process_group,
    reaping::{CommandReapExt, ReapingChild},
};
use crate::services::provider::CancelToken;

#[cfg(unix)]
pub(super) mod unix;
#[cfg(unix)]
pub use unix::initialize;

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
