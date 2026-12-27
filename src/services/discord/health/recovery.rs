use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::{self as discord, SharedData};
use crate::services::provider::ProviderKind;

use super::HealthRegistry;
pub(crate) mod self_watchdog;

pub use self_watchdog::spawn_watchdog;

mod stop_judgement;
mod stop_result;
use stop_judgement::host_guard_preserved;
pub(crate) use stop_judgement::{
    judge_provider_channel_stop, stop_channel_runtime, stop_judged_provider_channel,
};
#[cfg(test)]
pub use stop_result::TOKEN_SUPERSEDED_PATH;
pub use stop_result::{FinishCancelledMailboxResult, InflightDisposition, RuntimeTurnStopResult};

mod channel_runtime;
mod runtime_lookup;
mod runtime_stop;

use channel_runtime::shared_for_provider;
pub use channel_runtime::{
    ProviderMailboxState, schedule_pending_queue_drain_after_cancel, snapshot_pending_queue_state,
};
pub(crate) use channel_runtime::{channel_has_active_turn, resume_runtime_for_channel};
pub use runtime_lookup::{
    HardStopRuntimeResult, finish_cancelled_provider_channel_mailbox,
    provider_channel_mailbox_state,
    stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
use runtime_stop::stop_judged_channel_runtime;

#[derive(Clone, Debug, Default)]
pub struct PendingQueueSnapshot {
    pub queue_depth: usize,
    pub disk_present: Option<bool>,
    pub message_ids: Vec<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PostCancelDrainOutcome {
    pub queue_depth_after: Option<usize>,
}

impl PostCancelDrainOutcome {
    fn skipped() -> Self {
        Self::default()
    }
}

async fn apply_runtime_hard_stop_cleanup(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    finish: &discord::FinishTurnResult,
    stop_source: &'static str,
    kick_queue: bool,
) -> bool {
    if let Some(token) = finish.removed_token.as_ref() {
        token.cancelled.store(true, Ordering::Relaxed);
        discord::saturating_decrement_global_active(shared);
    }

    shared.restart.recovering_channels.remove(&channel_id);

    let runtime_session_cleared = {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            session.clear_provider_session();
            true
        } else {
            false
        }
    };

    if kick_queue && finish.mailbox_online && finish.has_pending {
        discord::schedule_deferred_idle_queue_kickoff(
            shared.clone(),
            provider.clone(),
            channel_id,
            stop_source,
        );
    }

    runtime_session_cleared
}

#[cfg(test)]
mod hard_stop_completion_event_tests {
    use std::future::Future;
    use std::io::{self, Write};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use tracing_subscriber::fmt::MakeWriter;

    use super::super::HealthRegistry;
    use crate::config::TestEnvVarGuard;
    use crate::services::discord::SharedData;
    use crate::services::provider::{CancelToken, ProviderKind};

    #[derive(Clone)]
    struct CapturingWriter {
        buffer: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for CapturingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.buffer
                .lock()
                .expect("log buffer lock")
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CapturingWriter {
        type Writer = CapturingWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    pub(super) async fn capture_warns_async<F, Fut, T>(f: F) -> (T, String)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = CapturingWriter {
            buffer: buffer.clone(),
        };
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(writer)
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        let result = f().await;
        drop(guard);
        (
            result,
            String::from_utf8_lossy(&buffer.lock().expect("log buffer lock").clone()).into_owned(),
        )
    }

    async fn seed_owner(
        shared: &SharedData,
        provider: &ProviderKind,
        channel: ChannelId,
        id: u64,
        text: &str,
    ) {
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(provider), channel)
            .await
            .unwrap();
        let item = serde_json::from_value(serde_json::json!({
            "author_id": id, "message_id": id, "source_message_ids": [id],
            "channel_id": channel.get(), "queued_generation": 1, "text": text,
        }))
        .unwrap();
        mailbox
            .v2_admit_ticket(item, format!("recovery-{id}"))
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn provider_known_cancelled_finish_prefers_mailbox_owner_over_stale_sibling_session() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_248);
        let token = Arc::new(CancelToken::new());

        assert!(
            super::super::super::mailbox_try_start_turn(
                &second,
                channel,
                token.clone(),
                UserId::new(4_048_249),
                MessageId::new(4_048_250),
            )
            .await
        );
        seed_owner(
            &second,
            &provider,
            channel,
            4_048_249,
            "pending after cancelled finish",
        )
        .await;
        token.cancelled.store(true, Ordering::Relaxed);
        first.restart.global_active.store(1, Ordering::Relaxed);
        second.restart.global_active.store(1, Ordering::Relaxed);
        crate::services::discord::health::test_support::seed_runtime_session(&first, channel).await;
        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;
        let mut first_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&first);
        let mut second_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&second);

        let result = super::finish_cancelled_provider_channel_mailbox(
            Some(&registry),
            Some(provider.as_str()),
            Some(channel.get()),
            "provider_known_cancelled_sibling_ownership_test",
            None,
        )
        .await;

        assert!(result.cleared_active_turn);
        assert!(result.global_active_decremented);
        assert!(result.has_pending_queue);
        assert_eq!(first.restart.global_active.load(Ordering::Relaxed), 1);
        assert_eq!(second.restart.global_active.load(Ordering::Relaxed), 0);
        assert!(
            first.mailbox_peek(channel).is_none(),
            "cancelled finish must not mint an empty mailbox on the first sibling"
        );
        let second_snapshot = second
            .mailbox_peek(channel)
            .expect("owning sibling mailbox should remain registered")
            .snapshot()
            .await;
        assert!(second_snapshot.cancel_token.is_none());
        assert_eq!(second_snapshot.queue_depth(), 1);
        let global_snapshot =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("global mirror should retain the owning sibling mailbox")
                .snapshot()
                .await;
        assert!(global_snapshot.cancel_token.is_none());
        assert_eq!(global_snapshot.queue_depth(), 1);
        let event = tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
            .await
            .expect("owning sibling completion event should not time out")
            .expect("owning sibling completion bus should remain open");
        assert_eq!(event.channel_id, channel);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), first_rx.recv())
                .await
                .is_err(),
            "non-owning sibling must not publish completion"
        );
    }
}

