use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};

use tokio::sync::broadcast;

use super::session_matcher::MatchedChannel;

const CHANGE_CHANNEL_CAPACITY: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredSession {
    pub matched: MatchedChannel,
    pub instance_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryChange {
    Added(RegisteredSession),
    Updated(RegisteredSession),
    Removed { session_name: String },
}

pub struct SessionRegistry {
    inner: RwLock<BTreeMap<String, RegisteredSession>>,
    changes: broadcast::Sender<RegistryChange>,
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionRegistry {
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(CHANGE_CHANNEL_CAPACITY);
        Self {
            inner: RwLock::new(BTreeMap::new()),
            changes: tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RegistryChange> {
        self.changes.subscribe()
    }

    pub fn upsert(
        &self,
        matched: MatchedChannel,
        instance_id: Option<&str>,
    ) -> Option<RegistryChange> {
        let session_name = matched.expected_session_name.clone();
        let owned_instance = instance_id.map(|s| s.to_string());
        let mut guard = self.inner.write().expect("session registry write lock");
        let change = match guard.get(&session_name) {
            Some(existing)
                if existing.matched == matched && existing.instance_id == owned_instance =>
            {
                return None;
            }
            Some(_) => {
                let updated = RegisteredSession {
                    matched: matched.clone(),
                    instance_id: owned_instance,
                };
                guard.insert(session_name.clone(), updated.clone());
                RegistryChange::Updated(updated)
            }
            None => {
                let added = RegisteredSession {
                    matched: matched.clone(),
                    instance_id: owned_instance,
                };
                guard.insert(session_name.clone(), added.clone());
                RegistryChange::Added(added)
            }
        };
        drop(guard);
        let _ = self.changes.send(change.clone());
        Some(change)
    }

    pub fn remove(&self, session_name: &str) -> Option<RegistryChange> {
        let mut guard = self.inner.write().expect("session registry write lock");
        if guard.remove(session_name).is_some() {
            drop(guard);
            let change = RegistryChange::Removed {
                session_name: session_name.to_string(),
            };
            let _ = self.changes.send(change.clone());
            Some(change)
        } else {
            None
        }
    }

    pub fn list_matched(&self) -> Vec<RegisteredSession> {
        self.inner
            .read()
            .expect("session registry read lock")
            .values()
            .cloned()
            .collect()
    }

    pub(super) fn len(&self) -> usize {
        self.inner.read().expect("session registry read lock").len()
    }

    pub fn reconcile_for_node(
        &self,
        instance_id: Option<&str>,
        current_matches: Vec<MatchedChannel>,
        preserve_present: &[String],
    ) -> Vec<RegistryChange> {
        let owned_instance = instance_id.map(|s| s.to_string());
        let mut keep: BTreeMap<String, MatchedChannel> = BTreeMap::new();
        for matched in current_matches {
            keep.insert(matched.expected_session_name.clone(), matched);
        }
        let preserve: std::collections::BTreeSet<&String> = preserve_present.iter().collect();

        let stale_for_this_node: Vec<String> = self
            .inner
            .read()
            .expect("session registry read lock")
            .iter()
            .filter_map(|(name, entry)| {
                if entry.instance_id == owned_instance
                    && !keep.contains_key(name)
                    && !preserve.contains(name)
                {
                    Some(name.clone())
                } else {
                    None
                }
            })
            .collect();

        let mut emitted = Vec::new();
        for name in stale_for_this_node {
            if let Some(change) = self.remove(&name) {
                emitted.push(change);
            }
        }
        for (_name, matched) in keep {
            if let Some(change) = self.upsert(matched, instance_id) {
                emitted.push(change);
            }
        }
        emitted
    }
}

impl std::fmt::Debug for SessionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRegistry")
            .field("len", &self.len())
            .field("subscribers", &self.changes.receiver_count())
            .finish()
    }
}

static GLOBAL_REGISTRY: OnceLock<Arc<SessionRegistry>> = OnceLock::new();

pub fn global_session_registry() -> Arc<SessionRegistry> {
    GLOBAL_REGISTRY
        .get_or_init(|| Arc::new(SessionRegistry::new()))
        .clone()
}
