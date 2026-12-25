//! Runtime membership and exact owner evidence pinned across asynchronous observations.
use super::super::routine_owner::{self, ReceiptRuntime, RoutineEvidence};
use super::*;
use crate::services::discord::shared_state::health_ports::{RuntimeHealth, UnboundRuntimeSnapshot};
use crate::services::session_host::legacy_tmp_session_path;

#[derive(Clone)]
pub(super) struct Membership {
    registry: Option<Arc<dyn RuntimeHealth>>,
    snapshot: UnboundRuntimeSnapshot,
}

impl Membership {
    pub(super) async fn collect(shared: &Arc<SharedData>) -> Result<Self, String> {
        let registry = shared.health_registry.upgrade();
        let snapshot = match &registry {
            Some(registry) => {
                let snapshot = registry.unbound_runtime_snapshot().await;
                if !snapshot
                    .entries
                    .iter()
                    .any(|(_, runtime)| Arc::ptr_eq(runtime, shared))
                {
                    return Err(rejected("membership"));
                }
                snapshot
            }
            None => UnboundRuntimeSnapshot {
                generation: 0,
                entries: vec![(shared.provider.as_str().into(), shared.clone())],
            },
        };
        Ok(Self { registry, snapshot })
    }

    fn same(&self, other: &Self) -> bool {
        match (&self.registry, &other.registry) {
            (Some(old), Some(new)) if Arc::ptr_eq(old, new) => {}
            (None, None) => {}
            _ => return false,
        }
        self.snapshot.generation == other.snapshot.generation
            && self.snapshot.entries.len() == other.snapshot.entries.len()
            && self
                .snapshot
                .entries
                .iter()
                .zip(&other.snapshot.entries)
                .all(|((old_name, old), (new_name, new))| {
                    old_name == new_name && Arc::ptr_eq(old, new)
                })
    }

    fn receipt_runtimes(&self) -> Result<Vec<ReceiptRuntime>, String> {
        self.snapshot
            .entries
            .iter()
            .map(|(registered, shared)| {
                let provider = ProviderKind::from_str(registered)
                    .filter(ProviderKind::is_supported)
                    .filter(|provider| *provider == shared.provider)
                    .ok_or_else(|| "registered runtime provider identity unavailable".to_owned())?;
                Ok(ReceiptRuntime {
                    provider,
                    token_hash: shared.token_hash.clone(),
                })
            })
            .collect()
    }

    fn current_registry(&self, shared: &SharedData) -> bool {
        match (&self.registry, shared.health_registry.upgrade()) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, &new),
            (None, None) => true,
            _ => false,
        }
    }

    fn with_current<R>(&self, publish: impl FnOnce() -> R) -> Result<R, &'static str> {
        match &self.registry {
            Some(registry) => {
                let mut publish = Some(publish);
                let mut result = None;
                registry.with_unbound_membership(self.snapshot.generation, &mut || {
                    result = publish.take().map(|publish| publish());
                })?;
                result.ok_or("membership")
            }
            None => Ok(publish()),
        }
    }
}

#[derive(Clone)]
pub struct OwnerInputs {
    shared: Weak<SharedData>,
    membership: Membership,
    routines: Result<RoutineEvidence, String>,
    nonces: BTreeMap<String, Result<Option<Vec<u8>>, String>>,
}

