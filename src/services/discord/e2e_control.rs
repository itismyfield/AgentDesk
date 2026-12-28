#[cfg(any(test, feature = "test-support"))]
pub use super::e2e_channels::{BootConfig, TestControlGuard};
pub use super::e2e_channels::{channel_is_allowed, enabled, is_e2e_channel};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use crate::domain::ids::{ChannelId, MessageId};
use serde::{Deserialize, Serialize};

use super::health::HealthRegistry;
use crate::domain::provider::ProviderKind;

const INJECTION_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscordFailureOperation {
    Send,
    Delete,
}

impl DiscordFailureOperation {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "send" => Some(Self::Send),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InjectionState {
    remaining: u32,
    expires_at_unix: i64,
}

static INJECTION_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
fn injection_root() -> Option<PathBuf> {
    super::runtime_store::runtime_root().map(|root| root.join("e2e_discord_failures"))
}

fn injection_path(
    provider: &ProviderKind,
    channel_id: u64,
    operation: DiscordFailureOperation,
) -> Option<PathBuf> {
    let operation = match operation {
        DiscordFailureOperation::Send => "send",
        DiscordFailureOperation::Delete => "delete",
    };
    injection_root().map(|root| {
        root.join(provider.as_str())
            .join(channel_id.to_string())
            .join(format!("{operation}.json"))
    })
}

fn remove_empty_ancestors(path: &Path, root: &Path) {
    let mut current = path.parent();
    while let Some(directory) = current {
        if directory == root || !directory.starts_with(root) {
            break;
        }
        match std::fs::remove_dir(directory) {
            Ok(()) => current = directory.parent(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                current = directory.parent();
            }
            Err(_) => break,
        }
    }
    let _ = std::fs::remove_dir(root);
}

fn remove_injection_file(path: &Path, root: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => {
            remove_empty_ancestors(path, root);
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "failed to remove E2E Discord failure injection");
            false
        }
    }
}

fn sweep_expired_locked(root: &Path, now: i64) -> usize {
    let mut removed = 0;
    let Ok(providers) = std::fs::read_dir(root) else {
        return 0;
    };
    for provider in providers.flatten().filter(|entry| entry.path().is_dir()) {
        let Ok(channels) = std::fs::read_dir(provider.path()) else {
            continue;
        };
        for channel in channels.flatten().filter(|entry| entry.path().is_dir()) {
            let Ok(files) = std::fs::read_dir(channel.path()) else {
                continue;
            };
            for file in files.flatten().filter(|entry| entry.path().is_file()) {
                let path = file.path();
                let expired = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<InjectionState>(&raw).ok())
                    .is_none_or(|state| state.expires_at_unix <= now || state.remaining == 0);
                if expired && remove_injection_file(&path, root) {
                    removed += 1;
                }
            }
        }
    }
    removed
}

pub fn sweep_expired() -> usize {
    if !enabled() {
        return 0;
    }
    let Some(root) = injection_root() else {
        return 0;
    };
    let _lock = INJECTION_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    sweep_expired_locked(&root, chrono::Utc::now().timestamp())
}

pub fn arm_failure(
    provider: ProviderKind,
    channel_id: u64,
    operation: DiscordFailureOperation,
    count: u32,
) -> Result<(), &'static str> {
    if !enabled() {
        return Err("E2E Discord controls are disabled");
    }
    if !channel_is_allowed(channel_id) {
        return Err("channel is not in AGENTDESK_E2E_CHANNEL_IDS");
    }
    if count == 0 || count > 10 {
        return Err("count must be between 1 and 10");
    }
    let root = injection_root().ok_or("AgentDesk runtime root is unavailable")?;
    let path = injection_path(&provider, channel_id, operation)
        .ok_or("AgentDesk runtime root is unavailable")?;
    let payload = serde_json::to_string(&InjectionState {
        remaining: count,
        expires_at_unix: chrono::Utc::now().timestamp()
            + i64::try_from(INJECTION_TTL.as_secs()).unwrap_or(300),
    })
    .map_err(|_| "failed to encode injection state")?;
    let _lock = INJECTION_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    sweep_expired_locked(&root, chrono::Utc::now().timestamp());
    super::runtime_store::atomic_write(&path, &payload)
        .map_err(|_| "failed to persist injection state")
}

pub fn clear_failure(
    provider: &ProviderKind,
    channel_id: u64,
    operation: DiscordFailureOperation,
) -> bool {
    if !channel_is_allowed(channel_id) {
        return false;
    }
    let Some(root) = injection_root() else {
        return false;
    };
    let Some(path) = injection_path(provider, channel_id, operation) else {
        return false;
    };
    let _lock = INJECTION_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    remove_injection_file(&path, &root)
}