#[cfg(test)]
mod owning_runtime_http_tests {
    use super::super::HealthRegistry;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::ChannelId;
}

#[cfg(test)]
mod post_cancel_drain_tests {
    use super::*;
    use crate::services::discord::health::test_support::isolated_runtime_root;

    #[tokio::test]
    async fn queue_truth_drain_distinguishes_unreachable_from_empty() {
        let _root = isolated_runtime_root();
        let shared = discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        registry.register("claude".into(), shared.clone()).await;
        let channel = ChannelId::new(6038732);
        let empty =
            schedule_pending_queue_drain_after_cancel(&registry, "claude", channel, "test_empty")
                .await;
        assert_eq!(empty.queue_depth_after, Some(0));
        shared.mailboxes.insert_unreachable_for_test(channel);
        let lost =
            schedule_pending_queue_drain_after_cancel(&registry, "claude", channel, "test_lost")
                .await;
        shared.mailboxes.remove_fixture_for_test(channel);
        assert_eq!(lost.queue_depth_after, None);
    }

    #[tokio::test]
    async fn drain_restores_disk_queue() {
        let _root = isolated_runtime_root();
        let shared = discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        let channel = ChannelId::new(6_038_701);
        let provider = ProviderKind::Claude;
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        let (path, namespace) = crate::services::turn_orchestrator::v2_queue(
            &shared.queue_persistence_context(&provider),
            channel,
        )
        .unwrap();
        let item = serde_json::json!({
            "author_id": 7, "message_id": 6_038_703, "source_message_ids": [6_038_703],
            "channel_id": channel.get(), "queued_generation": 1, "text": "pending on disk",
        });
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 2, "items": [item], "namespace": namespace,
                "head_injection": null, "retained_inputs": [], "terminal_identities": [],
            }))
            .unwrap(),
        )
        .unwrap();
        #[cfg(not(unix))]
        let before = std::fs::read(&path).unwrap();
        assert!(shared.mailbox_peek(channel).is_none());
        #[cfg(unix)]
        let completion =
            discord::queue_io::cancel_backstop_test_support::KickoffCompletion::install(channel);
        #[cfg(unix)]
        let previous = discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            channel,
            Some(Arc::new(|| {})),
        );
        let result = schedule_pending_queue_drain_after_cancel(
            &registry,
            provider.as_str(),
            channel,
            "test_drain",
        )
        .await;
        #[cfg(unix)]
        {
            assert_eq!(result.queue_depth_after, Some(1));
            assert_eq!(shared.mailbox(channel).snapshot().await.queue_depth(), 1);
            let ids = shared
                .mailbox(channel)
                .v2_request(|slot| {
                    Ok(slot
                        .as_ref()
                        .unwrap()
                        .snapshot
                        .items
                        .iter()
                        .map(|item| item.message_id)
                        .collect::<Vec<_>>())
                })
                .await
                .unwrap();
            assert_eq!(ids, [6_038_703]);
            completion
                .processed(0, std::time::Duration::from_secs(1))
                .await;
            discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
                channel, previous,
            );
        }
        #[cfg(not(unix))]
        {
            assert_eq!(result.queue_depth_after, None);
            assert!(shared.mailbox(channel).snapshot().await.v2_queue.is_none());
        }
        #[cfg(not(unix))]
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}