fn nonce(name: &str) -> Result<Option<Vec<u8>>, String> {
    fn present(bytes: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
        let text = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
        if text.trim().is_empty() {
            return Err("blank spawn nonce".into());
        }
        Ok(Some(bytes))
    }
    let canonical = marker_path(name, "spawn_nonce");
    let legacy = std::path::PathBuf::from(legacy_tmp_session_path(name, "spawn_nonce"));
    match std::fs::read(&canonical) {
        Ok(bytes) => present(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && canonical != legacy => {
            match std::fs::read(legacy) {
                Ok(bytes) => present(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

impl OwnerInputs {
    pub(super) async fn collect(
        shared: &Arc<SharedData>,
        membership: Membership,
        names: &[String],
        channel: u64,
    ) -> Result<Self, String> {
        let pool = shared.pg_pool.as_ref().ok_or("database unavailable")?;
        let routines = match membership.receipt_runtimes() {
            Ok(runtimes) => {
                let key = adk_session::build_namespaced_session_key;
                routine_owner::routine_turn_evidence(pool, &runtimes, names, channel, key).await
            }
            Err(error) => Err(error),
        };
        let nonces = names
            .iter()
            .map(|name| (name.clone(), nonce(name)))
            .collect();
        let result = Self {
            shared: Arc::downgrade(shared),
            membership,
            routines,
            nonces,
        };
        result.with_current(|| ()).map_err(rejected)?;
        Ok(result)
    }

    pub(super) fn routine_keys(&self) -> Option<impl Iterator<Item = &String>> {
        Some(self.routines.as_ref().ok()?.keys.keys())
    }

    pub(super) fn effective_owners(&self, target: u64) -> BTreeMap<String, Option<u64>> {
        let claimed = |name: &str| {
            self.routines
                .as_ref()
                .is_ok_and(|routines| routines.self_claim(name, target))
        };
        self.nonces
            .keys()
            .map(|name| (name.clone(), claimed(name).then_some(target)))
            .collect()
    }

    /// Whether every runtime's watcher owner and routine receipt for `name` was read and names no
    /// channel but `target`; a conflicting claim or an unread source leaves the owner unresolved.
    pub(super) fn routine_thread_running(&self) -> bool {
        self.routines
            .as_ref()
            .is_ok_and(|routines| routines.thread_running)
    }

    pub(super) fn admits(&self, name: &str, target: u64) -> bool {
        self.admission_guard(name, target).is_ok()
    }

    pub(super) fn admission_guard(&self, name: &str, target: u64) -> Result<(), &'static str> {
        let routines = self.routines.as_ref().map_err(|_| "routine_read")?;
        let mut receipts = routines.for_name(name).peekable();
        if receipts.peek().is_none() {
            return Err("routine_name_unqueried");
        }
        for receipt in receipts {
            if receipt.invalid() {
                return Err("routine_invalid");
            }
            if receipt.channels().iter().any(|c| *c != target) {
                return Err("routine_foreign");
            }
        }
        if !matches!(self.nonces.get(name), Some(Ok(_))) {
            return Err("nonce_read");
        }
        Ok(())
    }

    pub(super) fn changed_field(&self, other: &Self) -> Option<&'static str> {
        if !self.membership.same(&other.membership) {
            Some("owner.membership")
        } else if self.routines != other.routines {
            Some("owner.evidence")
        } else if self.nonces != other.nonces {
            Some("spawn_nonce")
        } else {
            None
        }
    }

    pub(super) fn matches_historical_nonce(&self, name: &str, binding: Option<&str>) -> bool {
        match self.nonces.get(name) {
            Some(Ok(Some(disk))) => binding.is_none_or(|nonce| nonce.as_bytes() == disk),
            Some(Ok(None)) => true,
            _ => false,
        }
    }

    pub fn with_current<R>(&self, publish: impl FnOnce() -> R) -> Result<R, &'static str> {
        let shared = self.shared.upgrade().ok_or("membership")?;
        if !self.membership.current_registry(&shared) {
            return Err("membership");
        }
        self.membership.with_current(publish)
    }

    pub(super) fn poll_current(&self) -> Result<(), &'static str> {
        self.with_current(|| ())
    }

    pub fn files_current(&self) -> bool {
        self.files_changed_field().is_none()
    }

    pub(super) fn files_changed_field(&self) -> Option<&'static str> {
        if self
            .nonces
            .iter()
            .any(|(name, observed)| nonce(name) != *observed)
        {
            Some("spawn_nonce")
        } else {
            None
        }
    }

    pub(super) fn recovery_reads_valid<'a>(
        &self,
        mut names: impl Iterator<Item = &'a str>,
    ) -> bool {
        self.routines.is_ok() && names.all(|name| matches!(self.nonces.get(name), Some(Ok(_))))
    }
}

pub(super) fn rejected(reason: &'static str) -> String {
    hold_leaf::superseded(reason);
    reason.into()
}

pub(super) fn superseded_error(reason: &str) -> bool {
    matches!(
        reason,
        "owner_epoch"
            | "membership"
            | "providers_busy"
            | "watch_busy"
            | "registry_busy"
            | "core_busy"
    )
}

#[cfg(test)]
#[path = "newlive_ownership_file_tests.rs"]
mod file_tests;