pub async fn delete_message(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> Result<(), String> {
    if !channel_is_allowed(channel_id.get()) {
        return Err("channel is not in AGENTDESK_E2E_CHANNEL_IDS".to_string());
    }
    let http = registry
        .bots
        .resolve_bot_http(provider.as_str())
        .await
        .map_err(|(_, body)| body)?;
    super::http::delete_channel_message(&http, channel_id, message_id)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashSet;

    fn reset_for_tests() {
        if let Some(root) = injection_root() {
            let _ = std::fs::remove_dir_all(root);
        }
    }

    fn expire_for_tests(
        provider: &ProviderKind,
        channel_id: u64,
        operation: DiscordFailureOperation,
    ) {
        let Some(path) = injection_path(provider, channel_id, operation) else {
            return;
        };
        let payload = serde_json::to_string(&InjectionState {
            remaining: 1,
            expires_at_unix: chrono::Utc::now().timestamp() - 1,
        })
        .expect("serialize expired injection");
        super::super::runtime_store::atomic_write(&path, &payload)
            .expect("persist expired injection");
    }

    fn isolate_runtime_root() -> (tempfile::TempDir, crate::config::TestEnvVarGuard) {
        let root = tempfile::tempdir().expect("runtime root");
        let guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        (root, guard)
    }

    #[test]
    fn disabled_surface_cannot_arm_or_consume() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (_root, _root_guard) = isolate_runtime_root();
        let _control = TestControlGuard::set(false, [44]);
        reset_for_tests();

        assert_eq!(
            arm_failure(ProviderKind::Claude, 44, DiscordFailureOperation::Send, 1,),
            Err("E2E Discord controls are disabled")
        );
        assert!(
            injection_path(&ProviderKind::Claude, 44, DiscordFailureOperation::Send)
                .is_some_and(|path| !path.exists())
        );
    }

    #[test]
    fn allowlist_rejects_unconfigured_channels() {
        use std::cell::Cell;

        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (_root, _root_guard) = isolate_runtime_root();
        let config = BootConfig::default();
        let inputs = Cell::new((true, 44));
        let enabled_reads = Cell::new(0);
        let channel_reads = Cell::new(0);
        let read_enabled = || {
            enabled_reads.set(enabled_reads.get() + 1);
            inputs.get().0
        };
        let read_channels = || {
            channel_reads.set(channel_reads.get() + 1);
            HashSet::from([inputs.get().1])
        };
        let allowed = |id| config.channel_is_allowed(id, read_enabled, read_channels);

        assert!(config.enabled(read_enabled));
        assert_eq!(channel_reads.get(), 0);
        assert!(allowed(44));
        inputs.set((false, 45));
        assert!(allowed(44));
        assert!(!allowed(45));
        assert!(!BootConfig::default().channel_is_allowed(45, || false, read_channels));
        assert_eq!((enabled_reads.get(), channel_reads.get()), (1, 1));

        let _control = TestControlGuard::set(true, [44]);
        reset_for_tests();

        assert!(channel_is_allowed(44));
        assert!(!channel_is_allowed(45));
        assert_eq!(
            arm_failure(ProviderKind::Claude, 45, DiscordFailureOperation::Send, 1),
            Err("channel is not in AGENTDESK_E2E_CHANNEL_IDS")
        );
        assert!(
            injection_path(&ProviderKind::Claude, 45, DiscordFailureOperation::Send)
                .is_some_and(|path| !path.exists())
        );
    }

    #[test]
    fn injection_is_scoped_persisted_and_clearable() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (_root, _root_guard) = isolate_runtime_root();
        let _control = TestControlGuard::set(true, [44]);
        reset_for_tests();

        arm_failure(ProviderKind::Claude, 44, DiscordFailureOperation::Send, 2).unwrap();
        assert!(
            injection_path(&ProviderKind::Claude, 44, DiscordFailureOperation::Send)
                .is_some_and(|path| path.exists()),
            "the injection must survive a dcserver restart in the runtime store"
        );
        assert!(
            injection_path(&ProviderKind::Codex, 44, DiscordFailureOperation::Send)
                .is_some_and(|path| !path.exists())
        );

        arm_failure(ProviderKind::Claude, 44, DiscordFailureOperation::Delete, 1).unwrap();
        assert!(clear_failure(
            &ProviderKind::Claude,
            44,
            DiscordFailureOperation::Delete,
        ));
        assert!(
            injection_path(&ProviderKind::Claude, 44, DiscordFailureOperation::Delete)
                .is_some_and(|path| !path.exists())
        );
        assert!(!clear_failure(
            &ProviderKind::Claude,
            44,
            DiscordFailureOperation::Delete,
        ));
    }

    #[test]
    fn arm_sweeps_expired_files_and_empty_directories() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (_root, _root_guard) = isolate_runtime_root();
        let _control = TestControlGuard::set(true, [44, 45]);
        reset_for_tests();

        expire_for_tests(&ProviderKind::Claude, 44, DiscordFailureOperation::Delete);
        let expired_path =
            injection_path(&ProviderKind::Claude, 44, DiscordFailureOperation::Delete).unwrap();
        let expired_channel_dir = expired_path.parent().unwrap().to_path_buf();
        assert!(expired_path.exists());

        arm_failure(ProviderKind::Claude, 45, DiscordFailureOperation::Send, 1).unwrap();
        assert!(!expired_path.exists());
        assert!(!expired_channel_dir.exists());
        assert_eq!(sweep_expired(), 0);
    }
}
