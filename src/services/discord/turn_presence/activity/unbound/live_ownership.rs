//! Runtime membership and exact owner evidence pinned across asynchronous observations.
use super::super::cross_runtime_owners::{OwnerEvidence, WatcherEvidence};
use super::*;
use crate::services::discord::shared_state::health_ports::{RuntimeHealth, UnboundRuntimeSnapshot};
use crate::services::discord::tmux_watcher_registry::{
    owner_observation_epoch, with_owner_publication,
};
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
    epoch: u64,
    evidence: OwnerEvidence,
    completed_scheduled: Result<Vec<completed_scheduled::Proof>, String>,
    ports: Arc<LivePorts>,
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
        epoch: u64,
        names: &[String],
        ports: Arc<LivePorts>,
        channel: u64,
    ) -> Result<Self, String> {
        let watchers = membership
            .with_current(|| {
                with_owner_publication(epoch, |guard| {
                    WatcherEvidence::capture(guard, shared, &membership.snapshot.entries, names)
                })
            })
            .and_then(std::convert::identity)
            .map_err(rejected)?;
        let pool = shared.pg_pool.as_ref().ok_or("database unavailable")?;
        let evidence =
            OwnerEvidence::collect(watchers, pool, &membership.snapshot.entries, channel).await?;
        let completed_scheduled =
            completed_scheduled::collect(pool, &evidence.routines, ports.clone()).await;
        let nonces = names
            .iter()
            .map(|name| (name.clone(), nonce(name)))
            .collect();
        let result = Self {
            shared: Arc::downgrade(shared),
            membership,
            epoch,
            evidence,
            completed_scheduled,
            ports,
            nonces,
        };
        result.with_current(|| ()).map_err(rejected)?;
        Ok(result)
    }

    pub(super) fn routine_keys(&self) -> Option<impl Iterator<Item = &String>> {
        self.completed_scheduled.as_ref().ok()?;
        Some(self.evidence.routines.as_ref().ok()?.keys.keys())
    }

    pub(super) fn effective_owners(&self, target: u64) -> BTreeMap<String, Option<u64>> {
        let mut owners = self.evidence.effective_owners(target);
        for (name, owner) in &mut owners {
            if *owner != Some(target)
                && self.evidence.watchers.local.get(name) == Some(&None)
                && self.nonces.get(name).is_some_and(Result::is_err)
            {
                *owner = None;
            }
        }
        if let Ok(proofs) = &self.completed_scheduled {
            for proof in proofs {
                if self.completed_scheduled_admitted(proof)
                    && owners.get(&proof.name).is_some_and(Option::is_none)
                {
                    owners.insert(proof.name.clone(), Some(proof.channel));
                }
            }
        }
        owners
    }

    fn completed_scheduled_admitted(&self, proof: &completed_scheduled::Proof) -> bool {
        self.nonce_matches(&proof.name, &proof.binding.execution_nonce)
            && self.admits(&proof.name, proof.channel)
    }

    pub(super) fn completed_scheduled_names(&self, channel: u64) -> Vec<&str> {
        self.completed_scheduled
            .iter()
            .flatten()
            .filter(|proof| proof.channel == channel && self.completed_scheduled_admitted(proof))
            .map(|proof| proof.name.as_str())
            .collect()
    }

    /// Whether every runtime's watcher owner and routine receipt for `name` was read and names no
    /// channel but `target`; a conflicting claim or an unread source leaves the owner unresolved.
    pub(super) fn routine_thread_running(&self) -> bool {
        self.evidence
            .routines
            .as_ref()
            .is_ok_and(|routines| routines.thread_running)
    }

    pub(super) fn admits(&self, name: &str, target: u64) -> bool {
        self.admission_guard(name, target).is_ok()
    }

    pub(super) fn admission_guard(&self, name: &str, target: u64) -> Result<(), &'static str> {
        let watchers = &self.evidence.watchers;
        let own =
            |owner: Option<&Option<u64>>| owner.is_some_and(|o| o.is_none_or(|o| o == target));
        let routines = self
            .evidence
            .routines
            .as_ref()
            .map_err(|_| "routine_read")?;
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
        if !own(watchers.local.get(name)) {
            return Err("local_claim");
        }
        if watchers.registered.is_empty()
            || !watchers
                .registered
                .iter()
                .all(|owners| own(owners.get(name)))
        {
            return Err("registered_claim");
        }
        if !matches!(self.nonces.get(name), Some(Ok(_))) {
            return Err("nonce_read");
        }
        Ok(())
    }

    pub(super) fn changed_field(&self, other: &Self) -> Option<&'static str> {
        if !self.membership.same(&other.membership) {
            Some("owner.membership")
        } else if self.epoch != other.epoch {
            Some("owner.epoch")
        } else if self.evidence != other.evidence {
            Some("owner.evidence")
        } else if self.completed_scheduled != other.completed_scheduled {
            Some("owner.scheduled")
        } else if self.nonces != other.nonces {
            Some("spawn_nonce")
        } else {
            None
        }
    }

    pub fn local_conflict(&self, name: &str) -> bool {
        self.evidence.local_conflict(name)
    }

    fn nonce_matches(&self, name: &str, nonce: &str) -> bool {
        matches!(self.nonces.get(name), Some(Ok(Some(bytes))) if bytes == nonce.as_bytes())
    }

    pub(super) fn matches_historical_nonce(&self, name: &str, binding: Option<&str>) -> bool {
        match self.nonces.get(name) {
            Some(Ok(Some(disk))) => binding.is_none_or(|nonce| nonce.as_bytes() == disk),
            Some(Ok(None)) => true,
            _ => false,
        }
    }

    pub fn with_current<R>(&self, publish: impl FnOnce() -> R) -> Result<R, &'static str> {
        self.with_epoch(self.epoch, publish)
    }

    fn with_epoch<R>(&self, epoch: u64, publish: impl FnOnce() -> R) -> Result<R, &'static str> {
        let shared = self.shared.upgrade().ok_or("membership")?;
        if !self.membership.current_registry(&shared) {
            return Err("membership");
        }
        self.membership
            .with_current(|| {
                with_owner_publication(epoch, |guard| {
                    let names: Vec<_> = self.evidence.watchers.local.keys().cloned().collect();
                    let fresh = WatcherEvidence::capture(
                        guard,
                        &shared,
                        &self.membership.snapshot.entries,
                        &names,
                    );
                    if fresh != self.evidence.watchers {
                        return Err("owner_epoch");
                    }
                    if self
                        .completed_scheduled
                        .as_ref()
                        .is_ok_and(|proofs| proofs.iter().any(|proof| !proof.sequence_current()))
                    {
                        return Err("owner_epoch");
                    }
                    Ok(publish())
                })
            })
            .and_then(std::convert::identity)
            .and_then(std::convert::identity)
    }

    pub(super) fn poll_current(&self) -> Result<(), &'static str> {
        self.with_epoch(owner_observation_epoch().ok_or("owner_epoch")?, || ())
    }

    pub fn files_current(&self) -> bool {
        self.files_changed_field().is_none()
    }

    pub(super) fn files_changed_field(&self) -> Option<&'static str> {
        let scheduled_current = match &self.completed_scheduled {
            Ok(proofs) => self
                .ports
                .scoped(|| proofs.iter().all(completed_scheduled::Proof::current)),
            Err(_) => true,
        };
        if !scheduled_current {
            Some("owner.scheduled")
        } else if self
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
        self.evidence.routines.is_ok()
            && names.all(|name| matches!(self.nonces.get(name), Some(Ok(_))))
    }
}

pub(super) fn epoch() -> Result<u64, String> {
    owner_observation_epoch().ok_or_else(|| rejected("owner_epoch"))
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
