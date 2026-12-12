use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::config::TestEnvVarGuard;
use crate::config::test_env_lock::SharedTestEnvLockGuard;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::{SharedData, inflight};
use crate::services::provider::{CancelToken, ProviderKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UnreadTailShape {
    RowOutputMissing,
    MeasuredBacklog,
    ForeignWatcher { answer: bool },
}

pub(crate) struct UnreadTailSeed {
    pub(crate) registry: Arc<HealthRegistry>,
    pub(crate) shared: Arc<SharedData>,
    pub(crate) provider: ProviderKind,
    pub(crate) channel: ChannelId,
    pub(crate) tmux_session: String,
    token: Arc<CancelToken>,
    _env: TestEnvVarGuard,
    _root: tempfile::TempDir,
    _lock: SharedTestEnvLockGuard,
}

impl UnreadTailSeed {
    pub(crate) async fn start(channel: u64, shape: UnreadTailShape) -> Option<Self> {
        Self::start_for(channel, shape, ProviderKind::Claude, None).await
    }

    pub(super) async fn start_for(
        channel: u64,
        shape: UnreadTailShape,
        provider: ProviderKind,
        runtime: Option<RuntimeHandoffKind>,
    ) -> Option<Self> {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        if !crate::services::platform::tmux::is_available() {
            eprintln!("skipping #5996 unread-tail entry fixture: tmux unavailable");
            return None;
        }
        let root = tempfile::tempdir().expect("runtime root");
        let env =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
        let channel = ChannelId::new(channel);
        let registry = Arc::new(HealthRegistry::new());
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        let tmux_session = format!(
            "AgentDesk-{}-5996-l2a-{}-{channel}",
            provider.as_str(),
            std::process::id()
        );
        let _ = crate::services::platform::tmux::kill_session(&tmux_session, "#5996 seed reset");
        assert!(
            crate::services::platform::tmux::create_session(&tmux_session, None, "sleep 120")
                .expect("start tmux fixture")
                .status
                .success(),
            "the idle-tmux sites need a live pane"
        );

        let output = root.path().join(format!("unread-tail-{channel}.jsonl"));
        let ready = "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"session_id\":\"s\"}\n";
        let transcript = match shape {
            UnreadTailShape::RowOutputMissing => String::new(),
            UnreadTailShape::MeasuredBacklog => ready.to_string(),
            UnreadTailShape::ForeignWatcher { .. } => {
                format!(
                    "{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"ANSWER\"}}\n{ready}"
                )
            }
        };
        if !transcript.is_empty() {
            std::fs::write(&output, &transcript).expect("write transcript fixture");
        }
        let last_offset = match shape {
            UnreadTailShape::ForeignWatcher { answer: false } => transcript.len() as u64,
            _ => 0,
        };
        let user_msg = MessageId::new(channel.get() + 1);
        let token = Arc::new(CancelToken::new());
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                UserId::new(7),
                user_msg,
            )
            .await,
            "the seed's mailbox turn must start"
        );
        shared.restart.global_active.store(1, Ordering::Relaxed);

        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            1,
            user_msg.get(),
            user_msg.get() + 1,
            "#5996 unread-tail entry fixture".to_string(),
            None,
            Some(tmux_session.clone()),
            Some(output.to_string_lossy().to_string()),
            None,
            last_offset,
        );
        if let Some(kind) = runtime {
            crate::services::tmux_common::write_tmux_runtime_kind_marker(&tmux_session, kind)
                .expect("runtime kind marker");
            row.runtime_kind = Some(kind);
        }
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        if let UnreadTailShape::ForeignWatcher { .. } = shape {
            let foreign = format!("{tmux_session}-other");
            bind_watcher(&shared, channel, &foreign, &output, 0);
        } else {
            row.set_relay_owner_kind(inflight::RelayOwnerKind::Watcher);
        }
        inflight::save_inflight_state_create_new(&row).expect("persist row fixture");
        let stale_at = (chrono::Local::now() - chrono::Duration::minutes(30))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        edit_persisted_row(&provider, channel.get(), |row| {
            row["started_at"] = serde_json::Value::String(stale_at.clone());
            row["updated_at"] = serde_json::Value::String(stale_at);
        });

        Some(Self {
            registry,
            shared,
            provider,
            channel,
            tmux_session,
            token,
            _env: env,
            _root: root,
            _lock: lock,
        })
    }

    pub(crate) fn turn_kept(&self) -> bool {
        !self.token.cancelled.load(Ordering::Relaxed)
            && inflight::load_inflight_state(&self.provider, self.channel.get()).is_some()
    }
}

impl Drop for UnreadTailSeed {
    fn drop(&mut self) {
        let _ = crate::services::platform::tmux::kill_session(
            &self.tmux_session,
            "#5996 seed teardown",
        );
    }
}

pub(crate) fn bind_watcher(
    shared: &SharedData,
    channel: ChannelId,
    tmux_session: &str,
    output: &std::path::Path,
    heartbeat_ms: i64,
) {
    shared.tmux_watchers.insert(
        channel,
        crate::services::discord::TmuxWatcherHandle {
            tmux_session_name: tmux_session.to_string(),
            output_path: output.to_string_lossy().to_string(),
            paused: Arc::new(AtomicBool::new(false)),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
            pause_epoch: Arc::new(AtomicU64::new(0)),
            turn_delivered: Arc::new(AtomicBool::new(false)),
            last_heartbeat_ts_ms: Arc::new(AtomicI64::new(heartbeat_ms)),
        },
    );
}

pub(crate) fn edit_persisted_row(
    provider: &ProviderKind,
    channel: u64,
    edit: impl FnOnce(&mut serde_json::Value),
) -> std::path::PathBuf {
    let root = inflight::inflight_runtime_root().expect("inflight runtime root");
    let row_path = inflight::inflight_state_path(&root, provider, channel);
    let raw = std::fs::read_to_string(&row_path).expect("read row fixture");
    let mut row: serde_json::Value = serde_json::from_str(&raw).expect("parse row fixture");
    edit(&mut row);
    let raw = serde_json::to_string_pretty(&row).expect("serialize row fixture");
    std::fs::write(&row_path, raw).expect("rewrite row fixture");
    row_path
}
