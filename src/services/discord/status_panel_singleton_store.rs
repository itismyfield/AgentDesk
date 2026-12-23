//! Durable per-channel binding for the two-message singleton status panel.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::services::discord::runtime_store::channel_store_path::channel_file_path_in_root;
use crate::services::discord::runtime_store;
use crate::services::provider::ProviderKind;

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPanelSingletonBinding {
    pub panel_message_id: u64,
    pub generation: u64,
}

fn load_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
) -> Option<StatusPanelSingletonBinding> {
    let raw = fs::read_to_string(channel_file_path_in_root(
        root, provider, token_hash, channel_id,
    ))
    .ok()?;
    let binding = serde_json::from_str::<StatusPanelSingletonBinding>(&raw).ok()?;
    (binding.panel_message_id != 0).then_some(binding)
}

pub(in crate::services::discord) fn clear_if_current_generation_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    expected: StatusPanelSingletonBinding,
) -> bool {
    let _guard = STORE_WRITE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if load_in_root(root, provider, token_hash, channel_id) != Some(expected) {
        return false;
    }
    let path = channel_file_path_in_root(root, provider, token_hash, channel_id);
    match crate::runtime_layout::remove_file_if_present(&path) {
        Ok(true) => {
            runtime_store::sync_removed(&path);
            true
        }
        Ok(false) => false,
        Err(error) => {
            tracing::warn!(channel_id, %error, "could not consume retired status-panel singleton");
            false
        }
    }
}

pub fn load(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
) -> Option<StatusPanelSingletonBinding> {
    let root = runtime_store::discord_status_panel_singletons_root()?;
    load_in_root(&root, provider, token_hash, channel_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_cas_keeps_a_writer_that_rebound_the_same_panel() {
        let root = tempfile::tempdir().expect("singleton root");
        let (provider, token_hash, channel_id) = (ProviderKind::Claude, "test-token", 57_080);
        let binding = |generation| StatusPanelSingletonBinding {
            panel_message_id: 700,
            generation,
        };
        let bind = |generation| {
            let path = channel_file_path_in_root(root.path(), &provider, token_hash, channel_id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, serde_json::to_vec(&binding(generation)).unwrap()).unwrap();
        };
        let clear = |panel_message_id, generation| {
            clear_if_current_generation_in_root(
                root.path(),
                &provider,
                token_hash,
                channel_id,
                StatusPanelSingletonBinding {
                    panel_message_id,
                    generation,
                },
            )
        };
        let load = || load_in_root(root.path(), &provider, token_hash, channel_id);

        // The re-binding writer lands first: the late generation-4 release is refused.
        bind(4);
        bind(5);
        assert!(!clear(700, 4));
        assert!(!clear(701, 5));
        assert_eq!(load(), Some(binding(5)));
        // The release lands first: the re-bind that follows still wins.
        assert!(clear(700, 5));
        assert_eq!(load(), None);
        bind(6);
        assert!(!clear(700, 5));
        assert_eq!(load(), Some(binding(6)));
    }
}
