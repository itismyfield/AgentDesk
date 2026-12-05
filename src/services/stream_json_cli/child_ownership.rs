//! dcserver ownership of agy --print process groups.
use std::io;
use std::process::Command;

use crate::services::process::reaping::{CommandReapExt, ReapingChild};
use crate::services::provider::CancelToken;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::initialize;

#[derive(Default)]
pub(super) struct OwnedGroup {
    #[cfg(unix)]
    inner: Option<unix::Group>,
}

impl OwnedGroup {
    pub(super) fn launch(
        command: &mut Command,
        _agy_print: bool,
        _cancel: Option<&CancelToken>,
    ) -> io::Result<(ReapingChild, Self)> {
        #[cfg(unix)]
        if _agy_print && let Some(result) = unix::launch(command, _cancel) {
            let (child, group) = result?;
            return Ok((child, Self { inner: Some(group) }));
        }
        Ok((command.spawn_reaping()?, Self::default()))
    }

    pub(super) fn managed(&self) -> bool {
        #[cfg(unix)]
        return self.inner.is_some();
        #[cfg(not(unix))]
        false
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(group) = &mut self.inner {
            group.stop()?;
        }
        Ok(())
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub use unix::rescan_for_test;
