//! #3089 Phase B0 — durable delivery-record sidecar store (mixed-binary safe).
use std::fs;
use std::path::{Path, PathBuf};

use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};

use crate::services::discord::runtime_store;
use crate::services::provider::ProviderKind;

mod owner_context;
#[cfg(unix)]
pub mod parked_owner;
mod rollout;
mod store;

pub use owner_context::watcher_owner_channel_for_delivery_channel;
pub(super) use rollout::delivery_record_rollout_health_json;
use store::delivery_owner_context_path;
pub use store::{
    ConfirmedDeliveryReceipt, DeliveredCommit, DeliveryRecord, DeliveryRecordLock,
    ExactJsonlSourceIdentity, WatcherOwnerContext, delivery_record_path, lock_record_path,
    read_record_at,
};

/// The transient lease (design §4.3). `deadline_epoch_ms` is ABSOLUTE
/// wall-clock (review r2 H): the in-memory `lease_now_ms()` is process-monotonic
/// and meaningless after a restart. `holder_generation` distinguishes a
/// pre-restart holder (reclaim immediately) from a live one.
#[allow(dead_code)] // #3089 B0: constructed by B1's lease writer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableLease {
    /// Stable serialized holder id. The in-memory `LeaseHolder` enum
    /// (Watcher/Sink/Bridge) maps to this in B1's writer — kept a plain `u64`
    /// here so the durable record carries no cross-module / serde-fragile dep.
    pub holder_id: u64,
    pub attempt_id: u64,
    pub range: (u64, u64),
    pub deadline_epoch_ms: u64,
    pub holder_generation: i64,
}

/// Read the durable record. `None` when the runtime root is unavailable, the
/// file is missing, or the content is malformed (I3 conservative).
#[allow(dead_code)] // #3089 B0: read by B1 shadow assert / B2 read-authority.
pub fn read_record(provider: &ProviderKind, channel_id: u64) -> Option<DeliveryRecord> {
    read_record_at(&delivery_record_path(provider, channel_id)?)
}

pub fn current_generation_mtime_ns(tmux_session_name: &str) -> i64 {
    #[cfg(unix)]
    {
        crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(
            tmux_session_name,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = tmux_session_name;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::owner_context::watcher_owner_channel_from_context_at;
    use super::store::delivery_owner_context_path_in_root;
    use super::*;

    #[test]
    fn watcher_owner_context_resolves_only_its_session_and_generation_3751() {
        let dir = tempfile::tempdir().unwrap();
        let context_path =
            delivery_owner_context_path_in_root(dir.path(), &ProviderKind::Claude, 123);
        let context = WatcherOwnerContext {
            watcher_owner_channel_id: 456,
            tmux_session_name: "AgentDesk-claude-foo".into(),
            generation_mtime_ns: 700,
        };
        fs::create_dir_all(context_path.parent().unwrap()).unwrap();
        fs::write(&context_path, serde_json::to_string(&context).unwrap()).unwrap();

        assert_eq!(
            watcher_owner_channel_from_context_at(&context_path, "AgentDesk-claude-foo", 700),
            Some(456)
        );
        for (session, generation) in [("AgentDesk-claude-bar", 700), ("AgentDesk-claude-foo", 701)]
        {
            assert_eq!(
                watcher_owner_channel_from_context_at(&context_path, session, generation),
                None
            );
        }
    }

    #[test]
    fn rollout_health_ignores_retired_delivery_record_env() {
        const CHILD: &str = "ADK_TEST_DELIVERY_RECORD_ROLLOUT_CHILD";
        const SHADOW: &str = "AGENTDESK_DELIVERY_RECORD_SHADOW";
        const AUTHORITY: &str = "AGENTDESK_DELIVERY_RECORD_AUTHORITY";
        let expected = serde_json::json!({
            "shadow_enabled": false,
            "authority_enabled": true,
            "mode": "authority_only",
            "dedup_authority": "durable_delivery_record_frontier",
            "same_turn_backward_write_enforcement": "enforcing",
            "flag_source": {"shadow": "compiled_default", "authority": "compiled_default"},
            "warning_count": 0,
            "configuration_warnings": [],
        });
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(delivery_record_rollout_health_json(), expected);
            return;
        }
        let qualified = format!(
            "{}::rollout_health_ignores_retired_delivery_record_env",
            module_path!().split_once("::").unwrap().1
        );
        for env in [None, Some(("1", "0")), Some(("0", "1"))] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &qualified, "--nocapture"])
                .env(CHILD, "1")
                .env_remove(SHADOW)
                .env_remove(AUTHORITY);
            if let Some((shadow, authority)) = env {
                child.env(SHADOW, shadow).env(AUTHORITY, authority);
            }
            let output = child.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{env:?}: {stdout}");
            assert!(
                stdout.contains("1 passed; 0 failed; 0 ignored;"),
                "{stdout}"
            );
        }
    }

    #[test]
    fn panel_channel_id_backward_compatible_serde_default_3610b() {
        // #3610 PR-1b backward compat: a PR-1 record (or any pre-#3610b record) has
        // NO `panel_channel_id` field. `#[serde(default)]` must deserialize it to
        // `None` without error, leaving the rest of the frontier intact.
        let legacy_json = r#"{
            "delivery_lease": null,
            "delivered_frontier": {
                "range": [0, 443154],
                "generation_mtime_ns": 700000000,
                "attempts": 1,
                "panel_msg_id": 555111222
            }
        }"#;
        let record: DeliveryRecord = serde_json::from_str(legacy_json).unwrap();
        let frontier = record.delivered_frontier.unwrap();
        assert_eq!(frontier.panel_msg_id, Some(555_111_222));
        assert_eq!(frontier.panel_channel_id, None); // serde default — no field present
        assert_eq!(frontier.range, (0, 443_154));
    }
}
