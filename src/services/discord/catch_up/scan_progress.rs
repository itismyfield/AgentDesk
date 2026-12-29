use super::super::runtime_store;
#[cfg(any(test, feature = "test-support"))]
pub(super) use super::super::shared_state::catch_up_retry::scan::clear_channel_discarding_catch_up_backlog;
use super::super::shared_state::catch_up_retry::scan::path;
pub(super) use super::super::shared_state::catch_up_retry::scan::{
    Origin, advance, has_file, read, read_with_origin,
};
use crate::domain::{ids::ChannelId, provider::ProviderKind};
use crate::services::platform::checkpoint_lock::CheckpointLock;
use std::fs;
pub(super) fn remove(provider: &ProviderKind, channel: ChannelId) {
    let Some(path) = path(provider, channel) else {
        return;
    };
    let lock_path = path.with_extension("json.lock");
    if !path.exists() && !lock_path.exists() {
        return;
    }
    let result = (|| -> std::io::Result<()> {
        let guard = CheckpointLock::acquire(&lock_path, true)?;
        for file in [&path, &lock_path] {
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let sync = runtime_store::fsync_parent_dir(&path);
        drop(guard);
        sync
    })();
    if let Err(error) = result {
        tracing::warn!(channel_id=channel.get(), %error, "stale scanner progress removal failed");
    }
}
