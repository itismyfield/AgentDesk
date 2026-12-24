use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;

use super::stream_relay::{RelaySink, RelaySinkError, RelaySinkOutcome, StreamFrame};
use super::watcher_supervisor::{SupervisorConfig, run_watcher_supervisor_loop};

#[derive(Debug, Default)]
pub struct RegistryAdapterSink {
    frames_total: AtomicU64,
    by_session: Mutex<HashMap<String, SessionMetrics>>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SessionMetrics {
    pub frames_observed: u64,
    pub last_sequence: u64,
}

impl RegistryAdapterSink {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn frames_total(&self) -> u64 {
        self.frames_total.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> HashMap<String, SessionMetrics> {
        self.by_session
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn frames_for(&self, session_name: &str) -> u64 {
        self.by_session
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_name).map(|m| m.frames_observed))
            .unwrap_or(0)
    }
}

#[async_trait]
impl RelaySink for RegistryAdapterSink {
    async fn deliver(&self, frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
        self.frames_total.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut by_session) = self.by_session.lock() {
            let entry = by_session
                .entry(frame.session_name.clone())
                .or_insert_with(SessionMetrics::default);
            entry.frames_observed = entry.frames_observed.saturating_add(1);
            entry.last_sequence = frame.sequence;
        }
        tracing::trace!(
            session = %frame.session_name,
            channel_id = %frame.binding.channel_id,
            provider = frame.binding.provider.as_str(),
            sequence = frame.sequence,
            "registry-adapter-sink: counted frame"
        );
        Ok(RelaySinkOutcome::FrameAccepted)
    }
}

pub async fn run_with_registry_adapter_sink(shutdown: Arc<AtomicBool>) {
    let sink: Arc<dyn RelaySink> = Arc::new(RegistryAdapterSink::new());
    run_watcher_supervisor_loop(SupervisorConfig::default(), sink, shutdown).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::cluster::session_matcher::{MatchedChannel, expected_rollout_path_for};
    use crate::services::cluster::stream_relay::spawn_stream_relay;
    use crate::services::provider::ProviderKind;

    fn matched(channel: &str) -> MatchedChannel {
        let session = ProviderKind::Claude.build_tmux_session_name(channel);
        MatchedChannel {
            channel_id: channel.to_string(),
            agent_id: format!("agent-{channel}"),
            provider: ProviderKind::Claude,
            expected_session_name: session.clone(),
            expected_rollout_path: expected_rollout_path_for(&session),
        }
    }

    #[tokio::test]
    async fn registry_to_supervisor_to_sink_end_to_end() {
        use crate::services::cluster::session_registry::SessionRegistry;
        use crate::services::cluster::watcher_supervisor::{
            SupervisorConfig, run_watcher_supervisor_loop_with_registry,
        };

        let registry = Arc::new(SessionRegistry::new());
        let sink_arc = Arc::new(RegistryAdapterSink::new());
        let sink_trait: Arc<dyn RelaySink> = sink_arc.clone();
        let shutdown = Arc::new(AtomicBool::new(false));

        let registry_clone = registry.clone();
        let sink_clone = sink_trait.clone();
        let shutdown_clone = shutdown.clone();
        let supervisor = tokio::spawn(async move {
            run_watcher_supervisor_loop_with_registry(
                SupervisorConfig::for_test(),
                sink_clone,
                shutdown_clone,
                registry_clone,
            )
            .await;
        });

        let m = matched("c-e2e-reg");
        registry.upsert(m.clone(), Some("mac-mini"));

        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let probe = spawn_stream_relay(m.clone(), sink_trait.clone());
        assert!(probe.producer().try_send_frame("frame-1".into()));
        for _ in 0..200 {
            if sink_arc.frames_for(&m.expected_session_name) >= 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            sink_arc.frames_for(&m.expected_session_name) >= 1,
            "sink must observe at least one frame under the matched session name"
        );

        probe.shutdown().await;
        shutdown.store(true, Ordering::Release);
        registry.remove(&m.expected_session_name);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), supervisor).await;
    }

    #[tokio::test]
    async fn supervisor_owned_relay_receives_frames_via_producer_registry() {
        use crate::services::cluster::relay_producer_registry::RelayProducerRegistry;
        use crate::services::cluster::session_registry::SessionRegistry;
        use crate::services::cluster::watcher_supervisor::{
            SupervisorConfig, run_watcher_supervisor_loop_with_registry_and_producers,
        };

        let registry = Arc::new(SessionRegistry::new());
        let producers = Arc::new(RelayProducerRegistry::new());
        let sink_arc = Arc::new(RegistryAdapterSink::new());
        let sink_trait: Arc<dyn RelaySink> = sink_arc.clone();
        let shutdown = Arc::new(AtomicBool::new(false));

        let registry_clone = registry.clone();
        let producers_clone = producers.clone();
        let sink_clone = sink_trait.clone();
        let shutdown_clone = shutdown.clone();
        let supervisor = tokio::spawn(async move {
            run_watcher_supervisor_loop_with_registry_and_producers(
                SupervisorConfig::for_test(),
                sink_clone,
                shutdown_clone,
                registry_clone,
                producers_clone,
            )
            .await;
        });

        let m = matched("c-e5-prod");
        registry.upsert(m.clone(), Some("mac-mini"));

        let mut producer = None;
        for _ in 0..200 {
            if let Some(p) = producers.get_producer(&m.expected_session_name) {
                producer = Some(p);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let producer = producer.expect("supervisor must publish producer for matched session");

        for i in 0..3 {
            assert!(
                producer.try_send_frame(format!("e5-frame-{i}")),
                "producer-side send must succeed"
            );
        }

        for _ in 0..200 {
            if sink_arc.frames_for(&m.expected_session_name) >= 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(
            sink_arc.frames_for(&m.expected_session_name),
            3,
            "supervisor-owned relay must deliver every producer frame to the sink"
        );

        shutdown.store(true, Ordering::Release);
        registry.remove(&m.expected_session_name);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), supervisor).await;
    }
}
