//! dcserver ownership of agy --print process groups.
use std::io;
use std::process::Command;
use std::sync::Arc;

use crate::services::process::reaping::{CommandReapExt, ReapingChild};
use crate::services::provider::CancelToken;

tokio::task_local! { static DISCORD_TURN: (); }

pub fn with_discord_turn<T>(execute: impl FnOnce() -> T) -> T {
    DISCORD_TURN.sync_scope((), execute)
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::initialize;

#[derive(Default)]
pub struct ShutdownFence {
    #[cfg(unix)]
    inner: Option<unix::Fence>,
}

pub fn fence() -> ShutdownFence {
    ShutdownFence {
        #[cfg(unix)]
        inner: unix::fence(),
    }
}

impl ShutdownFence {
    pub async fn drain(&self) {
        #[cfg(unix)]
        if let Some(inner) = &self.inner {
            inner.drain().await;
        }
    }
}

/// Returns true only when this exact turn owes an interruption notice to shutdown.
pub fn owes_restart_notice(_token: &CancelToken) -> bool {
    #[cfg(unix)]
    return unix::owes_restart_notice(_token);
    #[cfg(not(unix))]
    false
}

pub fn restart_notice_secured(_token: &CancelToken) {
    #[cfg(unix)]
    unix::restart_notice_secured(_token);
}

#[derive(Default)]
pub(super) struct OwnedGroup {
    #[cfg(unix)]
    inner: Option<unix::Group>,
}

impl OwnedGroup {
    pub(super) fn launch(
        command: &mut Command,
        _agy_print: bool,
        _cancel: &mut Option<Arc<CancelToken>>,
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

#[cfg(all(unix, feature = "test-support"))]
pub use unix::rescan_for_test;
