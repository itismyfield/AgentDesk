use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use super::stream_relay::RelayProducer;

#[derive(Default)]
pub struct RelayProducerRegistry {
    by_session: RwLock<HashMap<String, RelayProducer>>,
}

impl RelayProducerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, session_name: String, producer: RelayProducer) {
        if let Ok(mut guard) = self.by_session.write() {
            guard.insert(session_name, producer);
        }
    }

    pub fn deregister(&self, session_name: &str) -> bool {
        if let Ok(mut guard) = self.by_session.write() {
            guard.remove(session_name).is_some()
        } else {
            false
        }
    }

    pub fn get_producer(&self, session_name: &str) -> Option<RelayProducer> {
        self.by_session
            .read()
            .ok()
            .and_then(|guard| guard.get(session_name).cloned())
    }

    pub fn get_live_producer(&self, session_name: &str) -> Option<RelayProducer> {
        let producer = self.get_producer(session_name)?;
        if producer.is_alive() {
            return Some(producer);
        }
        if let Ok(mut guard) = self.by_session.write() {
            let stale = guard
                .get(session_name)
                .is_some_and(|registered| !registered.is_alive());
            if stale {
                guard.remove(session_name);
            }
        }
        None
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.by_session.read().map(|guard| guard.len()).unwrap_or(0)
    }
}

static GLOBAL: OnceLock<Arc<RelayProducerRegistry>> = OnceLock::new();

pub fn global_relay_producer_registry() -> Arc<RelayProducerRegistry> {
    GLOBAL
        .get_or_init(|| Arc::new(RelayProducerRegistry::new()))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::cluster::session_matcher::{MatchedChannel, expected_rollout_path_for};
    use crate::services::cluster::stream_relay::{DiscardSink, RelaySink, spawn_stream_relay};
    use crate::services::provider::ProviderKind;

    fn matched(channel: &str) -> MatchedChannel {
        let session = ProviderKind::Claude.build_tmux_session_name(channel);
        MatchedChannel {
            channel_id: channel.to_string(),
            agent_id: format!("a-{channel}"),
            provider: ProviderKind::Claude,
            expected_session_name: session.clone(),
            expected_rollout_path: expected_rollout_path_for(&session),
        }
    }

    #[tokio::test]
    async fn get_live_producer_filters_shutdown_entries() {
        let registry = RelayProducerRegistry::new();
        let m = matched("c-dead-producer");
        let sink: Arc<dyn RelaySink> = Arc::new(DiscardSink);
        let handle = spawn_stream_relay(m.clone(), sink);
        registry.register(m.expected_session_name.clone(), handle.producer());

        assert!(
            registry
                .get_live_producer(&m.expected_session_name)
                .is_some(),
            "a newly registered relay producer is live"
        );
        handle.shutdown().await;

        assert!(
            registry
                .get_live_producer(&m.expected_session_name)
                .is_none(),
            "a shutdown producer clone must not be treated as live for SessionBoundRelay ownership"
        );
        assert!(
            registry.get_producer(&m.expected_session_name).is_none(),
            "live lookup prunes stale shutdown entries so later orphan checks see producer-dead"
        );
    }
}
